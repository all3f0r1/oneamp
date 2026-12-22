//! The SPSC ring between the engine (writer) and a real-time consumer
//! (reader), shared by every output backend.

use super::{Entry, OutputDiagnostics};
use crate::dsp::channels::map_channels;
use crate::dsp::stages::Limiter;
use crate::resample::Resample;
use ringbuf::{
    HeapCons, HeapProd, HeapRb,
    traits::{Consumer, Observer, Producer, Split},
};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Ring capacity in seconds: one decoder packet (50–200 ms) always fits
/// after the refill gate opens; a seek drops a bounded amount.
const RING_SECS: f32 = 1.0;
/// The engine produces more once occupancy falls below this.
const REFILL_SECS: f32 = 0.5;
/// The reader starts once this much is there: a few milliseconds of
/// decoding, but the first packet after a seek can be 2 ms long, and
/// playing it at once would only stutter. After a dropout it waits for
/// `REFILL_SECS`.
const START_SECS: f32 = 0.25;
/// One-pole smoothing of volume changes in the callback.
const VOLUME_SMOOTH_SECS: f32 = 0.005;
/// Length of the fades around a pause, a seek, a track change and a
/// stop. Cutting a tone at its crest leaves a broadband click 32 dB below
/// it (A-weighted, 100 Hz tone); this length of [`fade_curve`] brings the
/// click to 93 dB below, a 10 ms one to 81 dB.
const FADE_SECS: f32 = 0.020;
/// The end of a track counts as heard this long after the backend's
/// latency says so: some report less than the device really holds.
const DRAIN_MARGIN: Duration = Duration::from_millis(100);

/// Smoothstep: the level leaves and reaches both ends without a corner.
/// Exactly 0 at 0 and 1 at 1.
#[inline]
fn fade_curve(t: f32) -> f32 {
    t * t * (3.0 - 2.0 * t)
}

/// Where the playback jumps: ring position (samples pushed since the ring
/// was built) of the last clear, and how the audio behind it begins. One
/// word, so the reader never sees half of it.
#[derive(Clone, Copy, PartialEq, Eq)]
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

/// Atomics shared with the real-time side.
pub(crate) struct Shared {
    /// A packed [`Cut`]: the reader drops what came before it, and only
    /// that.
    cut: AtomicU64,
    paused: AtomicBool,
    /// The reader is paused or emptied, and its fade is over.
    silent: AtomicBool,
    volume: AtomicU32,
    exact: AtomicBool,
    /// More data is to come behind what is written: an empty ring then is
    /// an underrun, not an idle output.
    armed: AtomicBool,
    pub underruns: AtomicU64,
    pub errors: AtomicU64,
    /// When the last audio frame taken out of the ring is heard, in
    /// nanoseconds after `epoch`.
    heard_at: AtomicU64,
    epoch: Instant,
}

impl Shared {
    fn new() -> Self {
        Self {
            cut: AtomicU64::new(0),
            paused: AtomicBool::new(false),
            silent: AtomicBool::new(true),
            volume: AtomicU32::new(1.0_f32.to_bits()),
            exact: AtomicBool::new(false),
            armed: AtomicBool::new(false),
            underruns: AtomicU64::new(0),
            errors: AtomicU64::new(0),
            heard_at: AtomicU64::new(0),
            epoch: Instant::now(),
        }
    }

    fn now(&self) -> u64 {
        self.epoch.elapsed().as_nanos() as u64
    }

    /// Time before the last audio frame taken out of the ring is heard.
    fn latency(&self) -> Duration {
        let heard_at = self.heard_at.load(Ordering::Relaxed);
        Duration::from_nanos(heard_at.saturating_sub(self.now()))
    }
}

/// Engine side.
pub(crate) struct RingWriter {
    prod: HeapProd<f32>,
    /// Samples pushed into the ring since it was built.
    pushed: u64,
    pub shared: Arc<Shared>,
    in_ch: usize,
    dev_ch: usize,
    in_rate: u32,
    dev_rate: u32,
    resampler: Option<Resample>,
    /// Peak guard after the resampler: band-limiting a signal the chain
    /// left at full scale can overshoot it (Gibbs, inter-sample peaks
    /// landing on the new grid), and `to_device` would clip those hard.
    /// Present only while resampling, so the native path stays untouched.
    guard: Option<Limiter>,
    /// Frames of the guard's look-ahead still to drop, so that the audio
    /// starts at once (the resampler trims its own delay).
    guard_preroll: usize,
    guarded: Vec<f32>,
    mapped: Vec<f32>,
    /// Device-format samples converted but not yet in the ring.
    pending: Vec<f32>,
    threshold: usize,
    overflow_waits: u64,
}

/// Real-time side. `render` never blocks or allocates.
pub(crate) struct RingReader {
    cons: HeapCons<f32>,
    /// Samples taken out of the ring since it was built.
    taken: u64,
    pub shared: Arc<Shared>,
    channels: usize,
    rate: u32,
    /// When what is rendered next will be heard (see `Shared::heard_at`),
    /// and the frames of silence rendered since the last audio.
    next_at: u64,
    silence: u64,
    gain: f32,
    smooth: f32,
    /// The cut this reader last acted on.
    cut: Cut,
    /// Where the fade stands, 0 (silent) to 1 (full level), and how much
    /// it moves per frame.
    fade: f32,
    fade_step: f32,
    /// The previous frame carried audio, kept in `held`. When the ring
    /// has nothing left to fade out on, that frame is let go gently
    /// (`release`, 1 to 0).
    live: bool,
    held: Vec<f32>,
    release: f32,
    /// Samples to wait for before leaving silence, at a start, after a
    /// dropout, and now.
    start: usize,
    refill: usize,
    wanted: usize,
    /// The last block must reach the device as it is: untouched PCM at
    /// unity gain, or digital silence.
    pub last_exact: bool,
}

/// Build a ring for `in_rate`/`in_ch` input played at
/// `dev_rate`/`dev_ch`. Resamples when the rates differ.
pub(crate) fn ring(
    in_rate: u32,
    in_ch: u16,
    dev_rate: u32,
    dev_ch: u16,
) -> Result<(RingWriter, RingReader), crate::error::PlayerError> {
    let dev_ch_n = usize::from(dev_ch.max(1));
    let capacity = (dev_rate as f32 * dev_ch_n as f32 * RING_SECS).round() as usize;
    let threshold = (dev_rate as f32 * dev_ch_n as f32 * REFILL_SECS).round() as usize;
    let (prod, cons) = HeapRb::<f32>::new(capacity.max(dev_ch_n)).split();
    let shared = Arc::new(Shared::new());
    let resampler = (in_rate != dev_rate)
        .then(|| Resample::new(in_rate, dev_rate, usize::from(in_ch.max(1)), true))
        .transpose()?;
    let guard = resampler
        .is_some()
        .then(|| Limiter::new(dev_rate as f32, usize::from(in_ch.max(1))));
    Ok((
        RingWriter {
            prod,
            pushed: 0,
            shared: shared.clone(),
            in_ch: usize::from(in_ch.max(1)),
            dev_ch: dev_ch_n,
            in_rate,
            dev_rate,
            resampler,
            guard_preroll: guard.as_ref().map_or(0, Limiter::latency_frames),
            guard,
            guarded: Vec::new(),
            mapped: Vec::new(),
            pending: Vec::new(),
            threshold,
            overflow_waits: 0,
        },
        RingReader {
            cons,
            taken: 0,
            shared,
            channels: dev_ch_n,
            rate: dev_rate,
            next_at: 0,
            silence: 0,
            gain: 1.0,
            smooth: 1.0 - (-1.0 / (VOLUME_SMOOTH_SECS * dev_rate as f32)).exp(),
            cut: Cut::unpack(0),
            fade: 0.0,
            fade_step: 1.0 / (FADE_SECS * dev_rate as f32),
            live: false,
            held: vec![0.0; dev_ch_n],
            release: 0.0,
            start: (dev_rate as f32 * dev_ch_n as f32 * START_SECS) as usize,
            refill: threshold,
            wanted: (dev_rate as f32 * dev_ch_n as f32 * START_SECS) as usize,
            last_exact: false,
        },
    ))
}

impl RingWriter {
    pub fn resampling(&self) -> bool {
        self.resampler.is_some()
    }

    pub fn channel_mapping(&self) -> Option<String> {
        match (self.in_ch, self.dev_ch) {
            (a, b) if a == b => None,
            (1, n) => Some(format!("mono→{n} copies")),
            (a, b) if a < b => Some(format!("{a}ch→first {a} of {b}")),
            // Wider inputs are folded down by the chain before they get
            // here; reaching this means a caller skipped the fold.
            (a, b) => Some(format!("{a}ch→first {b} (truncated)")),
        }
    }

    fn convert_into_pending(&mut self, samples: &[f32]) {
        let data: &[f32] = match (self.resampler.as_mut(), self.guard.as_mut()) {
            (Some(r), Some(g)) => {
                self.guarded.clear();
                self.guarded.extend_from_slice(r.process(samples));
                g.process(&mut self.guarded);
                let drop = self.guard_preroll.min(self.guarded.len() / self.in_ch);
                self.guard_preroll -= drop;
                &self.guarded[drop * self.in_ch..]
            }
            (Some(r), None) => r.process(samples),
            (None, _) => samples,
        };
        if self.in_ch == self.dev_ch {
            self.pending.extend_from_slice(data);
        } else {
            map_channels(data, self.in_ch, self.dev_ch, &mut self.mapped);
            self.pending.extend_from_slice(&self.mapped);
        }
    }

    /// Push pending samples; true when everything is in the ring.
    fn push_pending(&mut self) -> bool {
        if self.pending.is_empty() {
            return true;
        }
        let n = self.prod.push_slice(&self.pending);
        self.pushed += n as u64;
        self.pending.drain(..n);
        self.pending.is_empty()
    }

    /// Samples in the ring that will be played: what a clear dropped may
    /// still be there until the reader's next turn.
    fn queued(&self) -> usize {
        let since_cut = self.pushed - Cut::unpack(self.shared.cut.load(Ordering::Relaxed)).at;
        self.prod.occupied_len().min(since_cut as usize)
    }

    pub fn write(&mut self, samples: &[f32]) -> usize {
        let usable = samples.len() - samples.len() % self.in_ch;
        if !self.push_pending() {
            self.overflow_waits += 1;
            return 0;
        }
        self.convert_into_pending(&samples[..usable]);
        self.shared.armed.store(true, Ordering::Release);
        if !self.push_pending() {
            self.overflow_waits += 1;
        }
        usable
    }

    pub fn wants_data(&mut self) -> bool {
        self.push_pending() && self.queued() < self.threshold
    }

    pub fn buffered_frames(&self) -> u64 {
        let dev_frames = (self.queued() + self.pending.len()) / self.dev_ch;
        let ratio = f64::from(self.in_rate) / f64::from(self.dev_rate);
        let mut frames = (dev_frames as f64 * ratio) as u64;
        if let Some(r) = &self.resampler {
            frames += r.pending_frames() as u64 + (r.delay_frames() as f64 * ratio) as u64;
        }
        if let Some(g) = &self.guard {
            frames += (g.latency_frames() as f64 * ratio) as u64;
        }
        frames
    }

    pub fn latency(&self) -> Duration {
        self.shared.latency()
    }

    pub fn set_paused(&self, paused: bool) {
        self.shared.paused.store(paused, Ordering::Relaxed);
    }

    pub fn set_volume(&self, volume: f32) {
        self.shared
            .volume
            .store(volume.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }

    pub fn set_exact(&self, exact: bool) {
        self.shared
            .exact
            .store(exact && self.resampler.is_none(), Ordering::Relaxed);
    }

    pub fn is_silent(&self) -> bool {
        self.shared.silent.load(Ordering::Acquire)
    }

    pub fn clear(&mut self, next: Entry) {
        self.pending.clear();
        self.shared.armed.store(false, Ordering::Relaxed);
        let cut = Cut {
            at: self.pushed,
            entry: next,
        };
        self.shared.cut.store(cut.pack(), Ordering::Release);
        if let Some(r) = self.resampler.as_mut() {
            r.reset();
        }
        if let Some(g) = self.guard.as_mut() {
            g.reset();
            self.guard_preroll = g.latency_frames();
        }
    }

    pub fn finish(&mut self) {
        if let Some(r) = self.resampler.as_mut() {
            let mut tail = r.flush();
            if let Some(g) = self.guard.as_mut() {
                g.process(&mut tail);
                // Push out what the guard's lookahead still holds.
                let mut held = vec![0.0; g.latency_frames() * self.in_ch];
                g.process(&mut held);
                tail.extend_from_slice(&held);
                tail.drain(..self.guard_preroll.min(tail.len() / self.in_ch) * self.in_ch);
            }
            if self.in_ch == self.dev_ch {
                self.pending.extend_from_slice(&tail);
            } else {
                map_channels(&tail, self.in_ch, self.dev_ch, &mut self.mapped);
                self.pending.extend_from_slice(&self.mapped);
            }
        }
        self.push_pending();
        self.shared.armed.store(false, Ordering::Relaxed);
    }

    pub fn is_drained(&mut self) -> bool {
        let margin = DRAIN_MARGIN.as_nanos() as u64;
        self.push_pending()
            && self.prod.is_empty()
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

impl RingReader {
    /// What is rendered next will be heard in `delay`. Without news from
    /// the device, it is taken to follow what was rendered before.
    pub fn set_latency(&mut self, delay: Duration) {
        self.next_at = self.shared.now() + delay.as_nanos() as u64;
        self.publish_heard();
    }

    fn nanos(&self, frames: u64) -> u64 {
        frames * 1_000_000_000 / u64::from(self.rate)
    }

    fn publish_heard(&self) {
        let heard_at = self.next_at.saturating_sub(self.nanos(self.silence));
        self.shared.heard_at.store(heard_at, Ordering::Release);
    }

    #[cfg(all(feature = "system-output", target_os = "linux"))]
    pub fn paused(&self) -> bool {
        self.shared.paused.load(Ordering::Relaxed)
    }

    /// Paused or emptied, and the end of the fade has been heard.
    #[cfg(all(feature = "system-output", target_os = "linux"))]
    pub fn is_at_rest(&self) -> bool {
        self.shared.silent.load(Ordering::Relaxed) && self.shared.latency().is_zero()
    }

    /// The ring holds enough to leave silence with a block of `samples`.
    pub fn can_start(&self, samples: usize) -> bool {
        let queued = self.cons.occupied_len();
        // The writer stops at `refill`: more than that never comes.
        let wanted = self.wanted.max(samples).min(self.refill);
        let more_to_come = self.shared.armed.load(Ordering::Acquire);
        queued >= wanted || (queued > 0 && !more_to_come)
    }

    fn skip_to(&mut self, at: u64) {
        if self.taken < at {
            self.taken += self.cons.skip((at - self.taken) as usize) as u64;
        }
    }

    /// The audio stops here with nothing left to fade out on: its last
    /// frame is released instead of dropped to zero.
    fn let_go(&mut self) {
        if self.live {
            self.release = 1.0;
            self.live = false;
        }
        self.fade = 0.0;
    }

    /// Pop only the whole frames already queued, volume applied, no fade,
    /// no silence padding and no underrun accounting (offline rendering,
    /// tests). Returns the frames written to the front of `out`.
    pub fn read_available(&mut self, out: &mut [f32]) -> usize {
        self.cut = Cut::unpack(self.shared.cut.load(Ordering::Acquire));
        self.skip_to(self.cut.at);
        let paused = self.shared.paused.load(Ordering::Relaxed);
        self.shared.silent.store(paused, Ordering::Release);
        if paused {
            return 0;
        }
        let frames = (self.cons.occupied_len() / self.channels).min(out.len() / self.channels);
        let n = frames * self.channels;
        let got = self.cons.pop_slice(&mut out[..n]);
        debug_assert_eq!(got, n);
        self.taken += got as u64;
        let target = f32::from_bits(self.shared.volume.load(Ordering::Relaxed));
        self.gain = target;
        if target != 1.0 {
            for s in &mut out[..n] {
                *s *= target;
            }
        }
        frames
    }

    /// Fill `out` (interleaved device frames) with volume applied.
    /// Silence when paused or starved, reached and left through a fade.
    /// Returns the frames that carried real audio.
    pub fn render(&mut self, out: &mut [f32]) -> usize {
        let cut = Cut::unpack(self.shared.cut.load(Ordering::Acquire));
        if cut != self.cut {
            self.cut = cut;
            self.wanted = self.start;
            if self.taken >= cut.at {
                // Everything before the cut was already played.
                self.let_go();
            }
        }
        let paused = self.shared.paused.load(Ordering::Relaxed);
        let target = f32::from_bits(self.shared.volume.load(Ordering::Relaxed));
        let exact = self.shared.exact.load(Ordering::Relaxed);
        let armed = self.shared.armed.load(Ordering::Acquire);
        let block = out.len();
        let mut unity = true;
        let mut real = 0;
        let mut starved = false;
        let mut releasing = false;
        for frame in out.chunks_mut(self.channels) {
            // Audio from before the cut is only there to fade out on.
            let mut leaving = self.taken < cut.at;
            if paused || leaving {
                self.fade = (self.fade - self.fade_step).max(0.0);
                if self.fade == 0.0 {
                    self.live = false;
                    self.skip_to(cut.at);
                    leaving = false;
                }
            }
            let mut playing = !paused && !leaving;
            if playing && self.fade == 0.0 {
                playing = self.can_start(block);
                // Out of silence the volume has nothing to glide from, and
                // a track's first sample is played as it is.
                self.gain = target;
                if playing && self.taken == cut.at && cut.entry == Entry::TrackStart {
                    self.fade = 1.0;
                }
            }
            if playing {
                self.fade = (self.fade + self.fade_step).min(1.0);
            }
            if self.fade > 0.0 && self.cons.occupied_len() >= self.channels {
                self.gain += (target - self.gain) * self.smooth;
                // Snap once close so unity stays bit-exact.
                if (self.gain - target).abs() < 1e-6 {
                    self.gain = target;
                }
                let level = self.gain * fade_curve(self.fade);
                unity &= level == 1.0;
                self.taken += self.cons.pop_slice(frame) as u64;
                if level != 1.0 {
                    for s in frame.iter_mut() {
                        *s *= level;
                    }
                }
                self.held.copy_from_slice(frame);
                self.live = true;
                self.silence = 0;
                real += 1;
                if leaving && self.taken >= cut.at {
                    self.let_go();
                }
            } else {
                frame.fill(0.0);
                self.silence += 1;
                starved |= self.live && !paused;
                self.let_go();
            }
            if self.release > 0.0 {
                self.release = (self.release - self.fade_step).max(0.0);
                let level = fade_curve(self.release);
                for (s, held) in frame.iter_mut().zip(&self.held) {
                    *s += held * level;
                }
                releasing = true;
            }
        }
        if starved && armed {
            self.shared.underruns.fetch_add(1, Ordering::Relaxed);
            self.wanted = self.refill;
        }
        self.last_exact = !releasing && (real == 0 || (exact && unity));
        self.next_at = self.next_at.max(self.shared.now());
        self.next_at += self.nanos((block / self.channels) as u64);
        self.publish_heard();
        let silent = self.fade == 0.0 && self.release == 0.0;
        self.shared.silent.store(silent, Ordering::Release);
        real
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_never_drop_and_volume_ramps() {
        let (mut w, mut r) = ring(1000, 1, 1000, 1).unwrap();
        // Ring holds 1000 samples; write 1500 → all taken, 500 pending.
        assert_eq!(w.write(&vec![0.5; 1500]), 1500);
        assert!(!w.wants_data());
        assert_eq!(w.write(&[0.5; 10]), 0, "full: nothing taken");
        let mut out = vec![0.0; 1000];
        assert_eq!(r.render(&mut out), 1000);
        assert!(out.iter().all(|&s| s == 0.5));
        // Pending made it in once room appeared.
        assert!(!w.is_drained());
        let mut out = vec![0.0; 600];
        assert_eq!(r.render(&mut out), 500);
        assert_eq!(w.diagnostics().underruns, 1);
        assert!(w.diagnostics().overflow_waits >= 1);
    }

    #[test]
    fn maps_mono_to_stereo_device() {
        let (mut w, mut r) = ring(48000, 1, 48000, 2).unwrap();
        w.write(&[0.1, 0.2]);
        w.finish();
        let mut out = [0.0; 4];
        r.render(&mut out);
        assert_eq!(out, [0.1, 0.1, 0.2, 0.2]);
        assert_eq!(w.channel_mapping().as_deref(), Some("mono→2 copies"));
    }

    const RATE: u32 = 48_000;

    /// A 100 Hz tone at -6 dBFS: its own steepest step is 0.0066, so any
    /// larger jump between two frames is a click.
    fn tone(from: usize, frames: usize) -> Vec<f32> {
        (from..from + frames)
            .flat_map(|n| {
                let s = 0.5 * (std::f32::consts::TAU * 100.0 * n as f32 / RATE as f32).cos();
                [s, s]
            })
            .collect()
    }

    fn play(r: &mut RingReader, frames: usize) -> Vec<f32> {
        let mut out = vec![0.0; frames * 2];
        for block in out.chunks_mut(256 * 2) {
            r.render(block);
        }
        out
    }

    #[test]
    fn nothing_written_after_a_clear_is_lost() {
        let (mut w, mut r) = ring(RATE, 2, RATE, 2).unwrap();
        w.write(&tone(0, 14_400));
        play(&mut r, 2_400);
        w.clear(Entry::TrackStart);
        // Written before the device asks for its next block.
        let new: Vec<f32> = (1..=4_800).flat_map(|n| [n as f32 / 1e4; 2]).collect();
        w.write(&new);
        w.finish();
        let out = play(&mut r, 9_600);
        let at = out
            .windows(4)
            .position(|x| x == &new[..4])
            .expect("first new frame");
        assert_eq!(&out[at..at + new.len()], &new[..]);
    }

    #[test]
    fn playback_starts_at_the_set_volume() {
        let (mut w, mut r) = ring(RATE, 2, RATE, 2).unwrap();
        w.set_volume(0.1);
        w.write(&[0.5; 960]);
        w.finish();
        assert_eq!(play(&mut r, 1)[0], 0.05);
    }

    #[test]
    fn silence_needs_no_dither() {
        let (mut w, mut r) = ring(RATE, 2, RATE, 2).unwrap();
        play(&mut r, 256);
        assert!(r.last_exact, "nothing written yet");
        w.write(&tone(0, 4_800));
        w.set_paused(true);
        play(&mut r, 4_800);
        assert!(r.last_exact, "paused");
    }

    fn steepest_step(out: &[f32]) -> f32 {
        out.chunks(2)
            .zip(out.chunks(2).skip(1))
            .fold(0.0, |m, (a, b)| m.max((b[0] - a[0]).abs()))
    }

    #[test]
    fn pausing_and_resuming_do_not_click() {
        let (mut w, mut r) = ring(RATE, 2, RATE, 2).unwrap();
        w.write(&tone(0, 24_000));
        let mut out = play(&mut r, 4_800);
        w.set_paused(true);
        out.extend(play(&mut r, 4_800));
        assert_eq!(&out[out.len() - 512..], &[0.0; 512], "paused is silent");
        w.set_paused(false);
        out.extend(play(&mut r, 4_800));
        let step = steepest_step(&out);
        assert!(step < 0.01, "a step of {step}");
    }

    #[test]
    fn a_seek_fades_out_then_in() {
        let (mut w, mut r) = ring(RATE, 2, RATE, 2).unwrap();
        w.write(&tone(0, 24_000));
        let mut out = play(&mut r, 4_800);
        w.clear(Entry::MidTrack);
        // Lands on the opposite crest: the worst jump there is.
        w.write(&tone(240, 24_000));
        out.extend(play(&mut r, 9_600));
        let step = steepest_step(&out);
        assert!(step < 0.01, "a step of {step}");
        // Back at full level once the fades are over.
        let end = &out[out.len() - 960..];
        assert!(end.iter().any(|&s| s > 0.499));
    }

    #[test]
    fn running_dry_does_not_click_either() {
        let (mut w, mut r) = ring(RATE, 2, RATE, 2).unwrap();
        // Dries up on a crest, comes back on the opposite one, and is
        // cleared once dry again.
        w.write(&tone(0, 14_401));
        let mut out = play(&mut r, 19_200);
        w.write(&tone(240, 24_000));
        out.extend(play(&mut r, 28_800));
        w.clear(Entry::MidTrack);
        w.write(&tone(0, 14_401));
        out.extend(play(&mut r, 14_401));
        w.clear(Entry::MidTrack);
        out.extend(play(&mut r, 4_800));
        let step = steepest_step(&out);
        assert!(step < 0.01, "a step of {step}");
        assert_eq!(w.diagnostics().underruns, 2);
    }

    #[test]
    fn nothing_starts_on_a_few_milliseconds_of_audio() {
        let (mut w, mut r) = ring(RATE, 2, RATE, 2).unwrap();
        let track: Vec<f32> = (1..=48_000).flat_map(|n| [n as f32 / 1e5; 2]).collect();
        let silence = |out: Vec<f32>| out.iter().all(|&s| s == 0.0);
        // The rest of a packet a seek landed in.
        w.write(&track[..2 * 97]);
        assert!(silence(play(&mut r, 480)));
        w.write(&track[2 * 97..2 * 14_400]);
        assert_eq!(play(&mut r, 4_800), track[..2 * 4_800]);
        assert_eq!(w.diagnostics().underruns, 0);
        // A dropout takes more to end.
        play(&mut r, 14_400);
        assert_eq!(w.diagnostics().underruns, 1);
        w.write(&track[..2 * 9_600]);
        assert!(silence(play(&mut r, 4_800)));
        w.write(&track[2 * 9_600..2 * 24_000]);
        assert!(!silence(play(&mut r, 4_800)));
        // The last few milliseconds of a track are not held back.
        w.clear(Entry::TrackStart);
        play(&mut r, 960);
        w.write(&track[..2 * 97]);
        w.finish();
        assert_eq!(play(&mut r, 97), track[..2 * 97]);
    }

    #[test]
    fn a_track_starts_untouched_even_over_the_end_of_another() {
        let (mut w, mut r) = ring(RATE, 2, RATE, 2).unwrap();
        w.set_exact(true);
        let track: Vec<f32> = (1..=2_400).flat_map(|n| [n as f32 / 1e4; 2]).collect();
        // Loaded paused, then resumed.
        w.set_paused(true);
        w.write(&track);
        w.finish();
        play(&mut r, 512);
        w.set_paused(false);
        assert_eq!(play(&mut r, 2_400), track);
        assert!(r.last_exact);
        // Replacing one that plays.
        w.write(&tone(0, 9_600));
        play(&mut r, 2_400);
        w.clear(Entry::TrackStart);
        w.write(&track);
        w.finish();
        let out = play(&mut r, 4_800);
        let at = out.windows(4).position(|x| x == &track[..4]).unwrap();
        assert_eq!(&out[at..at + track.len()], &track[..]);
        assert!(at / 2 <= 960, "after the fade, no later: {}", at / 2);
    }

    #[test]
    fn silence_is_reported_once_the_fade_is_over() {
        let (mut w, mut r) = ring(RATE, 2, RATE, 2).unwrap();
        assert!(w.is_silent(), "nothing played yet");
        w.write(&tone(0, 24_000));
        play(&mut r, 480);
        assert!(!w.is_silent());
        w.set_paused(true);
        play(&mut r, 480);
        assert!(!w.is_silent(), "still fading");
        play(&mut r, 960);
        assert!(w.is_silent());
    }

    #[test]
    fn resampled_audio_starts_at_once_and_keeps_its_length() {
        let (mut w, mut r) = ring(44_100, 2, RATE, 2).unwrap();
        let input: Vec<f32> = (0..22_050)
            .flat_map(|n| {
                let s = 0.5 * (std::f32::consts::TAU * 100.0 * n as f32 / 44_100.0).cos();
                [s, s]
            })
            .collect();
        w.write(&input);
        w.finish();
        let mut out = vec![0.0; 48_000 * 2];
        let frames = r.read_available(&mut out);
        assert_eq!(frames, 24_000);
        let expected = tone(0, 24_000);
        for n in 500..23_500 {
            let e = (out[2 * n] - expected[2 * n]).abs();
            assert!(e < 1e-3, "off by {e} at {n}");
        }

        // Entering on a crest does not click through the resampler either.
        w.clear(Entry::MidTrack);
        w.write(&input);
        let step = steepest_step(&play(&mut r, 9_600));
        assert!(step < 0.0085, "a step of {step}");
    }

    /// A full-scale square wave: legal for the chain (every sample is
    /// within ±1.0), but band-limiting it rings past full scale.
    fn full_scale_square(rate: u32, freq: u32, frames: usize) -> Vec<f32> {
        let half = (rate / freq / 2) as usize;
        (0..frames)
            .flat_map(|n| {
                let s = if (n / half).is_multiple_of(2) {
                    1.0
                } else {
                    -1.0
                };
                [s, s]
            })
            .collect()
    }

    #[test]
    fn resampling_overshoot_is_limited_not_clipped() {
        let input = full_scale_square(44_100, 1_000, 22_050);

        // The premise: the bare resampler does overshoot.
        let mut bare = Resample::new(44_100, 48_000, 2, false).unwrap();
        let mut raw = bare.process(&input).to_vec();
        raw.extend(bare.flush());
        let raw_peak = raw.iter().fold(0.0_f32, |m, s| m.max(s.abs()));
        assert!(raw_peak > 1.02, "expected an overshoot, peak {raw_peak}");

        let (mut w, mut r) = ring(44_100, 2, 48_000, 2).unwrap();
        assert_eq!(w.write(&input), input.len());
        w.finish();
        let mut peak = 0.0_f32;
        let mut frames = 0;
        let mut out = vec![0.0; 4096];
        loop {
            let n = r.read_available(&mut out);
            if n == 0 && w.is_drained() {
                break;
            }
            peak = out[..n * 2].iter().fold(peak, |m, s| m.max(s.abs()));
            frames += n;
        }
        assert!(peak <= Limiter::CEILING + 1e-6, "guarded peak {peak}");
        // Nothing lost: the guard's lookahead was flushed by `finish`.
        assert_eq!(frames, 24_000);
    }

    #[test]
    fn the_end_counts_as_played_once_it_was_heard() {
        let (mut w, mut r) = ring(RATE, 2, RATE, 2).unwrap();
        w.write(&tone(0, 4_800));
        w.finish();
        let device = Duration::from_millis(250);
        let start = Instant::now();
        r.set_latency(device);
        play(&mut r, 4_800);
        assert!(!w.is_drained());
        // The silence that follows does not put the end off.
        for _ in 0..10 {
            play(&mut r, 480);
        }
        while !w.is_drained() {
            std::thread::sleep(Duration::from_millis(5));
        }
        let waited = start.elapsed();
        let expected = device + Duration::from_millis(100) + DRAIN_MARGIN;
        assert!(waited >= expected, "{waited:?}");
        assert!(waited < expected + Duration::from_millis(100), "{waited:?}");
    }

    #[test]
    fn latency_runs_down_between_two_blocks() {
        let (mut w, mut r) = ring(RATE, 2, RATE, 2).unwrap();
        w.write(&tone(0, 24_000));
        assert_eq!(w.latency(), Duration::ZERO);
        r.set_latency(Duration::from_secs(60));
        play(&mut r, 4_800);
        let first = w.latency();
        let expected = Duration::from_millis(60_100);
        assert!(first <= expected && first > expected - Duration::from_secs(1));
        std::thread::sleep(Duration::from_millis(10));
        assert!(w.latency() + Duration::from_millis(10) <= first);
        // Without news, the next block follows this one.
        play(&mut r, 4_800);
        assert!(w.latency() > first);
    }
}
