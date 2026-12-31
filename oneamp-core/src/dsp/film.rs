//! The sound of a film, made easier to follow.
//!
//! A mix made for a cinema keeps the voices low, so that an explosion can be
//! loud. At home the voices get lost, or the neighbours wake up.
//! [`FilmSound::ClearVoices`] brings the voices forward,
//! [`FilmSound::Night`] brings quiet and loud closer together.
//!
//! The voices are in the centre channel. A mix without one has them in what
//! its two front channels share.
//!
//! It works on every channel of the source, before a fold-down, and gives
//! as many back.

use super::biquad::{self, Biquad, Coefs};
use super::channels::{ChannelLayout, MAX_CHANNELS, Speaker};

/// What to do with the sound of a film.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum FilmSound {
    /// As it was mixed.
    #[default]
    Original,
    /// The voices in front of the music and the effects.
    ClearVoices,
    /// Voices as loud as they were, whispers louder, explosions much
    /// quieter and with less bass.
    Night,
}

/// Points of a gain in dB (second) for a level in dB (first), straight in
/// between and level on the outside.
type Curve = [(f32, f32); 6];

const NO_CURVE: Curve = [(0.0, 0.0); 6];

fn along(curve: &Curve, level: f32) -> f32 {
    let mut before = curve[0];
    for &point in curve {
        if level < point.0 {
            if point.0 <= before.0 {
                return point.1;
            }
            let part = (level - before.0) / (point.0 - before.0);
            return before.1 + part.clamp(0.0, 1.0) * (point.1 - before.1);
        }
        before = point;
    }
    before.1
}

/// What a mode does. Gains in dB.
#[derive(Debug, Clone, Copy)]
struct Recipe {
    /// Height of a bell at [`PRESENCE_HZ`] on the voices, where consonants
    /// are told apart.
    presence: f32,
    /// Shelf under [`RUMBLE_HZ`] on the voices, which have nothing there.
    rumble: f32,
    /// Shelf under [`BASS_HZ`] on every channel, which goes through walls.
    bass: f32,
    lfe: f32,
    /// Gain of the voices for their level.
    voices: Curve,
    /// Gain of everything else for the level of the voices.
    rest: Curve,
    /// Gain of the whole for its level.
    whole: Curve,
}

const PRESENCE_HZ: f64 = 2_500.0;
const PRESENCE_OCTAVES: f64 = 1.5;
const RUMBLE_HZ: f64 = 130.0;
const BASS_HZ: f64 = 100.0;

/// Voices move half as far without a centre channel: what the front channels
/// share holds music too. What they don't share holds no voice, and moves as
/// far as the rest does in surround sound.
const WITHOUT_CENTER: f32 = 0.5;

impl Recipe {
    const ORIGINAL: Self = Self {
        presence: 0.0,
        rumble: 0.0,
        bass: 0.0,
        lfe: 0.0,
        voices: NO_CURVE,
        rest: NO_CURVE,
        whole: NO_CURVE,
    };

    const CLEAR_VOICES: Self = Self {
        presence: 4.0,
        rumble: -4.0,
        bass: 0.0,
        lfe: -4.0,
        voices: [
            (-65.0, 0.0),
            (-52.0, 7.0),
            (-44.0, 7.0),
            (-28.0, 3.0),
            (-20.0, 2.0),
            (-10.0, 0.0),
        ],
        rest: [
            (-60.0, 0.0),
            (-50.0, -4.0),
            (-40.0, -6.0),
            (-40.0, -6.0),
            (-40.0, -6.0),
            (-40.0, -6.0),
        ],
        whole: NO_CURVE,
    };

    /// Voices are mixed around -27 dB: the curve leaves that level alone.
    const NIGHT: Self = Self {
        presence: 2.0,
        rumble: 0.0,
        bass: -5.0,
        lfe: -8.0,
        voices: [
            (-65.0, 0.0),
            (-50.0, 3.0),
            (-50.0, 3.0),
            (-50.0, 3.0),
            (-50.0, 3.0),
            (-50.0, 3.0),
        ],
        rest: [
            (-60.0, 0.0),
            (-40.0, -3.0),
            (-40.0, -3.0),
            (-40.0, -3.0),
            (-40.0, -3.0),
            (-40.0, -3.0),
        ],
        whole: [
            (-70.0, 0.0),
            (-56.0, 8.0),
            (-50.0, 8.0),
            (-32.0, 0.0),
            (-25.0, 0.0),
            (5.0, -22.0),
        ],
    };

    fn of(mode: FilmSound) -> &'static Self {
        match mode {
            FilmSound::Original => &Self::ORIGINAL,
            FilmSound::ClearVoices => &Self::CLEAR_VOICES,
            FilmSound::Night => &Self::NIGHT,
        }
    }
}

/// Where the voices are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Voices {
    /// A channel of their own.
    Channel(usize),
    /// What these two share.
    Between(usize, usize),
}

/// The mean power of the last moments.
#[derive(Debug, Clone, Copy, Default)]
struct Meter {
    /// Share of a frame in the mean.
    share: f32,
    power: f32,
}

impl Meter {
    const SECS: f32 = 0.030;

    fn new(rate: f32) -> Self {
        Self {
            share: 1.0 - (-1.0 / (Self::SECS * rate)).exp(),
            power: 0.0,
        }
    }

    #[inline(always)]
    fn add(&mut self, power: f32) {
        self.power += self.share * (power - self.power);
    }

    /// In dB, 0 for a square wave at full scale.
    fn level(&self) -> f32 {
        10.0 * self.power.max(1e-12).log10()
    }
}

/// A gain which goes down at once and comes back up gently.
#[derive(Debug, Clone, Copy, Default)]
struct Glide {
    db: f32,
    gain: f32,
    /// Added to `gain` at every frame until the next look at the level.
    step: f32,
}

impl Glide {
    const DOWN_SECS: f32 = 0.012;
    /// Back to the level it was made at.
    const BACK_SECS: f32 = 0.500;
    /// Above the level it was made at: slower, so that the room between two
    /// sentences stays quiet.
    const UP_SECS: f32 = 2.0;
    /// To a mode that was just chosen.
    const CHANGE_SECS: f32 = 0.040;

    const UNITY: Self = Self {
        db: 0.0,
        gain: 1.0,
        step: 0.0,
    };

    /// Head for `db`, `secs` after the last time.
    fn head_for(&mut self, db: f32, secs: f32, changing: bool) {
        let time = if changing {
            Self::CHANGE_SECS
        } else if db < self.db {
            Self::DOWN_SECS
        } else if self.db < 0.0 {
            Self::BACK_SECS
        } else {
            Self::UP_SECS
        };
        self.db += (1.0 - (-secs / time).exp()) * (db - self.db);
        let gain = 10_f32.powf(self.db / 20.0);
        self.step = (gain - self.gain) / LOOK_FRAMES as f32;
    }

    #[inline(always)]
    fn tick(&mut self) -> f32 {
        self.gain += self.step;
        self.gain
    }
}

/// The levels are looked at once in so many frames.
const LOOK_FRAMES: u32 = 32;
/// Time a mode takes to be all there, or all gone.
const CHANGE_SECS: f32 = 0.400;

/// The stage. Allocation-free, and bit-exact with [`FilmSound::Original`].
#[derive(Debug, Clone)]
pub struct Film {
    rate: f32,
    channels: usize,
    voices: Voices,
    lfe: Option<usize>,
    mode: FilmSound,
    /// Frames until the last change is over.
    changing: u32,
    /// Frames until the next look at the levels.
    look: u32,
    voice_filters: [Biquad; 2],
    /// Each takes two channels.
    bass_filters: [Biquad; MAX_CHANNELS / 2],
    /// Hear the voices without what is under them.
    voice_ear: [Biquad; 1],
    /// Hear as people do: less of the bass, more of the highs.
    whole_ear: [[Biquad; 2]; MAX_CHANNELS / 2],
    voice_meter: Meter,
    whole_meter: Meter,
    voice_gain: Glide,
    rest_gain: Glide,
    lfe_gain: Glide,
    whole_gain: Glide,
}

impl Film {
    pub fn new(sample_rate: f32, layout: &ChannelLayout) -> Self {
        let rate = f64::from(sample_rate);
        let place = |speaker| layout.speakers().iter().position(|s| *s == speaker);
        let channels = usize::from(layout.channels());
        let voices = match (
            place(Speaker::FrontCenter),
            place(Speaker::FrontLeft),
            place(Speaker::FrontRight),
        ) {
            (Some(center), ..) => Voices::Channel(center),
            (None, Some(left), Some(right)) => Voices::Between(left, right),
            _ => Voices::Channel(0),
        };
        let ear = [
            biquad::low_shelf(rate, 60.0, -20.0),
            biquad::high_shelf(rate, 1_500.0, 4.0),
        ];
        let mut film = Self {
            rate: sample_rate,
            channels,
            voices,
            lfe: place(Speaker::Lfe),
            mode: FilmSound::Original,
            changing: 0,
            look: 0,
            voice_filters: Self::voice_coefs(rate, &Recipe::ORIGINAL).map(Biquad::new),
            bass_filters: std::array::from_fn(|_| Biquad::new(Self::bass_coefs(rate, 0.0))),
            voice_ear: [Biquad::new(biquad::low_shelf(rate, 200.0, -30.0))],
            whole_ear: std::array::from_fn(|_| ear.map(Biquad::new)),
            voice_meter: Meter::new(sample_rate),
            whole_meter: Meter::new(sample_rate),
            voice_gain: Glide::UNITY,
            rest_gain: Glide::UNITY,
            lfe_gain: Glide::UNITY,
            whole_gain: Glide::UNITY,
        };
        film.reset();
        film
    }

    fn voice_coefs(rate: f64, recipe: &Recipe) -> [Coefs; 2] {
        // A bell needs its top well under half the rate.
        let hz = PRESENCE_HZ.min(rate * 0.3);
        [
            biquad::bell(rate, hz, PRESENCE_OCTAVES, f64::from(recipe.presence)),
            biquad::low_shelf(rate, RUMBLE_HZ, f64::from(recipe.rumble)),
        ]
    }

    fn bass_coefs(rate: f64, db: f32) -> Coefs {
        biquad::low_shelf(rate, BASS_HZ, f64::from(db))
    }

    pub fn mode(&self) -> FilmSound {
        self.mode
    }

    /// Glide to another mode.
    pub fn set(&mut self, mode: FilmSound) {
        if mode == self.mode {
            return;
        }
        self.mode = mode;
        self.changing = (self.rate * CHANGE_SECS) as u32;
        let (rate, recipe) = (f64::from(self.rate), Recipe::of(mode));
        for (filter, coefs) in self
            .voice_filters
            .iter_mut()
            .zip(Self::voice_coefs(rate, recipe))
        {
            filter.set(coefs, rate);
        }
        for filter in &mut self.bass_filters {
            filter.set(Self::bass_coefs(rate, recipe.bass), rate);
        }
    }

    /// Forget what was played, and be in the mode that was set.
    pub fn reset(&mut self) {
        self.changing = 0;
        self.look = 0;
        for filter in self
            .voice_filters
            .iter_mut()
            .chain(&mut self.bass_filters)
            .chain(&mut self.voice_ear)
            .chain(self.whole_ear.iter_mut().flatten())
        {
            filter.reset();
        }
        self.voice_meter.power = 0.0;
        self.whole_meter.power = 0.0;
        self.voice_gain = Glide::UNITY;
        self.rest_gain = Glide::UNITY;
        self.lfe_gain = Glide::UNITY;
        self.whole_gain = Glide::UNITY;
    }

    /// It leaves every sample as it is.
    pub fn is_transparent(&self) -> bool {
        self.mode == FilmSound::Original && self.changing == 0
    }

    fn look(&mut self) {
        let recipe = Recipe::of(self.mode);
        let secs = LOOK_FRAMES as f32 / self.rate;
        let changing = self.changing > 0;
        let share = match self.voices {
            Voices::Channel(_) => 1.0,
            Voices::Between(..) => WITHOUT_CENTER,
        };
        let voices = self.voice_meter.level();
        let whole = self.whole_meter.level();
        self.voice_gain
            .head_for(share * along(&recipe.voices, voices), secs, changing);
        self.rest_gain
            .head_for(along(&recipe.rest, voices), secs, changing);
        self.lfe_gain.head_for(recipe.lfe, secs, changing);
        self.whole_gain
            .head_for(along(&recipe.whole, whole), secs, changing);
    }

    /// Process interleaved frames of the layout in place.
    pub fn process(&mut self, samples: &mut [f32]) {
        if self.is_transparent() {
            return;
        }
        let pairs = self.channels.div_ceil(2);
        for frame in samples.chunks_exact_mut(self.channels) {
            if self.look == 0 {
                self.look();
                self.look = LOOK_FRAMES;
            }
            self.look -= 1;

            let (voice, side) = match self.voices {
                Voices::Channel(i) => (frame[i], 0.0),
                Voices::Between(l, r) => (0.5 * (frame[l] + frame[r]), 0.5 * (frame[l] - frame[r])),
            };
            let heard = self.voice_ear[0].tick([f64::from(voice), 0.0])[0] as f32;
            self.voice_meter.add(heard * heard);
            let voice = self
                .voice_filters
                .iter_mut()
                .fold([f64::from(voice), 0.0], |x, f| f.tick(x))[0] as f32
                * self.voice_gain.tick();
            let rest = self.rest_gain.tick();
            let lfe = self.lfe_gain.tick();
            for (i, s) in frame.iter_mut().enumerate() {
                *s *= if Some(i) == self.lfe { lfe } else { rest };
            }
            match self.voices {
                Voices::Channel(i) => frame[i] = voice,
                Voices::Between(l, r) => {
                    frame[l] = voice + side * rest;
                    frame[r] = voice - side * rest;
                }
            }

            let whole = self.whole_gain.tick();
            let mut power = 0.0;
            for (p, pair) in frame.chunks_mut(2).enumerate().take(pairs) {
                let mut x = [0.0; 2];
                for (x, s) in x.iter_mut().zip(pair.iter()) {
                    *x = f64::from(*s);
                }
                let heard = self.whole_ear[p].iter_mut().fold(x, |x, f| f.tick(x));
                for (c, h) in heard.iter().enumerate() {
                    if Some(2 * p + c) != self.lfe {
                        power += (h * h) as f32;
                    }
                }
                let y = self.bass_filters[p].tick(x);
                for (s, y) in pair.iter_mut().zip(y) {
                    *s = y as f32 * whole;
                }
            }
            self.whole_meter.add(power);

            if self.changing > 0 {
                self.changing -= 1;
                if self.is_transparent() {
                    break;
                }
            }
        }
        for filter in self
            .voice_filters
            .iter_mut()
            .chain(&mut self.bass_filters)
            .chain(&mut self.voice_ear)
            .chain(self.whole_ear.iter_mut().flatten())
        {
            filter.settle();
        }
        if self.is_transparent() {
            self.reset();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;

    const RATE: f32 = 48_000.0;

    fn film(channels: u16, mode: FilmSound) -> Film {
        let mut film = Film::new(RATE, &ChannelLayout::default_for(channels).unwrap());
        film.set(mode);
        film.reset();
        film
    }

    /// Two seconds of a sine of `db` (a level, not a peak) on each channel.
    fn tones(channels: &[(f32, f32)]) -> Vec<f32> {
        (0..96_000)
            .flat_map(|n| {
                channels.iter().map(move |(hz, db)| {
                    let top = 2_f32.sqrt() * 10_f32.powf(db / 20.0);
                    top * (TAU * hz * n as f32 / RATE).sin()
                })
            })
            .collect()
    }

    /// The level of `hz` in the last half second of a channel.
    fn level(samples: &[f32], channels: usize, channel: usize, hz: f32) -> f32 {
        let last = &samples[samples.len() - 24_000 * channels..];
        let (mut re, mut im) = (0.0, 0.0);
        for (n, frame) in last.chunks_exact(channels).enumerate() {
            let turn = TAU * hz * n as f32 / RATE;
            re += frame[channel] * turn.cos();
            im += frame[channel] * turn.sin();
        }
        20.0 * (re.hypot(im) * 2_f32.sqrt() / 24_000.0).log10()
    }

    const NOTHING: (f32, f32) = (0.0, 0.0);

    #[test]
    fn the_original_is_left_alone_even_after_a_mode() {
        for channels in [1, 2, 6] {
            let mut film = film(channels, FilmSound::Original);
            let source = tones(&vec![(440.0, -20.0); usize::from(channels)]);
            let mut played = source.clone();
            film.process(&mut played);
            assert_eq!(played, source);

            film.set(FilmSound::Night);
            film.process(&mut played);
            assert_ne!(played, source);
            film.set(FilmSound::Original);
            film.process(&mut played);
            assert!(film.is_transparent());
            played.copy_from_slice(&source);
            film.process(&mut played);
            assert_eq!(played, source);
        }
    }

    #[test]
    fn voices_come_forward_in_surround_sound() {
        let source = [
            (300.0, -28.0),
            (300.0, -28.0),
            (1_000.0, -34.0),
            (50.0, -20.0),
            (500.0, -30.0),
            (500.0, -30.0),
        ];
        let mut played = tones(&source);
        film(6, FilmSound::ClearVoices).process(&mut played);
        let gain = |c: usize| level(&played, 6, c, source[c].0) - source[c].1;
        assert!((4.0..8.0).contains(&gain(2)), "{}", gain(2));
        for other in [0, 1, 4, 5] {
            assert!((-6.5..-5.5).contains(&gain(other)), "{}", gain(other));
        }
        assert!((-4.5..-3.5).contains(&gain(3)), "{}", gain(3));
    }

    #[test]
    fn the_rest_is_left_alone_while_nobody_speaks() {
        let source = [
            (300.0, -28.0),
            (300.0, -28.0),
            NOTHING,
            NOTHING,
            NOTHING,
            NOTHING,
        ];
        let mut played = tones(&source);
        film(6, FilmSound::ClearVoices).process(&mut played);
        assert!((level(&played, 6, 0, 300.0) + 28.0).abs() < 0.1);
    }

    #[test]
    fn voices_come_forward_in_stereo() {
        // The same 1 kHz in both, and 400 Hz one against the other.
        let voice = tones(&[(1_000.0, -34.0), (1_000.0, -34.0)]);
        let wide = tones(&[(400.0, -30.0), (400.0, -30.0)]);
        let mut played: Vec<f32> = voice
            .iter()
            .zip(&wide)
            .enumerate()
            .map(|(i, (v, w))| if i % 2 == 0 { v + w } else { v - w })
            .collect();
        film(2, FilmSound::ClearVoices).process(&mut played);
        for c in 0..2 {
            assert!(level(&played, 2, c, 1_000.0) > -31.5);
            assert!(level(&played, 2, c, 400.0) < -35.5);
        }
    }

    #[test]
    fn a_night_brings_quiet_and_loud_together() {
        let night = |db: f32| {
            let mut played = tones(&[(1_000.0, db), (1_000.0, db)]);
            film(2, FilmSound::Night).process(&mut played);
            level(&played, 2, 0, 1_000.0)
        };
        // Both channels add up: 3 dB more than each. A whisper is still
        // on its way up after two seconds.
        let (whisper, voice, blast) = (night(-52.0), night(-30.0), night(-9.0));
        assert!((-47.0..-44.0).contains(&whisper), "{whisper}");
        assert!((-30.0..-26.0).contains(&voice), "{voice}");
        assert!((-23.0..-18.0).contains(&blast), "{blast}");
    }

    #[test]
    fn a_night_has_less_bass() {
        let mut played = tones(&[NOTHING, NOTHING, NOTHING, (40.0, -24.0), NOTHING, NOTHING]);
        film(6, FilmSound::Night).process(&mut played);
        let boom = level(&played, 6, 3, 40.0);
        assert!((-38.0..-36.0).contains(&boom), "{boom}");
    }

    #[test]
    fn a_blast_is_quieter_within_a_few_hundredths() {
        let mut played = tones(&[(1_000.0, -9.0), (1_000.0, -9.0)]);
        film(2, FilmSound::Night).process(&mut played);
        let peak = |from: usize, to: usize| {
            played[2 * from..2 * to]
                .iter()
                .fold(0.0_f32, |m, s| m.max(s.abs()))
        };
        assert!(peak(4_800, 9_600) < 0.6 * peak(0, 480));
    }

    #[test]
    fn the_size_of_the_blocks_changes_nothing() {
        for mode in [FilmSound::ClearVoices, FilmSound::Night] {
            let source = tones(&[(300.0, -20.0), (700.0, -30.0), (1_000.0, -25.0)]);
            let mut whole = source.clone();
            film(3, mode).process(&mut whole);
            let mut parts = source;
            let mut film = film(3, mode);
            let (mut rest, mut size) = (&mut parts[..], 1);
            while !rest.is_empty() {
                let (part, after) = rest.split_at_mut((3 * size).min(rest.len()));
                film.process(part);
                rest = after;
                size = size % 500 + 7;
            }
            assert_eq!(parts, whole);
        }
    }

    #[test]
    fn a_change_of_mode_does_not_click() {
        let mut film = film(2, FilmSound::Original);
        let mut played = tones(&[(200.0, -12.0), (200.0, -12.0)]);
        let modes = [
            FilmSound::Night,
            FilmSound::ClearVoices,
            FilmSound::Original,
            FilmSound::ClearVoices,
        ];
        for (part, mode) in played.chunks_mut(2 * 6_001).zip(modes.iter().cycle()) {
            film.set(*mode);
            film.process(part);
        }
        // The steepest step of the loudest it gets, and a little.
        let top = played.iter().fold(0.0_f32, |m, s| m.max(s.abs()));
        let steepest = 1.1 * top * TAU * 200.0 / RATE;
        for (n, pair) in played.as_chunks::<2>().0.windows(2).enumerate() {
            let step = (pair[1][0] - pair[0][0]).abs();
            assert!(step < steepest, "{step} at {n}");
        }
    }

    #[test]
    fn every_layout_and_rate_works() {
        for rate in [8_000.0, 44_100.0, 384_000.0] {
            for channels in 1..=MAX_CHANNELS as u16 {
                let layout = ChannelLayout::default_for(channels).unwrap();
                for mode in [FilmSound::ClearVoices, FilmSound::Night] {
                    let mut film = Film::new(rate, &layout);
                    film.set(mode);
                    let mut played = tones(&vec![(900.0, -10.0); usize::from(channels)]);
                    played.truncate(20_000 * usize::from(channels));
                    film.process(&mut played);
                    assert!(played.iter().all(|s| s.abs() < 1.5));
                    assert!(played.iter().any(|s| s.abs() > 0.01));
                }
            }
        }
    }
}
