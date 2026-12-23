//! The device's end of the ring. Real-time code: it never waits, never
//! allocates, and always has something to give, if only silence.

use super::{Cut, Plan, Shared};
use crate::dsp::channels::{ChannelLayout, StereoDownmix, map_channels};
use crate::dsp::{Chain, DspError, DspParams, MultichannelMode};
use crate::error::PlayerError;
use crate::output::Entry;
use ringbuf::{
    HeapCons,
    traits::{Consumer, Observer},
};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

/// Frames that go through the chain at a time, at most.
const BLOCK: usize = 256;
/// The reader starts once this much is there: a few milliseconds of
/// decoding, but the first packet after a seek can be 2 ms long, and
/// playing it at once would only stutter. After a dropout it waits for as
/// much as the engine keeps there.
const START_SECS: f32 = 0.25;
/// Length of the fades around a pause, a seek, a track change and a
/// stop. Cutting a tone at its crest leaves a broadband click 32 dB below
/// it (A-weighted, 100 Hz tone); this length of a smoothstep brings the
/// click to 93 dB below, a 10 ms one to 81 dB.
const FADE_SECS: f32 = 0.020;

/// A fade, or as much of one as is done: leaves and reaches both ends
/// without a corner.
#[derive(Clone, Copy)]
struct Fade {
    /// Frames from silence, up to `len` at the full level.
    at: u32,
    len: u32,
}

impl Fade {
    /// Exactly 0 in silence, and 1 at the full level.
    fn level(self) -> f32 {
        let t = self.at as f32 / self.len as f32;
        t * t * (3.0 - 2.0 * t)
    }

    fn is_silent(self) -> bool {
        self.at == 0
    }

    fn is_full(self) -> bool {
        self.at == self.len
    }

    fn rise(&mut self) -> f32 {
        self.at = (self.at + 1).min(self.len);
        self.level()
    }

    fn fall(&mut self) -> f32 {
        self.at = self.at.saturating_sub(1);
        self.level()
    }
}

/// What the engine had done when a block was begun.
struct View {
    /// Everything before this sample is in the ring.
    there: u64,
    /// Nothing is to follow it.
    over: bool,
    cut: Cut,
    paused: bool,
}

pub(crate) struct RingReader {
    cons: HeapCons<f32>,
    pub shared: Arc<Shared>,
    /// In the ring, and on the device.
    channels: usize,
    device_channels: usize,
    /// More than two on a device with fewer.
    fold: Option<StereoDownmix>,
    rate: u32,

    chain: Chain,
    plan: Plan,
    /// Which one it is, by `Shared::plans`.
    plan_seen: u32,
    /// What the ring holds here is the media's own samples.
    own: bool,
    work: Vec<f32>,
    /// The frames last put in `work` are, too.
    work_exact: bool,

    /// Samples taken out of the ring since it was built.
    taken: u64,
    /// The last cut whose audio was begun.
    cut: Cut,
    /// Frames the chain holds, of its look-ahead: the silence it started
    /// with, which is not given out, and audio.
    preroll: usize,
    inside: usize,
    /// Frames the chain was given since the last one it changed, or that was
    /// not the media's own.
    exact_for: usize,

    /// Samples to wait for before leaving silence: at a start, after a
    /// dropout, and now.
    start: usize,
    refill: usize,
    wanted: usize,
    fade: Fade,
    /// The last frame given, while there is audio, and what is left of the
    /// last frame before the audio stopped with nothing to fade out on.
    last: Vec<f32>,
    live: bool,
    rest: Vec<f32>,
    release: Fade,

    /// When what is rendered next will be heard (see `Shared::heard_at`),
    /// and the frames of silence rendered since the last audio.
    next_at: u64,
    silence: u64,
    /// The last block must reach the device as it is: the media's own
    /// samples, or silence.
    pub last_exact: bool,
}

/// What was done in a block.
struct Tally {
    audio: usize,
    limited: bool,
    bypassed: bool,
    exact: bool,
}

impl RingReader {
    /// `rate`, channels of the ring and of the device, and the samples the
    /// engine keeps in the ring.
    pub(super) fn new(
        cons: HeapCons<f32>,
        shared: Arc<Shared>,
        (rate, channels, device_channels): (u32, u16, u16),
        refill: usize,
    ) -> Result<Self, PlayerError> {
        let refused = |e: DspError| PlayerError::unsupported(e.to_string());
        let layout = ChannelLayout::default_for(channels)
            .ok_or_else(|| refused(DspError::UnsupportedChannels(channels)))?;
        let params = DspParams {
            multichannel: MultichannelMode::Passthrough,
            ..DspParams::default()
        };
        let chain = Chain::new(rate, layout, &params).map_err(refused)?;
        let fade = Fade {
            at: 0,
            len: (rate as f32 * FADE_SECS) as u32,
        };
        let start = (rate as f32 * START_SECS) as usize * usize::from(channels);
        let ch = usize::from(channels);
        Ok(Self {
            cons,
            shared,
            channels: ch,
            device_channels: usize::from(device_channels.max(1)),
            fold: (channels > 2 && device_channels < channels).then(|| StereoDownmix::new(&layout)),
            rate,
            preroll: chain.latency_frames(),
            exact_for: chain.latency_frames(),
            chain,
            plan: Plan::new(),
            plan_seen: 0,
            own: false,
            work: vec![0.0; BLOCK * ch],
            work_exact: false,
            taken: 0,
            cut: Cut::unpack(0),
            inside: 0,
            start,
            refill,
            wanted: start,
            fade,
            last: vec![0.0; ch],
            live: false,
            rest: vec![0.0; ch],
            release: fade,
            next_at: 0,
            silence: 0,
            last_exact: false,
        })
    }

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

    /// The ring holds enough to leave silence with a block of `frames`.
    #[cfg(all(feature = "system-output", target_os = "linux"))]
    pub fn can_start(&mut self, frames: usize) -> bool {
        let view = self.view();
        self.is_enough(&view, frames)
    }

    fn view(&mut self) -> View {
        // In this order: what is seen in the ring was written after the cut
        // and the plan seen next, and an end seen first has all of it before
        // it.
        let end = self.shared.end.load(Ordering::Acquire);
        let there = self.taken + self.cons.occupied_len() as u64;
        let plans = self.shared.plans.load(Ordering::Acquire);
        if plans != self.plan_seen
            && let Ok(plan) = self.shared.plan.try_lock()
        {
            (self.plan, self.plan_seen) = (*plan, plans);
        }
        View {
            there,
            over: there == end,
            cut: Cut::unpack(self.shared.cut.load(Ordering::Acquire)),
            paused: self.shared.paused.load(Ordering::Relaxed),
        }
    }

    fn is_enough(&self, view: &View, frames: usize) -> bool {
        let (from, wanted) = if view.cut == self.cut {
            (self.taken, self.wanted)
        } else {
            (view.cut.at, self.start)
        };
        let queued = view.there.saturating_sub(from) as usize;
        // The chain takes its look-ahead in before it gives anything out.
        // The engine stops at `refill`: more than that never comes.
        let block = (frames + self.chain.latency_frames()) * self.channels;
        let wanted = wanted.max(block).min(self.refill);
        queued >= wanted || (view.over && (queued > 0 || self.inside > 0))
    }

    /// Everything before this sample was given out.
    fn played(&self) -> u64 {
        self.taken - (self.inside * self.channels) as u64
    }

    /// On to what was written after `cut`.
    fn enter(&mut self, cut: Cut) {
        let before = cut.at.saturating_sub(self.taken) as usize;
        self.taken += self.cons.skip(before) as u64;
        self.cut = cut;
        self.wanted = self.start;
        self.chain.reset();
        self.preroll = self.chain.latency_frames();
        self.exact_for = self.preroll;
        self.inside = 0;
    }

    /// Have the chain do what is planned for the sample taken next. After a
    /// silence there is nothing to glide from. Returns where something else
    /// is planned.
    fn follow_plan(&mut self, after_silence: bool) -> u64 {
        let (stretch, until) = self.plan.at(self.taken);
        // Without a plan, what is left of the audio before a cut.
        if let Some(stretch) = stretch {
            self.own = stretch.exact && self.channels <= self.device_channels;
            if stretch.params != *self.chain.params() {
                if after_silence {
                    self.chain.jump_to(&stretch.params);
                } else {
                    self.chain.set_params(&stretch.params);
                }
            }
        }
        until
    }

    /// Bring what comes next, `frames` of it at most, through the chain and
    /// into `work`. None when there is nothing left.
    fn draw(&mut self, frames: usize, view: &View, tally: &mut Tally) -> usize {
        // What follows a cut has to wait for the end of what came before.
        let (last, over) = if view.cut == self.cut {
            (view.there, view.over)
        } else {
            (view.there.min(view.cut.at), true)
        };
        loop {
            let silence = self.preroll > 0;
            let room = if silence {
                self.preroll.min(BLOCK)
            } else {
                frames
            };
            let until = self.follow_plan(false).min(last);
            let there = until.saturating_sub(self.taken) as usize / self.channels;
            let n = if there > 0 {
                let n = there.min(room);
                let taken = self.cons.pop_slice(&mut self.work[..n * self.channels]);
                debug_assert_eq!(taken, n * self.channels);
                self.taken += taken as u64;
                self.inside += n;
                n
            } else if over && self.inside > 0 {
                // Nothing follows what the chain still holds: push it out.
                let n = if silence { room } else { room.min(self.inside) };
                self.work[..n * self.channels].fill(0.0);
                n
            } else {
                return 0;
            };

            let idle = self.chain.is_bypassed();
            self.chain.process(&mut self.work[..n * self.channels]);
            let idle = idle && self.chain.is_bypassed();
            self.exact_for = if idle && self.own {
                self.exact_for.saturating_add(n)
            } else {
                0
            };
            if silence {
                self.preroll -= n;
                continue;
            }
            self.inside -= n;
            // What comes out went in a look-ahead earlier.
            self.work_exact = self.exact_for >= n + self.chain.latency_frames();
            tally.audio += n;
            tally.limited |= self.chain.is_limiting();
            tally.bypassed &= idle;
            tally.exact &= self.work_exact;
            return n;
        }
    }

    /// The audio stops here with nothing left to fade out on: its last
    /// frame is released instead of dropped to zero.
    fn let_go(&mut self) {
        if self.live {
            let left = self.release.level();
            for (rest, last) in self.rest.iter_mut().zip(&self.last) {
                *rest = *rest * left + last;
            }
            self.release.at = self.release.len;
            self.live = false;
        }
        self.fade.at = 0;
    }

    /// Give `frames` of `work` to the device.
    fn place(&mut self, frames: usize, out: &mut [f32]) {
        let work = &mut self.work[..frames * self.channels];
        match &self.fold {
            Some(fold) => {
                let n = fold.apply_in_place(work);
                map_channels(&work[..n], 2, out, self.device_channels);
            }
            None => map_channels(work, self.channels, out, self.device_channels),
        }
    }

    fn publish(&self, tally: &Tally) {
        let shared = &self.shared;
        if tally.audio > 0 {
            shared.limited.store(tally.limited, Ordering::Relaxed);
            shared.bypassed.store(tally.bypassed, Ordering::Relaxed);
            shared.exact.store(tally.exact, Ordering::Relaxed);
        }
        shared.played.store(self.played(), Ordering::Release);
    }

    fn tally() -> Tally {
        Tally {
            audio: 0,
            limited: false,
            bypassed: true,
            exact: true,
        }
    }

    /// Only the frames already there, with no fade, no silence to fill up
    /// and no underrun counted (offline rendering, tests). Returns how many
    /// were written to the front of `out`.
    pub fn read_available(&mut self, out: &mut [f32]) -> usize {
        let view = self.view();
        let mut tally = Self::tally();
        if view.cut != self.cut {
            self.enter(view.cut);
            self.live = false;
        }
        self.shared.silent.store(view.paused, Ordering::Release);
        let frames = out.len() / self.device_channels;
        while !view.paused && tally.audio < frames {
            if !self.live {
                self.follow_plan(true);
            }
            let done = tally.audio;
            let n = self.draw((frames - done).min(BLOCK), &view, &mut tally);
            if n == 0 {
                break;
            }
            self.live = true;
            let ch = self.device_channels;
            self.place(n, &mut out[done * ch..(done + n) * ch]);
        }
        self.publish(&tally);
        tally.audio
    }

    /// Fill `out` (interleaved frames of the device), with silence while
    /// paused or starved, which is reached and left through a fade. Returns
    /// the frames of audio in it.
    pub fn render(&mut self, out: &mut [f32]) -> usize {
        let view = self.view();
        let mut tally = Self::tally();
        // Every sample of the block is to reach the device as it is.
        let mut exact = true;
        let mut starved = false;
        let frames = out.len() / self.device_channels;
        let mut done = 0;
        while done < frames {
            let room = (frames - done).min(BLOCK);
            let mut playing = !self.fade.is_silent();
            if !playing {
                if view.cut != self.cut {
                    self.enter(view.cut);
                }
                playing = !view.paused && self.is_enough(&view, frames);
                if playing {
                    self.follow_plan(true);
                    if self.played() == self.cut.at && self.cut.entry == Entry::TrackStart {
                        // A track's first sample is played as it is.
                        self.fade.at = self.fade.len;
                    }
                }
            }
            // Audio from before a cut is only there to fade out on.
            let leaving = view.paused || view.cut != self.cut;
            let n = match (playing, leaving) {
                (false, _) => 0,
                (true, true) => self.draw(room.min(self.fade.at as usize), &view, &mut tally),
                (true, false) => self.draw(room, &view, &mut tally),
            };
            let n = if n > 0 {
                let whole = self.shape(n, leaving) && self.work_exact;
                exact &= whole || self.work[..n * self.channels].iter().all(|s| *s == 0.0);
                self.silence = 0;
                n
            } else {
                starved |= self.live && !leaving && !view.over;
                self.let_go();
                if view.cut != self.cut {
                    // What follows can start right here.
                    continue;
                }
                self.work[..room * self.channels].fill(0.0);
                self.silence += room as u64;
                room
            };
            exact &= self.release.is_silent();
            self.add_release(n);
            let ch = self.device_channels;
            self.place(n, &mut out[done * ch..(done + n) * ch]);
            done += n;
        }
        if starved {
            self.shared.underruns.fetch_add(1, Ordering::Relaxed);
            self.wanted = self.refill;
        }
        self.last_exact = exact;
        self.next_at = self.next_at.max(self.shared.now()) + self.nanos(frames as u64);
        self.publish_heard();
        self.publish(&tally);
        let silent = self.fade.is_silent() && self.release.is_silent();
        self.shared.silent.store(silent, Ordering::Release);
        tally.audio
    }

    /// Fade the first `frames` of `work`, which are audio. Whether they were
    /// left as they are.
    fn shape(&mut self, frames: usize, leaving: bool) -> bool {
        let work = &mut self.work[..frames * self.channels];
        let whole = !leaving && self.fade.is_full();
        if !whole {
            for frame in work.chunks_exact_mut(self.channels) {
                let level = if leaving {
                    self.fade.fall()
                } else {
                    self.fade.rise()
                };
                for s in frame {
                    *s *= level;
                }
            }
        }
        self.last
            .copy_from_slice(&work[work.len() - self.channels..]);
        self.live = !self.fade.is_silent();
        whole
    }

    /// Let the end of the audio before ring out over the first `frames` of
    /// `work`.
    fn add_release(&mut self, frames: usize) {
        let work = &mut self.work[..frames * self.channels];
        for frame in work.chunks_exact_mut(self.channels) {
            if self.release.is_silent() {
                break;
            }
            let level = self.release.fall();
            for (s, rest) in frame.iter_mut().zip(&self.rest) {
                *s += rest * level;
            }
        }
    }
}
