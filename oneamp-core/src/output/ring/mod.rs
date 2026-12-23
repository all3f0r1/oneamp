//! The ring between the engine and the thread of the device, shared by every
//! output.
//!
//! The engine writes what it decoded up to a second ahead ([`RingWriter`]).
//! The thread of the device takes it out as it needs it, and only there runs
//! it through the processing chain ([`RingReader`]): a slider that moves is
//! heard with the next block of the device, not after all that was decoded
//! before. The limiter, last of the chain, also catches what the resampler
//! ahead of the ring overshoots.

mod reader;
#[cfg(test)]
mod tests;

pub(crate) use reader::RingReader;

use super::{Entry, OutputDiagnostics};
use crate::dsp::{DspParams, MultichannelMode};
use crate::error::PlayerError;
use crate::resample::Resample;
use ringbuf::{
    HeapProd, HeapRb,
    traits::{Producer, Split},
};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// Ring capacity in seconds: one decoder packet (50–200 ms) always fits
/// after the refill gate opens; a seek drops a bounded amount.
const RING_SECS: f32 = 1.0;
/// The engine produces more once occupancy falls below this.
const REFILL_SECS: f32 = 0.5;
/// The end of a track counts as heard this long after the backend's
/// latency says so: some report less than the device really holds.
const DRAIN_MARGIN: Duration = Duration::from_millis(100);
/// Stretches the reader is told of at a time: more than a second of the
/// shortest media brings.
const PLANNED: usize = 16;
/// The end of what is written, while there is more to come.
const NOT_YET: u64 = u64::MAX;

/// What is done to the audio from a place on, up to the next one.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Stretch {
    /// For the engine, a frame counted since the output was opened; on the
    /// way to the reader, a sample of the ring counted likewise.
    pub from: u64,
    pub params: DspParams,
    /// What was written there is the media's own samples.
    pub exact: bool,
}

/// All that is to be done to what the ring holds.
#[derive(Debug, Clone, Copy)]
struct Plan {
    stretches: [Stretch; PLANNED],
    len: usize,
}

impl Plan {
    fn new() -> Self {
        let nothing = Stretch {
            from: 0,
            params: DspParams::default(),
            exact: false,
        };
        Self {
            stretches: [nothing; PLANNED],
            len: 0,
        }
    }

    /// The stretch the sample `at` is in, and where the next one starts.
    fn at(&self, at: u64) -> (Option<&Stretch>, u64) {
        let all = &self.stretches[..self.len];
        let next = all.partition_point(|s| s.from <= at);
        (
            next.checked_sub(1).map(|i| &all[i]),
            all.get(next).map_or(u64::MAX, |s| s.from),
        )
    }
}

/// Where the playback jumps: ring position (samples pushed since the ring
/// was built) of the last clear, and how the audio behind it begins. One
/// word, so the reader never sees half of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Cut {
    at: u64,
    entry: Entry,
}

impl Cut {
    fn pack(self) -> u64 {
        self.at << 1 | u64::from(self.entry == Entry::MidTrack)
    }

    fn unpack(v: u64) -> Self {
        Self {
            at: v >> 1,
            entry: if v & 1 == 1 {
                Entry::MidTrack
            } else {
                Entry::TrackStart
            },
        }
    }
}

/// What both ends know of each other. Positions are samples pushed into the
/// ring since it was built.
pub(crate) struct Shared {
    /// A packed [`Cut`]: the reader drops what came before it, and only
    /// that.
    cut: AtomicU64,
    /// Where the audio ends, or [`NOT_YET`]: an empty ring then is an
    /// underrun.
    end: AtomicU64,
    paused: AtomicBool,
    /// Copied by either end in no time. The reader takes it if it is free,
    /// and at its next block otherwise.
    plan: Mutex<Plan>,
    /// Counts the changes of `plan`.
    plans: AtomicU32,

    /// The reader has given everything up to here to the device.
    played: AtomicU64,
    /// When the last audio frame it gave is heard, in nanoseconds after
    /// `epoch`.
    heard_at: AtomicU64,
    epoch: Instant,
    /// The reader is paused or emptied, and its fade is over.
    silent: AtomicBool,
    /// See [`Treatment`].
    limited: AtomicBool,
    bypassed: AtomicBool,
    exact: AtomicBool,
    pub underruns: AtomicU64,
    pub errors: AtomicU64,
}

impl Shared {
    fn new() -> Self {
        Self {
            cut: AtomicU64::new(0),
            end: AtomicU64::new(0),
            paused: AtomicBool::new(false),
            plan: Mutex::new(Plan::new()),
            plans: AtomicU32::new(0),
            played: AtomicU64::new(0),
            heard_at: AtomicU64::new(0),
            epoch: Instant::now(),
            silent: AtomicBool::new(true),
            limited: AtomicBool::new(false),
            bypassed: AtomicBool::new(false),
            exact: AtomicBool::new(false),
            underruns: AtomicU64::new(0),
            errors: AtomicU64::new(0),
        }
    }

    fn now(&self) -> u64 {
        self.epoch.elapsed().as_nanos() as u64
    }

    /// Time before the last audio frame given to the device is heard.
    fn latency(&self) -> Duration {
        let heard_at = self.heard_at.load(Ordering::Relaxed);
        Duration::from_nanos(heard_at.saturating_sub(self.now()))
    }
}

/// What the reader did to the last audio it gave.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Treatment {
    /// The limiter held something back.
    pub limited: bool,
    /// Every stage was idle.
    pub bypassed: bool,
    /// It was the media's own samples, whole.
    pub exact: bool,
}

/// The engine's end.
pub(crate) struct RingWriter {
    prod: HeapProd<f32>,
    shared: Arc<Shared>,
    channels: usize,
    in_rate: u32,
    device_rate: u32,
    resampler: Option<Resample>,
    /// Frames written since the ring was built, and samples pushed into it.
    written: u64,
    pushed: u64,
    /// Both of them at the last clear.
    begun: (u64, u64),
    /// Converted, but not in the ring yet.
    pending: Vec<f32>,
    refill: usize,
    overflow_waits: u64,
}

/// Build a ring for audio of `channels` at `in_rate`, played at `device_rate`
/// on `device_channels`.
pub(crate) fn ring(
    in_rate: u32,
    channels: u16,
    device_rate: u32,
    device_channels: u16,
) -> Result<(RingWriter, RingReader), PlayerError> {
    let samples = |secs: f32| {
        let frames = (device_rate as f32 * secs).round() as usize;
        frames * usize::from(channels)
    };
    let resampler = (in_rate != device_rate)
        .then(|| Resample::new(in_rate, device_rate, usize::from(channels)))
        .transpose()?;
    let (prod, cons) = HeapRb::<f32>::new(samples(RING_SECS).max(1)).split();
    let shared = Arc::new(Shared::new());
    let refill = samples(REFILL_SECS);
    let format = (device_rate, channels, device_channels);
    let reader = RingReader::new(cons, shared.clone(), format, refill)?;
    let writer = RingWriter {
        prod,
        shared,
        channels: usize::from(channels),
        in_rate,
        device_rate,
        resampler,
        written: 0,
        pushed: 0,
        begun: (0, 0),
        pending: Vec::new(),
        refill,
        overflow_waits: 0,
    };
    Ok((writer, reader))
}

/// How the channels of the audio are placed on those of a device, when they
/// are not as many.
pub(crate) fn channel_mapping(channels: u16, device_channels: u16) -> Option<String> {
    match (channels, device_channels) {
        (a, b) if a == b => None,
        (1, n) => Some(format!("mono→{n} copies")),
        (a, b) if a < b => Some(format!("{a}ch→first {a} of {b}")),
        (a, b) => Some(format!("{a}ch→{b} (folded down)")),
    }
}

impl RingWriter {
    pub fn is_resampling(&self) -> bool {
        self.resampler.is_some()
    }

    /// Frames written since the output was opened.
    pub fn written(&self) -> u64 {
        self.written
    }

    /// Push what is pending; true when everything is in the ring.
    fn push_pending(&mut self) -> bool {
        if !self.pending.is_empty() {
            let n = self.prod.push_slice(&self.pending);
            self.pushed += n as u64;
            self.pending.drain(..n);
        }
        self.pending.is_empty()
    }

    /// Queue interleaved frames, all of them: what the ring has no room for
    /// waits. Never blocks.
    pub fn write(&mut self, samples: &[f32]) {
        self.written += (samples.len() / self.channels) as u64;
        match self.resampler.as_mut() {
            Some(r) => self.pending.extend_from_slice(r.process(samples)),
            None => self.pending.extend_from_slice(samples),
        }
        self.shared.end.store(NOT_YET, Ordering::Release);
        if !self.push_pending() {
            self.overflow_waits += 1;
        }
    }

    /// Samples in the ring that are still to be played.
    fn queued(&self) -> usize {
        let cut = Cut::unpack(self.shared.cut.load(Ordering::Relaxed));
        let played = self.shared.played.load(Ordering::Acquire);
        (self.pushed - played.max(cut.at)) as usize
    }

    /// The ring is below its refill threshold and nothing is pending.
    pub fn wants_data(&mut self) -> bool {
        self.push_pending() && self.queued() < self.refill
    }

    /// Frames written that the device was not given yet.
    pub fn buffered_frames(&self) -> u64 {
        let frames = (self.queued() + self.pending.len()) / self.channels;
        let frames = frames as f64 * f64::from(self.in_rate) / f64::from(self.device_rate);
        let held = self.resampler.as_ref().map_or(0.0, Resample::held_frames);
        (frames + held).round() as u64
    }

    /// Time before the last frame given to the device is heard, as far as
    /// the backend knows. Runs down to 0 as the device plays.
    pub fn latency(&self) -> Duration {
        self.shared.latency()
    }

    pub fn set_paused(&self, paused: bool) {
        self.shared.paused.store(paused, Ordering::Relaxed);
    }

    /// Paused or emptied, with its fade given to the device.
    pub fn is_silent(&self) -> bool {
        self.shared.silent.load(Ordering::Acquire)
    }

    /// Where in the ring a frame is, or will be.
    fn place(&self, frame: u64) -> u64 {
        let (first, at) = self.begun;
        let Some(frames) = frame.checked_sub(first) else {
            return 0;
        };
        let (from, to) = (u64::from(self.in_rate), u64::from(self.device_rate));
        at + (frames * to + from / 2) / from * self.channels as u64
    }

    /// What to do to all that was written, and to what follows: at once, in
    /// place of what was said before. In the order of the frames they start
    /// at.
    pub fn plan(&mut self, stretches: &[Stretch]) {
        let mut plan = Plan::new();
        for (new, s) in plan.stretches.iter_mut().zip(stretches) {
            *new = Stretch {
                from: self.place(s.from),
                params: DspParams {
                    // Folding is done ahead of the ring.
                    multichannel: MultichannelMode::Passthrough,
                    ..s.params.sanitized()
                },
                exact: s.exact && self.resampler.is_none(),
            };
            plan.len += 1;
        }
        let shared = &self.shared;
        *shared.plan.lock().unwrap_or_else(PoisonError::into_inner) = plan;
        shared.plans.fetch_add(1, Ordering::Release);
    }

    pub fn treatment(&self) -> Treatment {
        Treatment {
            limited: self.shared.limited.load(Ordering::Relaxed),
            bypassed: self.shared.bypassed.load(Ordering::Relaxed),
            exact: self.shared.exact.load(Ordering::Relaxed),
        }
    }

    /// Drop everything buffered: what is playing fades out, and what is
    /// written next follows, beginning at `next`.
    pub fn clear(&mut self, next: Entry) {
        self.pending.clear();
        if let Some(r) = self.resampler.as_mut() {
            r.reset();
        }
        self.begun = (self.written, self.pushed);
        let cut = Cut {
            at: self.pushed,
            entry: next,
        };
        self.shared.end.store(self.pushed, Ordering::Release);
        self.shared.cut.store(cut.pack(), Ordering::Release);
    }

    /// Nothing more comes: everything written is played to its end, then
    /// [`is_drained`](Self::is_drained).
    pub fn finish(&mut self) {
        if let Some(r) = self.resampler.as_mut() {
            self.pending.extend(r.flush());
        }
        self.push_pending();
        let end = self.pushed + self.pending.len() as u64;
        self.shared.end.store(end, Ordering::Release);
    }

    /// Everything written has been heard.
    pub fn is_drained(&mut self) -> bool {
        let margin = DRAIN_MARGIN.as_nanos() as u64;
        self.push_pending()
            && self.queued() == 0
            && self.shared.now() >= self.shared.heard_at.load(Ordering::Acquire) + margin
    }

    pub fn diagnostics(&self) -> OutputDiagnostics {
        OutputDiagnostics {
            underruns: self.shared.underruns.load(Ordering::Relaxed),
            overflow_waits: self.overflow_waits,
            errors: self.shared.errors.load(Ordering::Relaxed),
            last_error: None,
        }
    }
}
