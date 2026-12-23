//! The engine thread.
//!
//! Each turn: take every queued command, collect what the decode
//! workers sent, feed the output while it wants data, handle the end of
//! the current media (gapless switch, reopen for a new format, or
//! finish), start preparing the next media when it is due, then publish
//! the snapshot, position and visualisations.
//!
//! Timeline bookkeeping: every chunk written to the output records the
//! media time it starts at ([`Segment`]). The audible position is the
//! output frame being heard — frames written minus frames still queued
//! in the output, minus the device latency — mapped back through those
//! records. A transition's `TrackLoaded` is emitted when the first frame
//! of the incoming media reaches that point.
//!
//! The output runs the processing chain, on its way to the device. It is
//! told what each part of what it holds needs ([`Core::send_plan`]): a
//! setting applies to all of it at once, a curve of EQ AUTO from the first
//! sample of its media on.

use super::{
    AudioCommand, AudioEvent, Capabilities, CommandId, Diagnostics, EngineConfig, EqStatus,
    EventQueue, NextState, NextStatus, OutputPolicy, PipelineStatus, PlaybackInstance,
    PlaybackSnapshot, PlayerState, SourceFormat,
};
use crate::dsp::channels::ChannelLayout;
use crate::dsp::{ActiveProcessing, DspParams, MultichannelMode, SAMPLE_RATES, TrackGain};
use crate::error::{ErrorCategory, PlayerError};
use crate::media::{MediaDescriptor, MediaId};
use crate::output::ring::Stretch;
use crate::output::{Entry, Output, OutputBackend, OutputFault, OutputRequest};
use crate::resample::Converter;
use crate::settings::{AudioSettings, EqCurve, RepeatMode};
use crate::source::SourceConfig;
use crate::symphonia_player::Block;
use crate::track::TrackInfo;
use crate::visualization::{Scope, Visuals};
use crate::worker::{DecoderWorker, SourceInfo, WorkerMsg};
use arc_swap::ArcSwap;
use crossbeam_channel::{Receiver, RecvTimeoutError};
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub(super) struct Shared {
    pub events: Arc<EventQueue>,
    pub snapshot: Arc<ArcSwap<PlaybackSnapshot>>,
    pub visuals: Arc<ArcSwap<Visuals>>,
    /// Set each time `visuals` is read.
    pub watched: Arc<AtomicBool>,
    pub shutdown: Arc<AtomicBool>,
}

const ACTIVE_WAIT: Duration = Duration::from_millis(5);
const IDLE_WAIT: Duration = Duration::from_millis(100);
const POSITION_EVERY: Duration = Duration::from_millis(100);
const SNAPSHOT_EVERY: Duration = Duration::from_millis(50);
const VISUALS_EVERY: Duration = Duration::from_millis(15);
/// Nobody is watching when the last look is this old.
const WATCHED_FOR: Duration = Duration::from_millis(500);
/// Chunks written per turn at most, so commands stay responsive.
const FILL_BUDGET: usize = 16;
/// Below this much queued audio a starved source shows as buffering.
const BUFFERING_SECS: f64 = 0.05;
const REOPEN_RETRY: Duration = Duration::from_secs(1);
const REOPEN_ATTEMPTS: u32 = 10;
/// A closing output that never reports its silence (device gone, host no
/// longer pulling) is dropped after this long.
const CLOSE_TIMEOUT: Duration = Duration::from_millis(300);

pub(super) fn run(
    cfg: EngineConfig,
    backend: Box<dyn OutputBackend>,
    rx: Receiver<(CommandId, AudioCommand)>,
    sh: Shared,
) {
    let mut core = Core::new(cfg, backend, sh);
    'outer: loop {
        if core.sh.shutdown.load(Ordering::Relaxed) {
            break;
        }
        let wait = if core.active() {
            ACTIVE_WAIT
        } else {
            IDLE_WAIT
        };
        match rx.recv_timeout(wait) {
            Ok((id, cmd)) => {
                if !core.command(id, cmd) {
                    break;
                }
                while let Ok((id, cmd)) = rx.try_recv() {
                    if !core.command(id, cmd) {
                        break 'outer;
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        core.tick();
    }
    // Release workers (cancelled on drop) and the device before the
    // thread ends, so `shutdown()` returning means everything is closed.
    core.next = None;
    core.current = None;
    core.close_pipeline();
    core.await_closed();
}

/// What a worker reported besides audio.
enum Notice {
    Ready,
    Seeked,
    SeekFailed(PlayerError),
    Failed(PlayerError),
}

/// One media being decoded into the pipeline.
struct Media {
    instance: PlaybackInstance,
    desc: MediaDescriptor,
    worker: DecoderWorker,
    info: Option<Box<SourceInfo>>,
    gain: TrackGain,
    /// To the pipeline format, set once that is known.
    conv: Option<Converter>,
    /// Blocks received but not converted yet (bounded by the worker
    /// queue size).
    queued: VecDeque<Block>,
    /// Pipeline-format samples ready to mix.
    carry: Vec<f32>,
    /// Media time of `carry[0]`.
    carry_secs: f64,
    /// Media time just past the last block received.
    decoded_secs: f64,
    worker_ended: bool,
    /// The worker stopped on this error; what it decoded before is heard
    /// first.
    fails_with: Option<PlayerError>,
    failed: Option<PlayerError>,
    seeking: Option<(u32, Option<CommandId>)>,
    load_cmd: Option<CommandId>,
    /// Belongs to the pipeline format (conversion set up).
    attached: bool,
    #[cfg(feature = "http")]
    last_icy: String,
    #[cfg(feature = "http")]
    last_reconnect: crate::http_stream::ReconnectState,
}

impl Media {
    fn spawn(
        instance: PlaybackInstance,
        desc: MediaDescriptor,
        cfg: &EngineConfig,
        src: &SourceConfig,
    ) -> Self {
        let start = desc.start_position.as_secs_f64();
        Self {
            instance,
            worker: DecoderWorker::spawn(desc.clone(), src.clone(), cfg.decode_queue_blocks),
            desc,
            info: None,
            gain: TrackGain::new(44100.0),
            conv: None,
            queued: VecDeque::new(),
            carry: Vec::new(),
            carry_secs: start,
            decoded_secs: start,
            worker_ended: false,
            fails_with: None,
            failed: None,
            seeking: None,
            load_cmd: None,
            attached: false,
            #[cfg(feature = "http")]
            last_icy: String::new(),
            #[cfg(feature = "http")]
            last_reconnect: crate::http_stream::ReconnectState::Connected,
        }
    }

    fn id(&self) -> &MediaId {
        &self.desc.id
    }

    fn offset(&self) -> f64 {
        self.desc.timeline_offset.as_secs_f64()
    }

    fn seekable(&self) -> bool {
        self.info.as_ref().is_some_and(|i| i.seekable)
    }

    fn duration_secs(&self) -> Option<f64> {
        let info = self.info.as_ref()?;
        info.track.duration.map(|d| d.as_secs_f64()).or_else(|| {
            info.total_frames
                .map(|f| f as f64 / f64::from(info.rate) + self.offset())
        })
    }

    fn exhausted(&self) -> bool {
        self.worker_ended
            && self.queued.is_empty()
            && self.carry.is_empty()
            && self.seeking.is_none()
    }

    /// Collect worker messages. Blocks of the current epoch are queued
    /// (up to `max_queue`); the rest is returned.
    fn poll(&mut self, max_queue: usize) -> Vec<Notice> {
        let mut notices = Vec::new();
        while self.queued.len() < max_queue {
            let Some(msg) = self.worker.try_recv() else {
                break;
            };
            let epoch = self.worker.epoch();
            match msg {
                WorkerMsg::Ready(info) => {
                    let start = self.offset() + info.start.as_secs_f64();
                    self.carry_secs = start;
                    self.decoded_secs = start;
                    self.info = Some(info);
                    notices.push(Notice::Ready);
                }
                WorkerMsg::Block { epoch: e, block } if e == epoch => {
                    self.decoded_secs = self.offset()
                        + (block.start_frame + block.frames() as u64) as f64
                            / f64::from(block.rate);
                    self.queued.push_back(block);
                }
                WorkerMsg::Block { .. } => {}
                WorkerMsg::Seeked { epoch: e, at } if e == epoch => {
                    let t = self.offset() + at.as_secs_f64();
                    self.carry_secs = t;
                    self.decoded_secs = t;
                    notices.push(Notice::Seeked);
                }
                WorkerMsg::SeekFailed { epoch: e, error } if e == epoch => {
                    self.carry_secs = self.decoded_secs;
                    notices.push(Notice::SeekFailed(error));
                }
                WorkerMsg::End { epoch: e } if e == epoch => {
                    self.worker_ended = true;
                }
                WorkerMsg::Failed { epoch: e, error } if e == epoch => {
                    self.worker_ended = true;
                    notices.push(Notice::Failed(error));
                }
                // Stale: from before the last seek.
                _ => {}
            }
        }
        notices
    }

    /// Move one queued block into `carry`, converted. False when nothing
    /// is queued. At the worker's end the converter's tail is added.
    fn refill(&mut self) -> bool {
        let block = self.queued.pop_front();
        let at = match &block {
            Some(block) => self.offset() + block.start_frame as f64 / f64::from(block.rate),
            None if self.worker_ended => self.decoded_secs,
            None => return false,
        };
        let Some(conv) = self.conv.as_mut() else {
            return false;
        };
        if self.carry.is_empty() {
            self.carry_secs = at - conv.held_secs();
        }
        let Some(block) = block else {
            let tail = conv.flush();
            self.carry.extend_from_slice(&tail);
            return !tail.is_empty();
        };
        if !conv.matches(block.rate, &block.layout) {
            // The format changes on the way, as from one link of a chained
            // stream to the next: what is left of the old one comes first.
            let (rate, channels) = conv.target();
            if let Ok(new) = Converter::new(block.rate, block.layout, rate, channels) {
                self.carry.extend(conv.flush());
                *conv = new;
            }
        }
        self.carry.extend(conv.convert(block.samples));
        true
    }

    /// Take the carry (at most `limit` frames of it).
    fn take_carry(&mut self, channels: usize, rate: u32, limit: Option<usize>) -> (Vec<f32>, f64) {
        let chunk = match limit {
            Some(frames) => {
                let rest = self.carry.split_off(frames * channels.max(1));
                std::mem::replace(&mut self.carry, rest)
            }
            None => std::mem::take(&mut self.carry),
        };
        let start = self.carry_secs;
        self.carry_secs += (chunk.len() / channels.max(1)) as f64 / f64::from(rate);
        (chunk, start)
    }
}

/// A chunk of audio given to the output.
struct Segment {
    /// The frame it starts at, as the output counts them.
    out_start: u64,
    instance: PlaybackInstance,
    media_secs: f64,
    /// Whose curve the equalizer follows: the louder one's in a crossfade.
    eq_of: PlaybackInstance,
    /// The samples are those of the media.
    exact: bool,
}

struct Pipeline {
    output: Output,
    rate: u32,
    layout: ChannelLayout,
    scope: Scope,
    /// What is still to be heard, the one being heard first.
    segments: VecDeque<Segment>,
    /// Everything is written: the output plays to its end.
    finished: bool,
}

impl Pipeline {
    /// Drop everything under way: what is written next begins at `next`.
    fn restart(&mut self, next: Entry) {
        self.output.ring.clear(next);
        self.scope.restart(self.output.ring.written());
        self.segments.clear();
        self.finished = false;
    }

    fn write(&mut self, samples: &[f32]) {
        self.scope.push(samples);
        self.output.ring.write(samples);
    }

    fn audible_out(&self) -> u64 {
        let ring = &self.output.ring;
        // In this order, a block given to the device meanwhile counts as
        // heard too late, not too early.
        let buffered = ring.buffered_frames();
        let lat = (ring.latency().as_secs_f64() * f64::from(self.rate)) as u64;
        ring.written().saturating_sub(buffered + lat)
    }

    fn audible(&mut self) -> Option<(PlaybackInstance, f64)> {
        let out = self.audible_out();
        while self.segments.len() > 1 && self.segments[1].out_start <= out {
            self.segments.pop_front();
        }
        let s = self.segments.front()?;
        let secs = s.media_secs + out.saturating_sub(s.out_start) as f64 / f64::from(self.rate);
        Some((s.instance, secs.max(0.0)))
    }
}

/// An output on its way out: kept until its fade has been heard.
struct Closing {
    output: Output,
    deadline: Instant,
}

impl Closing {
    fn done(&self) -> bool {
        Instant::now() >= self.deadline
            || (self.output.ring.is_silent() && self.output.ring.latency().is_zero())
    }
}

/// An output that would not open is tried again.
#[derive(Clone, Copy)]
struct Reopen {
    due: Instant,
    attempts: u32,
    rate: u32,
    layout: ChannelLayout,
    /// Where to go on.
    position: f64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EndAction {
    Finished,
    StartNext,
    /// Report the error the media ended on.
    Fail,
}

struct Core {
    cfg: EngineConfig,
    src: SourceConfig,
    backend: Box<dyn OutputBackend>,
    sh: Shared,
    settings: AudioSettings,
    /// The curve being heard, and the media whose auto preset it is, as
    /// last announced.
    eq_active: EqCurve,
    eq_auto_for: Option<MediaId>,
    /// This one plays with the curve set by hand, though it has a preset.
    eq_by_hand: Option<PlaybackInstance>,
    pipeline: Option<Pipeline>,
    closing: Option<Closing>,
    current: Option<Media>,
    next_desc: Option<MediaDescriptor>,
    next: Option<Media>,
    next_failed: bool,
    state: PlayerState,
    paused: bool,
    /// The fade to a pause: since when, and how long. Kept until playback
    /// resumes: the volume coming back earlier would be heard under the end
    /// of the pause's own fade.
    fade_out: Option<(Instant, Duration)>,
    instance_seq: u64,
    last_error: Option<PlayerError>,
    /// Transitions waiting to become audible.
    pending_loaded: VecDeque<(u64, PlaybackInstance, TrackInfo)>,
    /// For each of these transitions, the media it leaves: written to the
    /// output to its end, but still to be heard. The first one is `shown`.
    leaving: VecDeque<Media>,
    /// The media the snapshot and position describe.
    shown: Option<(PlaybackInstance, TrackInfo)>,
    end_action: Option<EndAction>,
    crossfading: bool,
    stop_after_current: bool,
    output_reopens: u32,
    reopen: Option<Reopen>,
    last_position: Instant,
    /// The position jumped: say so now, playing or not.
    position_due: bool,
    last_snapshot: Instant,
    last_visuals: Instant,
    /// Until when the visualisations are worth working out.
    watched_until: Option<Instant>,
    /// Something else than silence is published.
    visuals_shown: bool,
    seq: u64,
    dirty: bool,
    /// Events of this turn, released after the snapshot that reflects
    /// them is published: a consumer never sees an event the snapshot
    /// does not show yet.
    outbox: std::cell::RefCell<Vec<AudioEvent>>,
}

/// The rate to play a media of `rate` at: its own, or the nearest simple
/// ratio of it that the chain works at.
fn playable_rate(rate: u32) -> u32 {
    let mut rate = rate.max(1);
    while rate < *SAMPLE_RATES.start() {
        rate *= 2;
    }
    while rate > *SAMPLE_RATES.end() {
        rate /= 2;
    }
    rate
}

fn layout_for(channels: u16) -> ChannelLayout {
    ChannelLayout::default_for(channels).unwrap_or(ChannelLayout::STEREO)
}

impl Core {
    fn new(cfg: EngineConfig, backend: Box<dyn OutputBackend>, sh: Shared) -> Self {
        let src = SourceConfig {
            #[cfg(feature = "http")]
            http: cfg.http,
        };
        let settings = AudioSettings::default();
        Self {
            src,
            backend,
            sh,
            eq_active: settings.eq,
            eq_auto_for: None,
            eq_by_hand: None,
            settings,
            pipeline: None,
            closing: None,
            current: None,
            next_desc: None,
            next: None,
            next_failed: false,
            state: PlayerState::Idle,
            paused: false,
            fade_out: None,
            instance_seq: 0,
            last_error: None,
            pending_loaded: VecDeque::new(),
            leaving: VecDeque::new(),
            shown: None,
            end_action: None,
            crossfading: false,
            stop_after_current: false,
            output_reopens: 0,
            reopen: None,
            last_position: Instant::now(),
            position_due: false,
            last_snapshot: Instant::now(),
            last_visuals: Instant::now(),
            watched_until: None,
            visuals_shown: false,
            seq: 0,
            dirty: true,
            outbox: Default::default(),
            cfg,
        }
    }

    fn emit(&self, e: AudioEvent) {
        self.outbox.borrow_mut().push(e);
    }

    fn complete(
        &self,
        id: CommandId,
        instance: Option<PlaybackInstance>,
        result: Result<(), PlayerError>,
    ) {
        if id.0 != 0 {
            self.emit(AudioEvent::CommandCompleted {
                id,
                instance,
                result,
            });
        }
    }

    fn set_state(&mut self, s: PlayerState) {
        if self.state != s {
            self.state = s;
            self.dirty = true;
        }
    }

    fn active(&self) -> bool {
        let preparing = |m: &Option<Media>| {
            m.as_ref()
                .is_some_and(|m| m.info.is_none() && m.failed.is_none())
        };
        (self.current.is_some() && !self.paused)
            || preparing(&self.current)
            || preparing(&self.next)
            || self.current.as_ref().is_some_and(|c| c.seeking.is_some())
            || self.pipeline.as_ref().is_some_and(|p| p.finished)
            || self.reopen.is_some()
            || self.closing.is_some()
    }

    fn new_instance(&mut self) -> PlaybackInstance {
        self.instance_seq += 1;
        PlaybackInstance(self.instance_seq)
    }

    // ---------------------------------------------------------------
    // Parameters

    /// What the chain does with `curve`, under the fade-out in progress.
    fn params(&self, curve: &EqCurve) -> DspParams {
        let fade = self.fade_out.map_or(1.0, |(since, len)| {
            let done = since.elapsed().as_secs_f32() / len.as_secs_f32();
            (1.0 - done.min(1.0)).powi(2)
        });
        let mut params = self.settings.dsp_params(curve);
        params.volume *= fade;
        params
    }

    /// The curve `instance` plays with, and its media if it is an auto
    /// preset.
    fn curve_of(&self, instance: Option<PlaybackInstance>) -> (EqCurve, Option<&MediaId>) {
        let mut playing = self.leaving.iter().chain(&self.current).chain(&self.next);
        let media = playing.find(|m| Some(m.instance) == instance);
        media
            .filter(|_| self.eq_by_hand != instance)
            .and_then(|m| Some((self.settings.eq_auto.resolve(m.id().as_str())?, m.id())))
            .map_or((self.settings.eq, None), |(curve, id)| (curve, Some(id)))
    }

    /// Whose curve is heard, once something is.
    fn eq_heard(&self) -> Option<PlaybackInstance> {
        let segment = self.pipeline.as_ref().and_then(|p| p.segments.front());
        let current = self.current.as_ref().filter(|c| c.attached);
        segment.map(|s| s.eq_of).or(current.map(|c| c.instance))
    }

    /// Tell the output what to do with everything it was given.
    fn send_plan(&mut self) {
        let Some(p) = self.pipeline.as_ref() else {
            return;
        };
        let mut plan: Vec<Stretch> = Vec::new();
        let mut before = None;
        for s in &p.segments {
            if before.replace((s.eq_of, s.exact)) == Some((s.eq_of, s.exact)) {
                continue;
            }
            let params = self.params(&self.curve_of(Some(s.eq_of)).0);
            let last = plan.last();
            if last.is_none_or(|last| (last.params, last.exact) != (params, s.exact)) {
                plan.push(Stretch {
                    from: s.out_start,
                    params,
                    exact: s.exact,
                });
            }
        }
        if let Some(p) = self.pipeline.as_mut() {
            p.output.ring.plan(&plan);
        }
    }

    /// A setting of the sound changed: it is heard at once.
    fn apply_params(&mut self) {
        let p = self.params(&self.settings.eq);
        for m in [self.current.as_mut(), self.next.as_mut()]
            .into_iter()
            .flatten()
        {
            m.gain.update(&p);
        }
        self.send_plan();
        self.dirty = true;
    }

    fn echo_eq(&self) {
        self.emit(AudioEvent::EqualizerUpdated {
            enabled: self.settings.eq_enabled,
            curve: self.eq_active,
        });
    }

    /// Announce the curve being heard, if it is another one. Whether it is.
    fn show_eq(&mut self) -> bool {
        let (curve, auto_for) = self.curve_of(self.eq_heard());
        let auto_for = auto_for.cloned();
        if curve == self.eq_active && auto_for == self.eq_auto_for {
            return false;
        }
        self.eq_active = curve;
        if auto_for != self.eq_auto_for {
            self.eq_auto_for = auto_for.clone();
            self.emit(AudioEvent::EqAutoApplied(auto_for));
        }
        self.echo_eq();
        self.dirty = true;
        true
    }

    /// The curves changed, or the presets.
    fn apply_eq(&mut self) {
        self.apply_params();
        if !self.show_eq() {
            self.echo_eq();
        }
    }

    /// The curve set by hand. While an auto preset plays, it takes its
    /// place (the contract of EQ AUTO).
    fn set_eq(&mut self, curve: EqCurve) {
        self.settings.eq = curve.sanitized();
        self.eq_by_hand = self.eq_heard();
        self.apply_eq();
    }

    // ---------------------------------------------------------------
    // Commands

    fn command(&mut self, id: CommandId, cmd: AudioCommand) -> bool {
        use AudioCommand::*;
        match cmd {
            Load { media, paused } => self.load(id, media, paused),
            Resume => self.resume(id),
            Pause => self.pause(id),
            FadeOut(len) => self.fade_out(id, len),
            Stop => {
                self.stop_all();
                self.set_state(PlayerState::Idle);
                self.emit(AudioEvent::Stopped);
                self.complete(id, None, Ok(()));
            }
            Seek(pos) => self.seek(id, pos),
            SetNext(desc) => {
                self.set_next(desc);
                self.complete(id, None, Ok(()));
            }
            SetVolume(v) => {
                self.settings.volume = if v.is_finite() {
                    v.clamp(0.0, crate::MAX_VOLUME)
                } else {
                    1.0
                };
                self.apply_params();
                self.emit(AudioEvent::VolumeUpdated(
                    self.settings.volume,
                    self.settings.muted,
                ));
            }
            SetMute(m) => {
                self.settings.muted = m;
                self.apply_params();
                self.emit(AudioEvent::VolumeUpdated(self.settings.volume, m));
            }
            SetBalance(b) => {
                self.settings.balance = if b.is_finite() {
                    b.clamp(-1.0, 1.0)
                } else {
                    0.0
                };
                self.apply_params();
                self.emit(AudioEvent::BalanceUpdated(self.settings.balance));
            }
            SetRepeatMode(mode) => {
                if mode != self.settings.repeat {
                    // The prepared successor depends on the mode.
                    self.next = None;
                    self.next_failed = false;
                }
                self.settings.repeat = mode;
                self.dirty = true;
                self.emit(AudioEvent::RepeatModeUpdated(mode));
            }
            SetStopAfterCurrent(armed) => {
                self.stop_after_current = armed;
                if armed {
                    self.next = None;
                }
                self.dirty = true;
            }
            SetEqualizerEnabled(on) => {
                self.settings.eq_enabled = on;
                self.apply_params();
                self.echo_eq();
            }
            SetEqualizerCurve(curve) => self.set_eq(curve),
            SetCrossfade(on, secs) => {
                self.settings.crossfade.enabled = on;
                self.settings.crossfade.seconds = if secs.is_finite() {
                    secs.clamp(0.5, 30.0)
                } else {
                    3.0
                };
                self.dirty = true;
            }
            SetReplayGainMode(mode) => {
                self.settings.replaygain = mode;
                self.apply_params();
                self.emit(AudioEvent::ReplayGainUpdated(mode));
            }
            SetReplayGainPreventClipping(on) => {
                self.settings.replaygain_prevent_clipping = on;
                self.apply_params();
            }
            SetMono(on) => {
                self.settings.mono = on;
                self.apply_params();
            }
            SetLoudnessEnabled(on) => {
                self.settings.loudness = on;
                self.apply_params();
                self.emit(AudioEvent::LoudnessUpdated(on));
            }
            SetOutputDevice(name) => {
                self.set_output_device(name);
            }
            SetEqAuto(on) => {
                self.settings.eq_auto.enabled = on;
                self.eq_by_hand = None;
                self.apply_params();
                self.show_eq();
            }
            SetEqAutoPreset(media, curve) => {
                let presets = &mut self.settings.eq_auto.presets;
                match curve {
                    Some(c) => {
                        presets.insert(media.as_str().to_string(), c.sanitized());
                        let heard = self.leaving.front().or(self.current.as_ref());
                        if heard.is_some_and(|m| *m.id() == media) {
                            self.eq_by_hand = None;
                        }
                    }
                    None => {
                        presets.remove(media.as_str());
                    }
                }
                self.apply_params();
                self.show_eq();
            }
            ApplySettings(s) => {
                let s = s.sanitized();
                let repeat_changed = s.repeat != self.settings.repeat;
                self.set_output_device(s.output_device.clone());
                self.settings = s;
                if repeat_changed {
                    self.next = None;
                }
                self.eq_by_hand = None;
                self.apply_eq();
                self.emit(AudioEvent::VolumeUpdated(
                    self.settings.volume,
                    self.settings.muted,
                ));
                self.emit(AudioEvent::BalanceUpdated(self.settings.balance));
                self.emit(AudioEvent::ReplayGainUpdated(self.settings.replaygain));
                self.emit(AudioEvent::LoudnessUpdated(self.settings.loudness));
                self.emit(AudioEvent::RepeatModeUpdated(self.settings.repeat));
                self.complete(id, None, Ok(()));
            }
            OutputRouteChanged => {
                let r = self.reopen_output(false);
                self.complete(id, self.current.as_ref().map(|m| m.instance), r);
            }
            Shutdown => return false,
        }
        true
    }

    /// Playback moves to the device at once, from the audible position.
    fn set_output_device(&mut self, name: Option<String>) {
        if name == self.settings.output_device {
            return;
        }
        self.settings.output_device = name.clone();
        self.emit(AudioEvent::OutputDeviceUpdated(name));
        if let Err(error) = self.reopen_output(false) {
            self.report(error, false);
        }
    }

    /// Commands still waiting on a media that is being dropped get their
    /// answer now: cancelled.
    fn cancel_pending(&mut self) {
        if let Some(c) = self.current.as_mut() {
            let instance = c.instance;
            let pending = [c.load_cmd.take(), c.seeking.take().and_then(|s| s.1)];
            for id in pending.into_iter().flatten() {
                self.complete(id, Some(instance), Err(PlayerError::cancelled()));
            }
        }
    }

    fn stop_all(&mut self) {
        self.cancel_pending();
        self.current = None;
        self.next = None;
        self.next_desc = None;
        self.next_failed = false;
        self.close_pipeline();
        self.pending_loaded.clear();
        self.leaving.clear();
        self.shown = None;
        self.end_action = None;
        self.crossfading = false;
        self.paused = false;
        self.fade_out = None;
        self.stop_after_current = false;
        self.reopen = None;
        self.dirty = true;
    }

    fn load(&mut self, id: CommandId, desc: MediaDescriptor, paused: bool) {
        self.cancel_pending();
        // A previous media's buffered audio must not play under the new
        // one; the output itself stays open if the format allows it.
        if let Some(p) = self.pipeline.as_mut() {
            p.restart(Entry::TrackStart);
        }
        self.next = None;
        self.next_desc = None;
        self.next_failed = false;
        self.pending_loaded.clear();
        self.leaving.clear();
        self.end_action = None;
        self.crossfading = false;
        self.stop_after_current = false;
        self.last_error = None;
        self.reopen = None;
        let instance = self.new_instance();
        let mut m = Media::spawn(instance, desc, &self.cfg, &self.src);
        m.load_cmd = Some(id);
        self.current = Some(m);
        self.paused = paused;
        self.fade_out = None;
        if let Some(p) = self.pipeline.as_mut() {
            p.output.set_paused(true);
        }
        self.set_state(PlayerState::Preparing);
    }

    fn resume(&mut self, id: CommandId) {
        let Some(cur) = self.current.as_mut() else {
            return self.complete(id, None, Err(PlayerError::invalid("nothing loaded")));
        };
        let instance = cur.instance;
        self.fade_out = None;
        if let Some(err) = cur.failed.clone() {
            if !err.recoverable {
                return self.complete(id, Some(instance), Err(err));
            }
            // Retry from where the listener was (seekable) or rejoin the
            // live edge, under the same instance.
            let pos = self.position_secs();
            self.retry_current(Duration::from_secs_f64(pos), Some(id));
            self.paused = false;
            return;
        }
        self.send_plan();
        match self.state {
            PlayerState::Preparing => {
                self.paused = false;
                self.complete(id, Some(instance), Ok(()));
            }
            PlayerState::Ready
            | PlayerState::Paused
            | PlayerState::Buffering
            | PlayerState::Playing => {
                self.paused = false;
                if let Some(p) = self.pipeline.as_mut() {
                    p.output.set_paused(false);
                }
                let seeking = self.current.as_ref().is_some_and(|c| c.seeking.is_some());
                self.set_state(if seeking {
                    PlayerState::Buffering
                } else {
                    PlayerState::Playing
                });
                self.emit(AudioEvent::Playing);
                self.complete(id, Some(instance), Ok(()));
            }
            _ => self.complete(
                id,
                Some(instance),
                Err(PlayerError::invalid("nothing to resume")),
            ),
        }
    }

    fn pause(&mut self, id: CommandId) {
        let Some(instance) = self.current.as_ref().map(|c| c.instance) else {
            return self.complete(id, None, Err(PlayerError::invalid("nothing loaded")));
        };
        if !self.paused {
            self.paused = true;
            if let Some(p) = self.pipeline.as_mut() {
                p.output.set_paused(true);
            }
            if matches!(self.state, PlayerState::Playing | PlayerState::Buffering) {
                self.set_state(PlayerState::Paused);
                self.emit(AudioEvent::Paused);
            }
        }
        self.complete(id, Some(instance), Ok(()));
    }

    fn fade_out(&mut self, id: CommandId, len: Option<Duration>) {
        if !self.is_playing() {
            return self.complete(id, None, Err(PlayerError::invalid("nothing playing")));
        }
        // Divided by: a fade of no length is a pause.
        let len = len.map(|l| l.max(Duration::from_millis(1)));
        self.fade_out = len.map(|len| (Instant::now(), len));
        self.send_plan();
        let instance = self.current.as_ref().map(|c| c.instance);
        self.complete(id, instance, Ok(()));
    }

    fn poll_fade_out(&mut self) {
        let Some((since, len)) = self.fade_out.filter(|_| !self.paused) else {
            return;
        };
        if !self.is_playing() {
            self.fade_out = None;
        } else if since.elapsed() >= len {
            self.pause(CommandId(0));
        } else {
            self.send_plan();
        }
    }

    /// Something is heard, or will be as soon as its data is there.
    fn is_playing(&self) -> bool {
        use PlayerState::{Buffering, Playing, Preparing};
        !self.paused && matches!(self.state, Preparing | Playing | Buffering)
    }

    /// Restart the current media's worker at `at` (resume after an
    /// error). Same instance; completion reported on readiness.
    fn retry_current(&mut self, at: Duration, cmd: Option<CommandId>) {
        let Some(old) = self.current.take() else {
            return;
        };
        let seekable = old.info.as_ref().is_some_and(|i| i.seekable);
        let desc = if seekable {
            old.desc
                .clone()
                .starting_at(at.max(old.desc.timeline_offset))
        } else {
            old.desc.clone()
        };
        let mut m = Media::spawn(old.instance, desc, &self.cfg, &self.src);
        m.load_cmd = cmd;
        self.current = Some(m);
        if let Some(p) = self.pipeline.as_mut() {
            p.restart(Entry::MidTrack);
        }
        self.last_error = None;
        self.set_state(PlayerState::Preparing);
    }

    fn seek(&mut self, id: CommandId, pos: Duration) {
        let Some(heard) = self.leaving.front().or(self.current.as_ref()) else {
            return self.complete(id, None, Err(PlayerError::invalid("nothing loaded")));
        };
        let instance = heard.instance;
        let refused = if heard.info.is_none() {
            Some(PlayerError::invalid(
                "media still preparing; set start_position instead",
            ))
        } else if !heard.seekable() {
            Some(PlayerError::unsupported("this media cannot seek"))
        } else if pos < heard.desc.timeline_offset {
            Some(PlayerError::invalid(
                "position is before the delivered part of the media; request a new delivery",
            ))
        } else {
            None
        };
        if let Some(error) = refused {
            return self.complete(id, Some(instance), Err(error));
        }
        self.return_to_heard();
        self.position_due = true;
        // Where to go on once there is an output again.
        if let Some(reopen) = self.reopen.as_mut() {
            reopen.position = pos.as_secs_f64();
        }
        let cur = self.current.as_mut().expect("checked");
        if cur.failed.is_some() {
            return self.retry_current(pos, Some(id));
        }
        let to = pos - cur.desc.timeline_offset;
        let epoch = cur.worker.seek(to);
        cur.seeking = Some((epoch, Some(id)));
        cur.queued.clear();
        cur.carry.clear();
        cur.carry_secs = pos.as_secs_f64();
        cur.worker_ended = false;
        cur.fails_with = None;
        if let Some(c) = cur.conv.as_mut() {
            c.reset();
        }
        // A fade in progress is abandoned: the incoming media will be
        // prepared again from its start.
        if self.crossfading {
            self.next = None;
            self.crossfading = false;
        }
        self.end_action = None;
        if let Some(p) = self.pipeline.as_mut() {
            p.restart(if to.is_zero() {
                Entry::TrackStart
            } else {
                Entry::MidTrack
            });
        }
        if !self.paused {
            self.set_state(PlayerState::Buffering);
        }
    }

    /// The end of a media can still be on its way to the listener when its
    /// successor is already the current one. A command about what is heard
    /// makes the first current again; its successor is prepared anew.
    fn return_to_heard(&mut self) {
        let Some(mut heard) = self.leaving.pop_front() else {
            return;
        };
        let after = self.leaving.pop_front().or_else(|| self.current.take());
        self.leaving.clear();
        self.pending_loaded.clear();
        self.next = None;
        self.next_failed = false;
        self.next_desc = match self.settings.repeat {
            RepeatMode::One => None,
            _ => after.map(|m| m.desc),
        };
        self.crossfading = false;
        heard.gain.update(&self.params(&self.settings.eq));
        self.current = Some(heard);
        self.dirty = true;
    }

    fn set_next(&mut self, desc: Option<MediaDescriptor>) {
        let same = match (&desc, &self.next_desc) {
            (Some(a), Some(b)) => a.id == b.id && a.start_position == b.start_position,
            (None, None) => true,
            _ => false,
        };
        if same {
            return;
        }
        if self.crossfading {
            // The fade was into the media being replaced: back to the
            // current media's curve, the new successor fades in later.
            self.crossfading = false;
            let next = self.next.as_ref().map(|n| n.instance);
            let current = self.current.as_ref().map(|c| c.instance);
            if let (Some(p), Some(current)) = (self.pipeline.as_mut(), current) {
                let faded = p.segments.iter_mut().filter(|s| Some(s.eq_of) == next);
                faded.for_each(|s| s.eq_of = current);
            }
            self.send_plan();
        }
        self.next = None;
        self.next_failed = false;
        self.next_desc = desc;
        self.dirty = true;
    }

    /// What follows the current media: itself under Repeat One, else
    /// what the host set.
    fn effective_next(&self) -> Option<MediaDescriptor> {
        if self.stop_after_current {
            return None;
        }
        if self.settings.repeat == RepeatMode::One {
            let cur = self.current.as_ref()?;
            return Some(cur.desc.clone().starting_at(cur.desc.timeline_offset));
        }
        self.next_desc.clone()
    }

    // ---------------------------------------------------------------
    // Pipeline

    /// Format of the output for a media: (rate, layout).
    fn pipeline_format(&self, info: &SourceInfo) -> (u32, ChannelLayout) {
        let channels = info.layout.channels();
        match self.cfg.output_policy {
            OutputPolicy::NativePerMedia
                if channels > 2 && self.settings.multichannel == MultichannelMode::Passthrough =>
            {
                (playable_rate(info.rate), info.layout)
            }
            // Mono on both sides: the balance works, and stereo that follows
            // comes without a gap.
            OutputPolicy::NativePerMedia => (playable_rate(info.rate), ChannelLayout::STEREO),
            OutputPolicy::Fixed {
                sample_rate,
                channels,
            } => (sample_rate, layout_for(channels)),
        }
    }

    fn compatible(&self, info: &SourceInfo) -> bool {
        let Some(p) = self.pipeline.as_ref() else {
            return false;
        };
        let (rate, layout) = self.pipeline_format(info);
        p.rate == rate && p.layout == layout
    }

    /// Let go of the output. One that is playing fades out and closes a
    /// moment later, in `tick`.
    fn close_pipeline(&mut self) {
        let Some(mut p) = self.pipeline.take() else {
            return;
        };
        if p.finished && p.output.ring.is_drained() {
            return;
        }
        p.output.set_paused(true);
        self.closing = Some(Closing {
            deadline: Instant::now() + p.output.ring.latency() + CLOSE_TIMEOUT,
            output: p.output,
        });
    }

    fn poll_closing(&mut self) {
        if self.closing.as_ref().is_some_and(|c| c.done()) {
            self.closing = None;
        }
    }

    /// Only one output is ever open: an exclusive device refuses a second
    /// one, and a pull host has a single slot.
    fn await_closed(&mut self) {
        loop {
            self.poll_closing();
            if self.closing.is_none() {
                return;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn open_pipeline(&mut self, rate: u32, layout: ChannelLayout) -> Result<(), PlayerError> {
        self.close_pipeline();
        self.await_closed();
        let scope =
            Scope::new(rate, &layout).map_err(|e| PlayerError::unsupported(e.to_string()))?;
        let mut output = self.backend.open(&OutputRequest {
            sample_rate: rate,
            channels: layout.channels(),
            device: self.settings.output_device.clone(),
        })?;
        output.set_paused(self.paused);
        self.emit(AudioEvent::OutputChanged(output.info.clone()));
        self.pipeline = Some(Pipeline {
            output,
            rate,
            layout,
            scope,
            segments: VecDeque::new(),
            finished: false,
        });
        Ok(())
    }

    /// Set up `m`'s conversion to the pipeline format.
    fn attach(&self, m: &mut Media) -> Result<(), PlayerError> {
        let info = m.info.as_ref().expect("ready");
        let (rate, layout) = self.pipeline_format(info);
        let conv = Converter::new(info.rate, info.layout, rate, layout.channels())?;
        m.conv = Some(conv);
        m.gain = TrackGain::new(rate as f32);
        let params = self.params(&self.settings.eq);
        m.gain
            .set_media(info.track.gain, m.desc.listening_context, &params);
        m.attached = true;
        Ok(())
    }

    /// The current media became ready: make sure the output fits it and
    /// announce it.
    fn start_current(&mut self) -> Result<(), PlayerError> {
        let mut cur = self.current.take().expect("current");
        let result = (|| {
            let info = cur.info.as_ref().expect("ready");
            if !self.compatible(info) || self.pipeline.as_ref().is_some_and(|p| p.finished) {
                let (rate, layout) = self.pipeline_format(info);
                self.open_pipeline(rate, layout)?;
            }
            self.attach(&mut cur)
        })();
        let instance = cur.instance;
        let track = cur.info.as_ref().map(|i| i.track.clone());
        let live = cur.info.as_ref().is_some_and(|i| i.live);
        let entry = if live || cur.carry_secs > 0.0 {
            Entry::MidTrack
        } else {
            Entry::TrackStart
        };
        self.current = Some(cur);
        result?;
        if let Some(p) = self.pipeline.as_mut() {
            p.restart(entry);
            p.output.set_paused(self.paused);
        }
        let track = track.expect("ready");
        self.announce(u64::MAX);
        self.shown = Some((instance, track.clone()));
        self.position_due = true;
        self.emit(AudioEvent::TrackLoaded { instance, track });
        self.show_eq();
        Ok(())
    }

    /// Replace the output and go on from what was being heard. A device
    /// that is `gone` has no fade to wait for.
    fn reopen_output(&mut self, gone: bool) -> Result<(), PlayerError> {
        let Some(p) = self.pipeline.as_ref() else {
            return Ok(());
        };
        let (rate, layout) = (p.rate, p.layout);
        let position = self.position_secs();
        if gone {
            self.pipeline = None;
        }
        self.try_reopen(Reopen {
            due: Instant::now(),
            attempts: 0,
            rate,
            layout,
            position,
        })
    }

    fn try_reopen(&mut self, reopen: Reopen) -> Result<(), PlayerError> {
        let opened = self.open_pipeline(reopen.rate, reopen.layout);
        if opened.is_ok() {
            self.output_reopens += 1;
            self.reopen = None;
            self.resync_after_reopen(reopen.position);
        } else {
            self.reopen = Some(Reopen {
                due: Instant::now() + REOPEN_RETRY,
                attempts: reopen.attempts + 1,
                ..reopen
            });
        }
        opened
    }

    /// After a new output replaced a lost one: what was queued in the
    /// old one is gone, so a seekable media goes back to what was being
    /// heard; a live one just continues.
    fn resync_after_reopen(&mut self, mut pos: f64) {
        match self.leaving.front().map(Media::seekable) {
            Some(true) => self.return_to_heard(),
            // Its end is lost: on with what follows, from the start.
            Some(false) => {
                self.announce(u64::MAX);
                pos = self
                    .current
                    .as_ref()
                    .map_or(0.0, |c| c.desc.start_position.as_secs_f64());
            }
            None => {}
        }
        // The end was queued in the old output: it is reached again.
        self.end_action = None;
        if let Some(p) = self.pipeline.as_mut() {
            p.restart(Entry::MidTrack);
        }
        let Some(cur) = self.current.as_mut() else {
            return;
        };
        if let Some(info) = cur.info.as_ref()
            && info.seekable
            && cur.failed.is_none()
        {
            let off = cur.offset();
            let to = Duration::from_secs_f64((pos - off).max(0.0));
            let epoch = cur.worker.seek(to);
            cur.seeking = Some((epoch, None));
            cur.queued.clear();
            cur.carry.clear();
            cur.carry_secs = pos;
            cur.worker_ended = false;
            cur.fails_with = None;
            if let Some(c) = cur.conv.as_mut() {
                c.reset();
            }
        }
        self.next = None;
        self.crossfading = false;
    }

    // ---------------------------------------------------------------
    // Turn

    fn tick(&mut self) {
        self.poll_current();
        self.poll_next();
        self.poll_closing();
        self.check_output();
        self.poll_fade_out();
        self.fill();
        self.handle_end();
        self.maybe_prepare_next();
        self.track_audible();
        self.publish();
    }

    fn poll_current(&mut self) {
        let max = self.cfg.decode_queue_blocks;
        let Some(cur) = self.current.as_mut() else {
            return;
        };
        let notices = cur.poll(max);
        for n in notices {
            let cur = self.current.as_mut().expect("current");
            let instance = cur.instance;
            match n {
                Notice::Ready => {
                    let cmd = cur.load_cmd.take();
                    match self.start_current() {
                        Ok(()) => {
                            self.complete(cmd.unwrap_or(CommandId(0)), Some(instance), Ok(()));
                            if self.paused {
                                self.set_state(PlayerState::Ready);
                            } else {
                                self.set_state(PlayerState::Playing);
                                self.emit(AudioEvent::Playing);
                            }
                        }
                        Err(e) => self.fail_current(e, cmd),
                    }
                }
                Notice::Seeked => {
                    let (cmd, pos) = (cur.seeking.take().and_then(|s| s.1), cur.carry_secs);
                    self.complete(cmd.unwrap_or(CommandId(0)), Some(instance), Ok(()));
                    self.emit(AudioEvent::Seeked {
                        instance,
                        position: Duration::from_secs_f64(pos.max(0.0)),
                    });
                    self.position_due = true;
                    if !self.paused {
                        self.set_state(PlayerState::Playing);
                    }
                    self.dirty = true;
                }
                Notice::SeekFailed(e) => {
                    let cmd = cur.seeking.take().and_then(|s| s.1);
                    // The worker went back to decoding where it was; let
                    // the caller know the target was not reached.
                    self.complete(cmd.unwrap_or(CommandId(0)), Some(instance), Err(e.clone()));
                    self.position_due = true;
                    self.report(e, false);
                    if !self.paused {
                        self.set_state(PlayerState::Playing);
                    }
                }
                Notice::Failed(e) => {
                    let cmd = cur.load_cmd.take().or(cur.seeking.take().and_then(|s| s.1));
                    if cur.attached && cmd.is_none() {
                        cur.fails_with = Some(e);
                    } else {
                        self.fail_current(e, cmd);
                    }
                }
            }
        }
    }

    fn fail_current(&mut self, e: PlayerError, cmd: Option<CommandId>) {
        let instance = self.current.as_ref().map(|c| c.instance);
        if let Some(c) = self.current.as_mut() {
            c.failed = Some(e.clone());
        }
        self.complete(cmd.unwrap_or(CommandId(0)), instance, Err(e.clone()));
        self.last_error = Some(e.clone());
        self.set_state(PlayerState::Error);
        self.report(e, true);
    }

    /// An error of the current media, `fatal` when it stopped it.
    fn report(&self, error: PlayerError, fatal: bool) {
        let current = self.current.as_ref();
        self.emit(AudioEvent::Error {
            instance: current.map(|c| c.instance),
            media_id: current.map(|c| c.id().clone()),
            error,
            fatal,
        });
    }

    fn poll_next(&mut self) {
        let max = self.cfg.decode_queue_blocks;
        let Some(next) = self.next.as_mut() else {
            return;
        };
        for n in next.poll(max) {
            match n {
                Notice::Ready => {
                    let next = self.next.take().expect("next");
                    let mut next = next;
                    let ok = next.info.as_ref().is_some_and(|i| {
                        matches!(self.cfg.output_policy, OutputPolicy::Fixed { .. })
                            || self.compatible(i)
                    });
                    if ok && let Err(e) = self.attach(&mut next) {
                        next.failed = Some(e);
                    }
                    let id = next.id().clone();
                    match next.failed.clone() {
                        None => self.emit(AudioEvent::NextPrepared { media_id: id }),
                        Some(error) => {
                            self.emit(AudioEvent::NextFailed {
                                media_id: id,
                                error,
                            });
                            self.next_failed = true;
                            self.dirty = true;
                            return;
                        }
                    }
                    self.next = Some(next);
                    self.dirty = true;
                }
                Notice::Failed(error) => {
                    let id = self.next.as_ref().map(|n| n.id().clone()).expect("next");
                    self.next = None;
                    self.next_failed = true;
                    self.dirty = true;
                    self.emit(AudioEvent::NextFailed {
                        media_id: id,
                        error,
                    });
                    return;
                }
                Notice::Seeked | Notice::SeekFailed(_) => {}
            }
        }
    }

    fn check_output(&mut self) {
        if let Some(reopen) = self.reopen
            && Instant::now() >= reopen.due
            && self.pipeline.is_none()
            && let Err(e) = self.try_reopen(reopen)
            && reopen.attempts >= REOPEN_ATTEMPTS
        {
            self.reopen = None;
            self.fail_current(e.with_recoverable(true), None);
        }
        let fault = self.pipeline.as_mut().and_then(|p| p.output.take_fault());
        if let Some(f) = fault {
            let msg = match &f {
                OutputFault::DeviceLost(m) | OutputFault::Failed(m) => m.clone(),
                OutputFault::RouteChanged => "audio route changed".into(),
            };
            if !matches!(f, OutputFault::RouteChanged) {
                self.report(PlayerError::new(ErrorCategory::Output, msg), false);
            }
            let gone = !matches!(f, OutputFault::RouteChanged);
            if self.reopen_output(gone).is_err() {
                self.pipeline = None;
            }
        }
    }

    fn position_secs(&mut self) -> f64 {
        let fallback = match self.reopen {
            Some(reopen) => reopen.position,
            None => self.current.as_ref().map_or(0.0, |c| c.carry_secs),
        };
        let shown = self.shown.as_ref().map(|s| s.0);
        match self.pipeline.as_mut().and_then(|p| p.audible()) {
            Some((inst, secs)) if Some(inst) == shown => secs,
            _ => fallback,
        }
    }

    /// Produce and write chunks while the output wants them.
    fn fill(&mut self) {
        if self.paused {
            return;
        }
        let Some(cur) = self.current.as_ref() else {
            return;
        };
        if !cur.attached || cur.failed.is_some() || cur.seeking.is_some() {
            return;
        }
        for _ in 0..FILL_BUDGET {
            let Some(p) = self.pipeline.as_mut() else {
                return;
            };
            if p.finished || !p.output.ring.wants_data() {
                return;
            }
            match self.next_chunk() {
                Some((chunk, segment)) => {
                    if self.state == PlayerState::Buffering {
                        self.set_state(PlayerState::Playing);
                        self.emit(AudioEvent::Playing);
                    }
                    self.write_chunk(&chunk, segment);
                }
                None => {
                    let starving = self.current.as_ref().is_some_and(|c| !c.worker_ended);
                    if starving && self.is_running_dry() && self.state == PlayerState::Playing {
                        self.set_state(PlayerState::Buffering);
                        self.emit(AudioEvent::Buffering);
                    }
                    return;
                }
            }
        }
    }

    fn is_running_dry(&self) -> bool {
        self.pipeline.as_ref().is_some_and(|p| {
            let buffered = p.output.ring.buffered_frames() as f64;
            buffered < BUFFERING_SECS * f64::from(p.rate)
        })
    }

    /// Fill a media's carry from its queue; false when it has nothing.
    fn ensure_carry(m: &mut Media) -> bool {
        while m.carry.is_empty() {
            if !m.refill() {
                return false;
            }
        }
        true
    }

    /// Next chunk to write: the current media's carry, mixed with the
    /// incoming media inside the crossfade window. Per-media gains are
    /// applied before mixing.
    fn next_chunk(&mut self) -> Option<(Vec<f32>, Segment)> {
        let max = self.cfg.decode_queue_blocks;
        let p = self.pipeline.as_ref()?;
        let (rate, ch) = (p.rate, usize::from(p.layout.channels()));
        let (out_start, device_bits) = (p.output.ring.written(), p.output.info.device_bits);
        let xf_secs = f64::from(self.settings.crossfade.seconds);
        let xf_on = self.settings.crossfade.enabled
            && !self.stop_after_current
            && self.settings.repeat != RepeatMode::One
            && self
                .next
                .as_ref()
                .is_some_and(|n| n.attached && n.failed.is_none());

        let cur = self.current.as_mut()?;
        if !Self::ensure_carry(cur) {
            // Pull fresh blocks from the worker before giving up. Only
            // blocks can arrive here: notices were handled this turn.
            let _ = cur.poll(max);
            if !Self::ensure_carry(cur) {
                return None;
            }
        }
        let remaining = cur.duration_secs().map(|d| d - cur.carry_secs);
        // Cut the chunk where the fade starts, so the overlap is exactly
        // the fade length rather than rounded to the decoder's blocks.
        let half_frame = 0.5 / f64::from(rate);
        let mut limit = None;
        if xf_on
            && let Some(r) = remaining
            && r > xf_secs + half_frame
        {
            let until = ((r - xf_secs) * f64::from(rate)).round() as usize;
            if until < cur.carry.len() / ch {
                limit = Some(until);
            }
        }
        let (mut chunk, media_secs) = cur.take_carry(ch, rate, limit);
        cur.gain.process(&mut chunk, ch);
        let own = cur.gain.is_identity() && cur.conv.as_ref().is_some_and(Converter::is_exact);
        let bits = cur.info.as_ref().and_then(|i| i.source_bits);
        let whole = bits.is_some_and(|b| device_bits.is_none_or(|d| b <= d));
        let mut segment = Segment {
            out_start,
            instance: cur.instance,
            media_secs,
            eq_of: cur.instance,
            exact: own && whole,
        };

        let fade = match remaining {
            Some(r) if xf_on && limit.is_none() && r > 0.0 && r < xf_secs + half_frame => Some((
                ((xf_secs - r) / xf_secs).max(0.0),
                1.0 / (xf_secs * f64::from(rate)),
            )),
            _ => None,
        };
        if let Some((pos0, step)) = fade {
            self.crossfading = true;
            segment.exact = false;
            let next = self.next.as_mut().expect("checked");
            if pos0 >= 0.5 {
                segment.eq_of = next.instance;
            }
            while next.carry.len() < chunk.len() {
                if !next.refill() {
                    let _ = next.poll(max);
                    if !next.refill() {
                        break;
                    }
                }
            }
            let take = chunk.len().min(next.carry.len());
            let mut incoming: Vec<f32> = next.carry.drain(..take).collect();
            next.carry_secs += (take / ch) as f64 / f64::from(rate);
            next.gain.process(&mut incoming, ch);
            for (i, frame) in chunk.chunks_mut(ch).enumerate() {
                let pos = (pos0 + i as f64 * step).clamp(0.0, 1.0) as f32;
                let fade_in = (pos * std::f32::consts::FRAC_PI_2).sin();
                let fade_out = ((1.0 - pos) * std::f32::consts::FRAC_PI_2).sin();
                for (j, s) in frame.iter_mut().enumerate() {
                    let inc = incoming.get(i * ch + j).copied().unwrap_or(0.0);
                    *s = *s * fade_out + inc * fade_in;
                }
            }
        }
        Some((chunk, segment))
    }

    fn write_chunk(&mut self, chunk: &[f32], segment: Segment) {
        let Some(p) = self.pipeline.as_mut() else {
            return;
        };
        let last = p.segments.back().map(|s| (s.eq_of, s.exact));
        let differs = last != Some((segment.eq_of, segment.exact));
        p.segments.push_back(segment);
        // Before the samples it is about.
        if differs {
            self.send_plan();
        }
        if let Some(p) = self.pipeline.as_mut() {
            p.write(chunk);
        }
    }

    /// Nothing more comes: have the output play what it has.
    fn request_finish(&mut self, action: EndAction) {
        if let Some(p) = self.pipeline.as_mut() {
            p.output.ring.finish();
            p.finished = true;
        }
        self.end_action = Some(action);
    }

    fn handle_end(&mut self) {
        // Finishing: wait for the output to play everything out.
        if let Some(action) = self.end_action {
            let drained = match self.pipeline.as_mut() {
                Some(p) => p.output.ring.is_drained(),
                None => true,
            };
            if !drained {
                return;
            }
            self.end_action = None;
            match action {
                EndAction::StartNext => {
                    let next = self.next.take().expect("prepared next");
                    self.next_desc = None;
                    self.next_failed = false;
                    self.pipeline = None;
                    self.current = Some(next);
                    match self.start_current() {
                        Ok(()) => {
                            self.set_state(PlayerState::Playing);
                            self.emit(AudioEvent::Playing);
                        }
                        Err(e) => self.fail_current(e, None),
                    }
                }
                EndAction::Finished => {
                    self.announce(u64::MAX);
                    self.current = None;
                    self.next = None;
                    self.pipeline = None;
                    self.shown = None;
                    self.crossfading = false;
                    self.set_state(PlayerState::Ended);
                    self.emit(AudioEvent::Finished);
                }
                EndAction::Fail => {
                    let failure = self.current.as_mut().and_then(|c| c.fails_with.take());
                    if let Some(e) = failure {
                        self.fail_current(e, None);
                    }
                }
            }
            return;
        }

        let Some(cur) = self.current.as_ref() else {
            return;
        };
        if !cur.attached || !cur.exhausted() || cur.failed.is_some() {
            return;
        }
        if cur.fails_with.is_some() {
            self.request_finish(EndAction::Fail);
            return;
        }
        if self.stop_after_current {
            self.stop_after_current = false;
            self.next = None;
            self.request_finish(EndAction::Finished);
            return;
        }
        let next_state = self
            .next
            .as_ref()
            .map(|n| (n.info.is_some(), n.attached, n.failed.is_some()));
        match next_state {
            // Same pipeline format: switch without touching the output.
            Some((true, true, false)) => self.switch_to_next(),
            // Prepared but needs another output format.
            Some((true, false, false)) => self.request_finish(EndAction::StartNext),
            // Still preparing (network): wait. The join stays gapless if it
            // arrives in time.
            Some((false, _, false)) => {
                if self.state == PlayerState::Playing && self.is_running_dry() {
                    self.set_state(PlayerState::Buffering);
                    self.emit(AudioEvent::Buffering);
                }
            }
            _ => {
                let pending_next =
                    self.effective_next().is_some() && !self.next_failed && self.next.is_none();
                if pending_next {
                    // Successor known but not started yet (short media):
                    // start it now and wait.
                    self.spawn_next();
                    return;
                }
                self.request_finish(EndAction::Finished);
            }
        }
    }

    fn switch_to_next(&mut self) {
        let next = self.next.take().expect("next");
        let instance = next.instance;
        let track = next.info.as_ref().map(|i| i.track.clone()).expect("ready");
        let at = self
            .pipeline
            .as_ref()
            .map_or(0, |p| p.output.ring.written());
        self.leaving.extend(self.current.replace(next));
        self.next_desc = None;
        self.next_failed = false;
        self.crossfading = false;
        self.pending_loaded.push_back((at, instance, track));
        self.dirty = true;
    }

    fn spawn_next(&mut self) {
        let Some(desc) = self.effective_next() else {
            return;
        };
        let instance = self.new_instance();
        self.next = Some(Media::spawn(instance, desc, &self.cfg, &self.src));
        self.dirty = true;
    }

    fn maybe_prepare_next(&mut self) {
        if self.next.is_some() || self.next_failed || self.end_action.is_some() {
            return;
        }
        let Some(cur) = self.current.as_ref() else {
            return;
        };
        if !cur.attached || cur.failed.is_some() || self.effective_next().is_none() {
            return;
        }
        let lead = self
            .cfg
            .preload_lead
            .as_secs_f64()
            .max(f64::from(self.settings.crossfade.seconds) + 1.0);
        let due = match cur.duration_secs() {
            Some(d) => d - cur.carry_secs <= lead,
            // Unknown length: only once the source has ended.
            None => cur.worker_ended,
        };
        if due {
            self.spawn_next();
        }
    }

    fn track_audible(&mut self) {
        let Some(p) = self.pipeline.as_mut() else {
            return;
        };
        let out = p.audible_out();
        let _ = p.audible();
        p.scope.trim(out);
        self.announce(out);
        if self.eq_heard().is_some() {
            self.show_eq();
        }
    }

    /// Announce the media whose first frame is among the `out` first ones
    /// of the output.
    fn announce(&mut self, out: u64) {
        while self
            .pending_loaded
            .front()
            .is_some_and(|(at, _, _)| *at <= out)
        {
            let (_, instance, track) = self.pending_loaded.pop_front().expect("front");
            self.leaving.pop_front();
            self.shown = Some((instance, track.clone()));
            self.emit(AudioEvent::TrackLoaded { instance, track });
            self.dirty = true;
        }
    }

    // ---------------------------------------------------------------
    // Publication

    fn publish(&mut self) {
        let now = Instant::now();
        let playing = matches!(self.state, PlayerState::Playing | PlayerState::Buffering);
        if self.position_due
            || (playing && now.duration_since(self.last_position) >= POSITION_EVERY)
        {
            self.position_due = false;
            self.last_position = now;
            let position = Duration::from_secs_f64(self.position_secs());
            let duration = self.shown.as_ref().and_then(|s| s.1.duration);
            self.emit(AudioEvent::Position { position, duration });
            self.poll_stream_status();
        }
        self.publish_visuals(now);
        let periodic = self.active() && now.duration_since(self.last_snapshot) >= SNAPSHOT_EVERY;
        let has_events = !self.outbox.borrow().is_empty();
        if self.dirty || periodic || has_events {
            self.last_snapshot = now;
            self.dirty = false;
            let snap = self.build_snapshot();
            self.sh.snapshot.store(Arc::new(snap));
        }
        for e in self.outbox.borrow_mut().drain(..) {
            self.sh.events.push(e);
        }
    }

    /// What is being heard, while somebody looks at it. It stays on the
    /// display during a pause.
    fn publish_visuals(&mut self, now: Instant) {
        if self.sh.watched.swap(false, Ordering::Relaxed) {
            self.watched_until = Some(now + WATCHED_FOR);
        }
        // The sound as the settings make it, at full volume.
        let params = DspParams {
            volume: 1.0,
            ..self.params(&self.eq_active)
        };
        let heard = match (self.state, self.pipeline.as_mut()) {
            (PlayerState::Paused, _) => return,
            (PlayerState::Playing, Some(p)) => Some(p),
            (PlayerState::Buffering, Some(p)) if p.output.ring.buffered_frames() > 0 => Some(p),
            _ => None,
        };
        match heard {
            Some(p) => {
                let watched = self.watched_until.is_some_and(|t| now < t);
                if watched && now.duration_since(self.last_visuals) >= VISUALS_EVERY {
                    self.last_visuals = now;
                    let out = p.audible_out();
                    self.sh.visuals.store(Arc::new(p.scope.look(out, &params)));
                    self.visuals_shown = true;
                }
            }
            None if self.visuals_shown => {
                self.sh.visuals.store(Arc::new(Visuals::silence()));
                self.visuals_shown = false;
            }
            None => {}
        }
    }

    #[cfg(feature = "http")]
    fn poll_stream_status(&mut self) {
        use crate::http_stream::ReconnectState;
        let Some(cur) = self.current.as_mut() else {
            return;
        };
        let Some(info) = cur.info.as_ref() else {
            return;
        };
        let mut events = Vec::new();
        if let Some(h) = info.icy.as_ref() {
            let title = h.load_full();
            if title.as_str() != cur.last_icy {
                cur.last_icy = title.as_str().to_string();
                events.push(AudioEvent::IcyMetadata(cur.last_icy.clone()));
            }
        }
        if let Some(h) = info.reconnect.as_ref() {
            let s = **h.load();
            if s != cur.last_reconnect {
                cur.last_reconnect = s;
                events.push(match s {
                    ReconnectState::Reconnecting { attempt } => {
                        AudioEvent::StreamReconnecting { attempt }
                    }
                    ReconnectState::Connected => AudioEvent::StreamReconnected,
                    ReconnectState::Failed => AudioEvent::StreamReconnectFailed,
                });
            }
        }
        for e in events {
            self.emit(e);
        }
    }

    #[cfg(not(feature = "http"))]
    fn poll_stream_status(&mut self) {}

    fn build_snapshot(&mut self) -> PlaybackSnapshot {
        self.seq += 1;
        let position = self.position_secs();
        let shown = self.shown.clone();
        // The one being heard.
        let cur = self.leaving.front().or(self.current.as_ref());
        let info = cur.and_then(|c| c.info.as_ref());
        let decoded = cur.map_or(0.0, |c| match c.seeking {
            Some(_) => c.carry_secs,
            None => c.decoded_secs,
        });
        let p = self.pipeline.as_ref();
        let conv = cur.and_then(|c| c.conv.as_ref());
        let done = p.map(|p| p.output.ring.treatment()).unwrap_or_default();
        let chain = p.map(|p| ActiveProcessing {
            replaygain_db: cur.map_or(0.0, |c| c.gain.applied_db()),
            limiter_engaged: done.limited,
            fold_down_from: conv.and_then(|c| Some(c.folded()?.label())),
            bypassed: done.bypassed,
            ..ActiveProcessing::of(&self.params(&self.eq_active), p.layout.channels())
        });
        let processing = PipelineStatus {
            chain: chain.unwrap_or_default(),
            crossfading: self.crossfading,
            resampling: conv.is_some_and(Converter::resampling),
            untouched_to_output: done.exact,
        };
        let next = if let Some(n) = self.next.as_ref() {
            Some(NextStatus {
                media_id: n.id().clone(),
                state: match (&n.failed, n.info.is_some()) {
                    (Some(_), _) => NextState::Failed,
                    (None, true) => NextState::Ready,
                    (None, false) => NextState::Preparing,
                },
            })
        } else {
            self.effective_next().map(|d| NextStatus {
                media_id: d.id,
                state: if self.next_failed {
                    NextState::Failed
                } else {
                    NextState::Pending
                },
            })
        };
        let seekable = info.is_some_and(|i| i.seekable);
        let live = info.is_some_and(|i| i.live);
        PlaybackSnapshot {
            sequence: self.seq,
            instance: shown.as_ref().map(|s| s.0).or(cur.map(|c| c.instance)),
            media_id: shown
                .as_ref()
                .map(|s| s.1.id.clone())
                .or(cur.map(|c| c.id().clone())),
            state: self.state,
            position: Duration::from_secs_f64(position.max(0.0)),
            decoded_position: Duration::from_secs_f64(decoded.max(0.0)),
            duration: shown.as_ref().and_then(|s| s.1.duration),
            available: if cur.is_some() {
                vec![(
                    Duration::from_secs_f64(position.max(0.0)),
                    Duration::from_secs_f64(decoded.max(position).max(0.0)),
                )]
            } else {
                Vec::new()
            },
            capabilities: Capabilities {
                seek: seekable,
                pause: cur.is_some(),
                resume_after_error: seekable || live,
                live,
            },
            source: info.map(|i| SourceFormat {
                sample_rate: i.rate,
                channels: i.layout.channels(),
                layout: i.layout.label(),
                codec: i.track.codec.clone(),
                bits: i.source_bits,
            }),
            output: p.map(|p| p.output.info.clone()),
            processing,
            eq: EqStatus {
                enabled: self.settings.eq_enabled,
                global: self.settings.eq,
                active: self.eq_active,
                auto_for: self.eq_auto_for.clone(),
            },
            volume: self.settings.volume,
            muted: self.settings.muted,
            next,
            last_error: self.last_error.clone(),
            diagnostics: Diagnostics {
                output: p.map(|p| p.output.diagnostics()).unwrap_or_default(),
                events_dropped: self.sh.events.total_dropped(),
                decode_errors: cur
                    .map_or(0, |c| c.worker.stats.decode_errors.load(Ordering::Relaxed)),
                reconnects: cur.map_or(0, |c| c.worker.stats.reconnects.load(Ordering::Relaxed)),
                output_reopens: self.output_reopens,
            },
        }
    }
}
