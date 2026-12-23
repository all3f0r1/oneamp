//! What the visualisations show: the sound leaving the output at this
//! moment, which was decoded up to a second earlier. Worked out on the
//! engine thread and published wait-free.

use crate::dsp::channels::{ChannelLayout, StereoDownmix};
use crate::dsp::{Chain, DspError, DspParams, MultichannelMode};
use rustfft::num_complex::Complex32;
use rustfft::{Fft, FftPlanner};
use std::collections::VecDeque;
use std::sync::Arc;

/// Bars of the spectrum.
pub const SPECTRUM_BANDS: usize = 19;
/// Columns of the waveform.
pub const WAVEFORM_COLUMNS: usize = 152;
/// Level of a band in which there is nothing.
pub const SILENCE_DB: f32 = -120.0;

/// What the spectrum covers, whatever the sample rate.
const LOWEST_HZ: f32 = 30.0;
const HIGHEST_HZ: f32 = 18_000.0;
/// Sound the spectrum is taken from: enough to tell the lowest two bands
/// apart, and centred on what is being heard.
const SPECTRUM_SECS: f32 = 0.085;
/// Sound the waveform shows.
const WAVEFORM_SECS: f32 = 0.013;
/// How far back the waveform looks for a place to start: a whole period
/// down to 50 Hz.
const TRIGGER_SECS: f32 = 0.020;
/// Longer than the time between two frames of a display: no peak falls
/// between them.
const PEAK_SECS: f32 = 0.050;
const RMS_SECS: f32 = 0.300;
/// Sound the chain is run through before its result is worth showing.
const SETTLE_SECS: f32 = 0.050;

/// The sound being heard, measured for display.
#[derive(Debug, Clone, PartialEq)]
pub struct Visuals {
    /// Level of each band, in decibels: 0 for a full-scale sine, and never
    /// below [`SILENCE_DB`]. The bands share the octaves from 30 Hz to
    /// 18 kHz evenly, see [`spectrum_hz`].
    pub spectrum: [f32; SPECTRUM_BANDS],
    /// Lowest and highest value of each column, from left to right. It
    /// starts where the wave rises through zero, so that a steady tone
    /// stands still.
    pub waveform: Vec<(f32, f32)>,
    /// Loudest recent sample of the left and right channels, 1.0 at full
    /// scale.
    pub peak: [f32; 2],
    /// Recent level (root mean square) of the left and right channels.
    pub rms: [f32; 2],
}

impl Visuals {
    pub fn silence() -> Self {
        Self {
            spectrum: [SILENCE_DB; SPECTRUM_BANDS],
            waveform: vec![(0.0, 0.0); WAVEFORM_COLUMNS],
            peak: [0.0; 2],
            rms: [0.0; 2],
        }
    }
}

impl Default for Visuals {
    fn default() -> Self {
        Self::silence()
    }
}

/// The frequency at `x` of the width of the spectrum, from 0 to 1.
pub fn spectrum_hz(x: f32) -> f32 {
    LOWEST_HZ * (HIGHEST_HZ / LOWEST_HZ).powf(x)
}

/// The sound given to an output, from a little before what is being heard.
/// Frames are counted as the output counts them.
struct Heard {
    frames: VecDeque<[f32; 2]>,
    /// The one `frames` begins with.
    first: u64,
}

impl Heard {
    fn end(&self) -> u64 {
        self.first + self.frames.len() as u64
    }

    /// `len` frames from `from` on. What isn't there is silence.
    fn span(&self, from: i64, len: usize) -> impl Iterator<Item = [f32; 2]> + '_ {
        let from = from - self.first as i64;
        (from..from + len as i64).map(|i| {
            usize::try_from(i)
                .ok()
                .and_then(|i| self.frames.get(i))
                .copied()
                .unwrap_or_default()
        })
    }
}

/// Follows what one output plays: is given what the output is, and does to it
/// what the output will.
pub(crate) struct Scope {
    rate: f32,
    layout: ChannelLayout,
    /// What the output was given, all channels interleaved, from this frame
    /// on.
    given: VecDeque<f32>,
    given_first: u64,
    chain: Chain,
    /// The look-ahead of the chain still to come out of it.
    preroll: usize,
    /// For an output of more than two channels.
    fold: Option<StereoDownmix>,
    heard: Heard,
    analyzer: Analyzer,
}

impl Scope {
    /// `layout`: of the output.
    pub(crate) fn new(rate: u32, layout: &ChannelLayout) -> Result<Self, DspError> {
        let params = DspParams {
            multichannel: MultichannelMode::Passthrough,
            ..DspParams::default()
        };
        let chain = Chain::new(rate, *layout, &params)?;
        Ok(Self {
            rate: rate as f32,
            layout: *layout,
            given: VecDeque::new(),
            given_first: 0,
            preroll: chain.latency_frames(),
            chain,
            fold: (layout.channels() > 2).then(|| StereoDownmix::new(layout)),
            heard: Heard {
                frames: VecDeque::new(),
                first: 0,
            },
            analyzer: Analyzer::new(rate as f32),
        })
    }

    fn frames(&self, secs: f32) -> usize {
        (self.rate * secs) as usize
    }

    fn channels(&self) -> usize {
        usize::from(self.layout.channels())
    }

    /// The output is given `samples`, all channels interleaved.
    pub(crate) fn push(&mut self, samples: &[f32]) {
        self.given.extend(samples);
    }

    /// The output dropped what it had: it is given `frame` next.
    pub(crate) fn restart(&mut self, frame: u64) {
        self.given.clear();
        self.given_first = frame;
        self.begin_at(frame);
    }

    /// Run the chain from `frame` on.
    fn begin_at(&mut self, frame: u64) {
        self.chain.reset();
        self.preroll = self.chain.latency_frames();
        self.heard.frames.clear();
        self.heard.first = frame;
    }

    /// Forget what is over when `now` is being heard.
    pub(crate) fn trim(&mut self, now: u64) {
        let from = now.saturating_sub(self.frames(RMS_SECS + SETTLE_SECS) as u64);
        let ch = self.channels();
        let over = from.saturating_sub(self.given_first);
        let over = over.min((self.given.len() / ch) as u64);
        self.given.drain(..over as usize * ch);
        self.given_first += over;
        let Heard { frames, first } = &mut self.heard;
        let over = from.saturating_sub(*first).min(frames.len() as u64);
        frames.drain(..over as usize);
        *first += over;
    }

    /// Bring what was given up to the frame `to` through the chain, as far as
    /// it is there.
    fn follow(&mut self, now: u64, to: u64, params: &DspParams) {
        // Nobody looked for a while.
        let needed = now.saturating_sub(self.frames(RMS_SECS) as u64);
        if self.heard.end() < needed {
            let settled = needed.saturating_sub(self.frames(SETTLE_SECS) as u64);
            self.begin_at(settled.max(self.given_first));
        }
        self.chain.set_params(params);

        let ch = self.channels();
        // What went in and hasn't come out is the look-ahead.
        let inside = self.chain.latency_frames() - self.preroll;
        let from = self.heard.end() + inside as u64;
        let from = from.saturating_sub(self.given_first) as usize * ch;
        let to = to + self.chain.latency_frames() as u64;
        let to = to.saturating_sub(self.given_first) as usize * ch;
        let to = to.min(self.given.len());
        if from >= to {
            return;
        }
        let mut sound: Vec<f32> = self.given.range(from..to).copied().collect();
        self.chain.process(&mut sound);
        let silence = self.preroll.min(sound.len() / ch);
        self.preroll -= silence;
        sound.drain(..silence * ch);
        if let Some(fold) = &self.fold {
            let n = fold.apply_in_place(&mut sound);
            sound.truncate(n);
        }
        let frames = &mut self.heard.frames;
        if ch == 1 {
            frames.extend(sound.iter().map(|&s| [s, s]));
        } else {
            frames.extend(sound.as_chunks::<2>().0);
        }
    }

    /// Measure the sound at `now`, to which `params` are applied.
    pub(crate) fn look(&mut self, now: u64, params: &DspParams) -> Visuals {
        let ahead = (self.analyzer.window.len() / 2) as u64;
        self.follow(now, now + ahead, params);
        let now = now as i64;
        let mut peak = [0.0_f32; 2];
        let recent = self.frames(PEAK_SECS);
        for frame in self.heard.span(now - recent as i64, recent) {
            for (peak, s) in peak.iter_mut().zip(frame) {
                *peak = peak.max(s.abs());
            }
        }
        let mut power = [0.0_f32; 2];
        let recent = self.frames(RMS_SECS);
        for frame in self.heard.span(now - recent as i64, recent) {
            for (power, s) in power.iter_mut().zip(frame) {
                *power += s * s;
            }
        }
        let around = now - (self.analyzer.window.len() / 2) as i64;
        let around = self.heard.span(around, self.analyzer.window.len());
        Visuals {
            spectrum: self.analyzer.spectrum(around),
            waveform: self.waveform(now),
            peak,
            rms: power.map(|p| (p / recent as f32).sqrt()),
        }
    }

    fn waveform(&self, now: i64) -> Vec<(f32, f32)> {
        let width = self.frames(WAVEFORM_SECS);
        let search = self.frames(TRIGGER_SECS);
        let from = now - (width / 2 + search) as i64;
        let mono: Vec<f32> = self
            .heard
            .span(from, search + width)
            .map(|[l, r]| 0.5 * (l + r))
            .collect();
        let start = (1..=search)
            .rev()
            .find(|&i| mono[i - 1] <= 0.0 && mono[i] > 0.0)
            .unwrap_or(search);
        let shown = &mono[start..start + width];
        (0..WAVEFORM_COLUMNS)
            .map(|i| {
                let from = i * width / WAVEFORM_COLUMNS;
                let to = ((i + 1) * width / WAVEFORM_COLUMNS).max(from + 1);
                shown[from..to]
                    .iter()
                    .fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), &s| {
                        (lo.min(s), hi.max(s))
                    })
            })
            .collect()
    }
}

struct Analyzer {
    fft: Arc<dyn Fft<f32>>,
    /// Hann.
    window: Vec<f32>,
    /// Lines of the transform each band is made of: from, and to before.
    bands: [(usize, usize); SPECTRUM_BANDS],
    lines: Vec<Complex32>,
    scratch: Vec<Complex32>,
}

impl Analyzer {
    fn new(rate: f32) -> Self {
        let size = ((rate * SPECTRUM_SECS) as usize).next_power_of_two();
        let fft = FftPlanner::new().plan_fft_forward(size);
        // The first line of a band. A line is in the band its frequency is
        // in, and every band has one.
        let line = |band: usize| {
            let hz = spectrum_hz(band as f32 / SPECTRUM_BANDS as f32);
            (hz * size as f32 / rate).ceil() as usize
        };
        Self {
            window: (0..size)
                .map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / size as f32).cos())
                .collect(),
            bands: std::array::from_fn(|band| {
                let from = line(band);
                (from, line(band + 1).max(from + 1))
            }),
            lines: vec![Complex32::default(); size],
            scratch: vec![Complex32::default(); fft.get_inplace_scratch_len()],
            fft,
        }
    }

    /// The level of each band in `sound`, as long as the window.
    ///
    /// It is the power of everything in the band, so that pink noise, which
    /// music is close to, gives level bars; but a tone between two bands,
    /// which has a part of its power in each, gives its own level.
    fn spectrum(&mut self, sound: impl Iterator<Item = [f32; 2]>) -> [f32; SPECTRUM_BANDS] {
        // Left and right in one transform, as the real and the imaginary
        // part. Their powers add up: adding the channels themselves would
        // lose what is opposite in them.
        for ((line, w), [l, r]) in self.lines.iter_mut().zip(&self.window).zip(sound) {
            *line = Complex32::new(l * w, r * w);
        }
        self.fft
            .process_with_scratch(&mut self.lines, &mut self.scratch);
        let size = self.lines.len();
        let full_scale = (size as f32 / 2.0).powi(2);
        let power =
            |k: usize| (self.lines[k].norm_sqr() + self.lines[size - k].norm_sqr()) / full_scale;
        self.bands.map(|(from, to)| {
            let (mut sum, mut highest) = (0.0_f32, 0.0_f32);
            for k in from..to.min(size / 2) {
                sum += power(k);
                highest = highest.max(power(k));
            }
            // The window spreads a tone over lines worth 1.5 times its power.
            let level = highest.max(sum / 1.5);
            (10.0 * level.log10()).max(SILENCE_DB)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stereo(rate: u32) -> Scope {
        Scope::new(rate, &ChannelLayout::STEREO).unwrap()
    }

    /// With nothing done to the sound.
    fn look(scope: &mut Scope, now: u64) -> Visuals {
        scope.look(now, &DspParams::default())
    }

    /// One second of `sound`, looked at in its middle.
    fn seen(rate: u32, sound: impl Fn(f32) -> [f32; 2]) -> Visuals {
        let mut scope = stereo(rate);
        let samples: Vec<f32> = (0..rate)
            .flat_map(|n| sound(n as f32 / rate as f32))
            .collect();
        scope.push(&samples);
        look(&mut scope, u64::from(rate / 2))
    }

    fn sine(hz: f32, t: f32) -> f32 {
        (std::f32::consts::TAU * hz * t).sin()
    }

    /// The band `hz` is in.
    fn band(hz: f32) -> usize {
        (0..SPECTRUM_BANDS)
            .rfind(|&b| spectrum_hz(b as f32 / SPECTRUM_BANDS as f32) <= hz)
            .unwrap()
    }

    #[test]
    fn a_tone_shows_its_level_in_its_band_at_any_rate() {
        for rate in [22_050, 44_100, 48_000, 96_000, 192_000] {
            for hz in [35.0, 50.0, 100.0, 440.0, 1000.0, 5000.0] {
                let got = seen(rate, |t| [0.5 * sine(hz, t); 2]).spectrum;
                // Between two lines and two bands, 1.7 dB less at worst.
                let level = got[band(hz)];
                assert!((-7.8..-5.9).contains(&level), "{hz} at {rate}: {got:?}");
                for (b, level) in got.iter().enumerate() {
                    if b.abs_diff(band(hz)) > 2 {
                        assert!(*level < -40.0, "{hz} at {rate}: {got:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn opposite_channels_do_not_cancel_out() {
        let got = seen(48_000, |t| [sine(1000.0, t), -sine(1000.0, t)]);
        assert!(got.spectrum[band(1000.0)] > -1.6, "{:?}", got.spectrum);
        let one_side = seen(48_000, |t| [sine(1000.0, t), 0.0]);
        let level = one_side.spectrum[band(1000.0)];
        assert!((-4.6..-2.9).contains(&level), "{level}");
    }

    #[test]
    fn pink_noise_gives_level_bars() {
        // Kellet's filter on a reproducible white noise.
        let mut state = 1_u32;
        let mut b = [0.0_f32; 3];
        let samples: Vec<f32> = (0..48_000 * 4)
            .flat_map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let white = state as f32 / u32::MAX as f32 - 0.5;
                b[0] = 0.99765 * b[0] + white * 0.099_046;
                b[1] = 0.963 * b[1] + white * 0.296_516_4;
                b[2] = 0.57 * b[2] + white * 1.052_691_3;
                [0.1 * (b[0] + b[1] + b[2] + white * 0.1848); 2]
            })
            .collect();
        let mut scope = stereo(48_000);
        scope.push(&samples);
        let mut mean = [0.0_f32; SPECTRUM_BANDS];
        for i in 0..60 {
            let seen = look(&mut scope, 20_000 + i * 2_500).spectrum;
            for (mean, level) in mean.iter_mut().zip(seen) {
                *mean += level / 60.0;
            }
        }
        let low = mean.iter().copied().fold(f32::INFINITY, f32::min);
        let high = mean.iter().copied().fold(f32::NEG_INFINITY, f32::max);
        assert!(high - low < 6.0, "{mean:?}");
    }

    #[test]
    fn silence_and_a_constant_show_nothing() {
        assert_eq!(seen(48_000, |_| [0.0; 2]), Visuals::silence());
        let constant = seen(48_000, |_| [0.8; 2]).spectrum;
        assert!(constant.iter().all(|&l| l < -90.0), "{constant:?}");
    }

    #[test]
    fn a_steady_tone_stands_still() {
        let mut scope = stereo(48_000);
        let samples: Vec<f32> = (0..48_000)
            .flat_map(|n| [0.7 * sine(200.0, n as f32 / 48_000.0); 2])
            .collect();
        scope.push(&samples);
        let first = look(&mut scope, 24_000).waveform;
        assert_eq!(first.len(), WAVEFORM_COLUMNS);
        assert!(first[0].0.abs() < 0.05, "{:?}", first[0]);
        for now in [24_111, 24_777, 25_013] {
            for (a, b) in look(&mut scope, now).waveform.iter().zip(&first) {
                assert!((a.0 - b.0).abs() < 0.03 && (a.1 - b.1).abs() < 0.03);
            }
        }
    }

    #[test]
    fn fast_waves_keep_their_height() {
        let got = seen(44_100, |t| [sine(8000.0, t); 2]).waveform;
        assert!(got.iter().all(|(lo, hi)| lo <= hi));
        assert!(got.iter().map(|c| c.1).fold(0.0, f32::max) > 0.95);
        assert!(got.iter().map(|c| c.0).fold(0.0, f32::min) < -0.95);
    }

    #[test]
    fn the_meter_has_a_side_for_each_channel() {
        let got = seen(48_000, |t| [sine(1000.0, t), 0.25 * sine(1000.0, t)]);
        for (got, want) in [
            (got.peak[0], 1.0),
            (got.peak[1], 0.25),
            (got.rms[0], 0.5_f32.sqrt()),
            (got.rms[1], 0.25 * 0.5_f32.sqrt()),
        ] {
            assert!((got - want).abs() < 0.01, "{got} instead of {want}");
        }
    }

    #[test]
    fn what_is_shown_is_what_is_heard() {
        let mut scope = stereo(48_000);
        scope.push(&vec![0.0; 48_000 * 2]);
        scope.push(&vec![0.5; 48_000 * 2]);
        assert_eq!(look(&mut scope, 47_000).peak, [0.0; 2]);
        assert_eq!(look(&mut scope, 48_500).peak, [0.5; 2]);
        // Nothing needed goes, nor does the count.
        let before = look(&mut scope, 60_000);
        scope.trim(60_000);
        assert_eq!(look(&mut scope, 60_000), before);
        assert!(scope.given.len() < 2 * (96_000 - 42_000));
        assert!(scope.heard.frames.len() < 24_000);
        // Past the end, and past what was dropped: silence.
        assert_eq!(look(&mut scope, 200_000), Visuals::silence());
        scope.restart(70_000);
        scope.push(&vec![0.25; 48_000 * 2]);
        assert_eq!(look(&mut scope, 65_000), Visuals::silence());
        assert_eq!(look(&mut scope, 80_000).peak, [0.25; 2]);
    }

    #[test]
    fn what_is_done_to_the_sound_shows() {
        let mut scope = stereo(48_000);
        let samples: Vec<f32> = (0..96_000)
            .flat_map(|n| [0.5 * sine(1000.0, n as f32 / 48_000.0); 2])
            .collect();
        scope.push(&samples);
        let level = |seen: &Visuals| seen.spectrum[band(1000.0)];
        let plain = look(&mut scope, 24_000);
        let params = DspParams {
            preamp_db: -6.0,
            balance: 1.0,
            ..DspParams::default()
        };
        // The left goes silent.
        let after = scope.look(48_000, &params);
        assert!((level(&plain) - level(&after) - 9.0).abs() < 0.1);
        assert_eq!(after.peak[0], 0.0);
        assert!((after.peak[1] - 0.25).abs() < 0.01, "{:?}", after.peak);
        // Whether somebody looked all the time or not.
        let mut later = stereo(48_000);
        later.push(&samples);
        let late = later.look(72_000, &params);
        let steady = scope.look(72_000, &params);
        assert!((level(&late) - level(&steady)).abs() < 0.01);
        assert!((late.rms[1] - steady.rms[1]).abs() < 1e-3);
    }

    #[test]
    fn every_channel_of_a_wide_output_is_seen() {
        let layout = ChannelLayout::default_for(6).unwrap();
        let mut scope = Scope::new(48_000, &layout).unwrap();
        let samples: Vec<f32> = (0..48_000)
            .flat_map(|n| [0.0, 0.0, 0.0, 0.0, sine(1000.0, n as f32 / 48_000.0), 0.0])
            .collect();
        scope.push(&samples);
        let got = look(&mut scope, 24_000);
        assert!(got.peak[0] > 0.1 && got.peak[1] == 0.0, "{:?}", got.peak);
        let mut mono = Scope::new(48_000, &ChannelLayout::MONO).unwrap();
        mono.push(&vec![0.5; 48_000]);
        assert_eq!(look(&mut mono, 24_000).peak, [0.5; 2]);
    }
}
