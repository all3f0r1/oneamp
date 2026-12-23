//! The ten bands of the equalizer.
//!
//! What the sliders show is what is heard: at the frequency of a band the
//! gain is that of its slider, and in between it runs from one to the next.
//! The bells of ten filters overlap, so gains taken straight from the sliders
//! don't do that: all of them at +6 dB would add up to +12, and a zigzag of
//! 6 dB would come out as one of 2. The gain of each filter is therefore
//! worked out from all the sliders together.

use crate::dsp::biquad::{self, Biquad, Coefs};

/// Band and preamp gain limit in dB: the range printed on Winamp's skins.
pub const EQ_MAX_DB: f32 = 12.0;

const BANDS: usize = 10;
/// Corrections of the filter gains. An ordinary curve needs two; five meet
/// neighbours 20 dB apart within 0.1 dB.
const ROUNDS: usize = 5;
/// No filter goes further than this to make up for its neighbours.
const FILTER_MAX_DB: f64 = 30.0;
/// The top band reaches at least this far, in octaves: up to the end of what
/// can be heard.
const TOP_WIDTH: f64 = 0.5;
/// Going flat, the filters ring out over this time before they are skipped.
const RING_SECS: f64 = 0.150;

/// Where the ten bands are.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Default, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum EqBands {
    /// Octaves, by ISO 266: 31.5 Hz to 16 kHz.
    #[default]
    Iso,
    /// Winamp's, as printed on its skins: 60 Hz to 16 kHz.
    Winamp,
}

impl EqBands {
    /// In Hz, low to high.
    pub const fn frequencies(self) -> &'static [f32; BANDS] {
        match self {
            Self::Iso => &[
                31.5, 63.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0,
            ],
            Self::Winamp => &[
                60.0, 170.0, 310.0, 600.0, 1000.0, 3000.0, 6000.0, 12000.0, 14000.0, 16000.0,
            ],
        }
    }

    /// The band closest to `hz`.
    pub fn nearest(self, hz: f32) -> usize {
        let away = |band: usize| (self.frequencies()[band] / hz).ln().abs();
        (0..BANDS)
            .min_by(|a, b| away(*a).total_cmp(&away(*b)))
            .unwrap_or(0)
    }

    /// `gains`, made for these bands, read off at those of `to`.
    pub fn convert(self, gains: &[f32; BANDS], to: Self) -> [f32; BANDS] {
        if self == to {
            return *gains;
        }
        let from = self.frequencies();
        to.frequencies().map(|hz| {
            let above = from.partition_point(|f| *f < hz);
            if above == 0 || above == BANDS {
                return gains[above.min(BANDS - 1)];
            }
            let (low, high) = (from[above - 1], from[above]);
            let part = (hz / low).ln() / (high / low).ln();
            gains[above - 1] + part * (gains[above] - gains[above - 1])
        })
    }
}

/// Works out the filters for ten sliders, at one sample rate.
#[derive(Debug, Clone)]
struct Design {
    rate: f64,
    /// Frequency and width of each filter.
    bands: [(f64, f64); BANDS],
    /// The frequencies, as [`biquad::power`] takes them.
    places: [f64; BANDS],
    /// The bands under half the sample rate: the others can't be heard.
    used: usize,
    /// What a dB missing at one band takes of each filter: the inverse of
    /// what a dB of each filter does at each band.
    shares: Matrix,
}

type Matrix = [[f64; BANDS]; BANDS];

fn identity() -> Matrix {
    std::array::from_fn(|i| std::array::from_fn(|j| f64::from(u8::from(i == j))))
}

impl Design {
    fn new(rate: f32, bands: EqBands) -> Self {
        let rate = f64::from(rate);
        let hz = bands.frequencies().map(f64::from);
        // Each reaches as far as the farther of its neighbours: narrower, they
        // leave a hollow between Winamp's bands, which are not evenly spread.
        let width = |i: usize| {
            let below = i.checked_sub(1).map_or(0.0, |low| (hz[i] / hz[low]).log2());
            let above = hz
                .get(i + 1)
                .map_or(TOP_WIDTH, |high| (high / hz[i]).log2());
            below.max(above)
        };
        let mut design = Self {
            rate,
            bands: std::array::from_fn(|i| (hz[i], width(i))),
            places: hz.map(|hz| biquad::place(hz, rate)),
            used: hz.iter().filter(|hz| **hz < rate / 2.0).count(),
            shares: [[0.0; BANDS]; BANDS],
        };
        const PROBE_DB: f64 = 6.0;
        let mut effect = identity();
        for filter in 0..design.used {
            let coefs = design.bell(filter, PROBE_DB);
            for (row, place) in effect.iter_mut().zip(design.places).take(design.used) {
                row[filter] = gain_db(biquad::power(&coefs, place)) / PROBE_DB;
            }
        }
        design.shares = inverse(effect);
        design
    }

    fn bell(&self, band: usize, db: f64) -> Coefs {
        let (hz, octaves) = self.bands[band];
        biquad::bell(self.rate, hz, octaves, db)
    }

    fn filters(&self, sliders: &[f32; BANDS]) -> [Coefs; BANDS] {
        let mut gains = [0.0; BANDS];
        let mut filters = std::array::from_fn(|band| {
            if band < self.used {
                self.bell(band, 0.0)
            } else {
                biquad::FLAT
            }
        });
        if sliders.iter().all(|db| *db == 0.0) {
            return filters;
        }
        for _ in 0..=ROUNDS {
            let missing: [f64; BANDS] = std::array::from_fn(|band| {
                if band >= self.used {
                    return 0.0;
                }
                f64::from(sliders[band]) - gain_db(power(&filters, self.places[band]))
            });
            for band in 0..self.used {
                let more: f64 = self.shares[band]
                    .iter()
                    .zip(&missing)
                    .map(|(share, db)| share * db)
                    .sum();
                gains[band] = (gains[band] + more).clamp(-FILTER_MAX_DB, FILTER_MAX_DB);
                filters[band] = self.bell(band, gains[band]);
            }
        }
        filters
    }
}

fn gain_db(power: f64) -> f64 {
    10.0 * power.log10()
}

/// Of filters one after the other.
fn power<'a>(filters: impl IntoIterator<Item = &'a Coefs>, place: f64) -> f64 {
    let each = filters.into_iter().map(|f| biquad::power(f, place));
    each.product()
}

/// By Gauss and Jordan. The bells barely reach past their neighbours, so
/// the diagonal always leads.
fn inverse(mut m: Matrix) -> Matrix {
    let mut out = identity();
    for pivot in 0..BANDS {
        let lead = m[pivot][pivot];
        for x in m[pivot].iter_mut().chain(&mut out[pivot]) {
            *x /= lead;
        }
        for row in (0..BANDS).filter(|row| *row != pivot) {
            let factor = m[row][pivot];
            for col in 0..BANDS {
                m[row][col] -= factor * m[pivot][col];
                out[row][col] -= factor * out[pivot][col];
            }
        }
    }
    out
}

/// A 10-band graphic equalizer for one or two channels. Nothing in it
/// allocates or blocks.
#[derive(Debug, Clone)]
pub struct Equalizer {
    design: Design,
    bands: EqBands,
    gains: [f32; BANDS],
    enabled: bool,
    filters: [Biquad; BANDS],
    /// Frames until the filters, gone flat, have rung out.
    ringing: u32,
}

impl Equalizer {
    /// Flat, and off.
    pub fn new(sample_rate: f32, bands: EqBands) -> Self {
        let design = Design::new(sample_rate, bands);
        let gains = [0.0; BANDS];
        Self {
            filters: design.filters(&gains).map(Biquad::new),
            design,
            bands,
            gains,
            enabled: false,
            ringing: 0,
        }
    }

    /// Where the sliders are, in dB. The sound glides to it.
    pub fn set(&mut self, enabled: bool, bands: EqBands, gains: &[f32; BANDS]) {
        if (enabled, bands, gains) == (self.enabled, self.bands, &self.gains) {
            return;
        }
        if bands != self.bands {
            self.design = Design::new(self.design.rate as f32, bands);
        }
        (self.enabled, self.bands, self.gains) = (enabled, bands, *gains);
        let rate = self.design.rate;
        let wanted = self.wanted();
        for (filter, coefs) in self.filters.iter_mut().zip(wanted) {
            filter.set(coefs, rate);
        }
        self.ringing = biquad::ramp_frames(rate) + (rate * RING_SECS) as u32;
    }

    /// The filters for what is set.
    fn wanted(&self) -> [Coefs; BANDS] {
        let gains = if self.enabled {
            self.gains
        } else {
            [0.0; BANDS]
        };
        self.design.filters(&gains)
    }

    fn is_flat(&self) -> bool {
        !self.enabled || self.gains.iter().all(|db| *db == 0.0)
    }

    /// It leaves every sample as it is.
    pub fn is_transparent(&self) -> bool {
        self.is_flat() && self.ringing == 0
    }

    /// Forget what was played, and be where the sliders are.
    pub fn reset(&mut self) {
        for filter in &mut self.filters {
            filter.reset();
        }
        self.ringing = 0;
    }

    /// Also forgets what was played.
    pub fn set_sample_rate(&mut self, sample_rate: f32) {
        self.design = Design::new(sample_rate, self.bands);
        self.filters = self.wanted().map(Biquad::new);
        self.ringing = 0;
    }

    /// Process interleaved samples of one or two channels in place.
    pub fn process(&mut self, samples: &mut [f32], channels: usize) {
        if self.is_transparent() {
            return;
        }
        biquad::run(&mut self.filters, samples, channels);
        if self.is_flat() {
            let frames = (samples.len() / channels.max(1)) as u32;
            self.ringing = self.ringing.saturating_sub(frames);
            if self.ringing == 0 {
                self.reset();
            }
        }
    }

    /// Gain at `hz` in dB, once the sound has got there.
    pub fn response_db(&self, hz: f32) -> f32 {
        let place = biquad::place(f64::from(hz), self.design.rate);
        gain_db(power(self.filters.iter().map(Biquad::target), place)) as f32
    }

    /// The highest gain at any frequency that can be heard, in dB; 0 when
    /// nothing is raised.
    pub fn peak_db(&self) -> f32 {
        const LOW: f32 = 20.0;
        const STEPS: i32 = 400;
        let high = 20_000_f32.min(self.design.rate as f32 * 0.499);
        (0..=STEPS)
            .map(|i| LOW * (high / LOW).powf(i as f32 / STEPS as f32))
            .chain(*self.bands.frequencies())
            .filter(|hz| *hz <= high)
            .map(|hz| self.response_db(hz))
            .fold(0.0, f32::max)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::TAU;

    const RATES: [f32; 9] = [
        8_000.0, 16_000.0, 22_050.0, 44_100.0, 48_000.0, 88_200.0, 96_000.0, 192_000.0, 384_000.0,
    ];
    const BOTH: [EqBands; 2] = [EqBands::Iso, EqBands::Winamp];

    fn at(rate: f32, bands: EqBands, gains: [f32; BANDS]) -> Equalizer {
        let mut eq = Equalizer::new(rate, bands);
        eq.set(true, bands, &gains);
        eq.reset();
        eq
    }

    /// Curves of all kinds, the wildest included.
    fn curves() -> Vec<[f32; BANDS]> {
        let mut seed = 7_u32;
        let mut curves: Vec<_> = (0..30)
            .map(|_| {
                std::array::from_fn(|_| {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    (seed >> 8) as f32 / (1 << 24) as f32 * 2.0 * EQ_MAX_DB - EQ_MAX_DB
                })
            })
            .collect();
        for db in [EQ_MAX_DB, -EQ_MAX_DB, 6.0] {
            curves.push([db; BANDS]);
            curves.push(std::array::from_fn(|i| if i % 2 == 0 { db } else { -db }));
            for band in 0..BANDS {
                curves.push(std::array::from_fn(|i| if i == band { db } else { 0.0 }));
            }
        }
        curves
    }

    fn wave(hz: f64, rate: f32, frames: usize) -> Vec<f32> {
        (0..frames)
            .map(|i| (0.05 * (TAU * hz / f64::from(rate) * i as f64).sin()) as f32)
            .collect()
    }

    #[test]
    fn the_gain_at_a_band_is_that_of_its_slider() {
        for bands in BOTH {
            for rate in RATES {
                for gains in curves() {
                    let eq = at(rate, bands, gains);
                    // Three of Winamp's bands are within half an octave: a
                    // zigzag there is out of reach.
                    let jumps = gains.windows(2).map(|w| (w[0] - w[1]).abs());
                    let near = match (bands, jumps.fold(0.0, f32::max)) {
                        (EqBands::Iso, _) => 0.01,
                        (_, 0.0..20.0) => 0.1,
                        _ => 6.0,
                    };
                    for (hz, db) in bands.frequencies().iter().zip(gains) {
                        let got = eq.response_db(*hz);
                        assert!(
                            *hz >= rate / 2.0 || (got - db).abs() < near,
                            "{bands:?} at {rate}, {hz} Hz: {got} for {gains:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn equal_sliders_make_a_level_line() {
        for (bands, near) in [(EqBands::Iso, 0.45), (EqBands::Winamp, 0.55)] {
            for rate in [44_100.0, 192_000.0] {
                for db in [6.0, -12.0] {
                    let eq = at(rate, bands, [db; BANDS]);
                    let (low, high) = (bands.frequencies()[0], bands.frequencies()[BANDS - 1]);
                    for i in 0..=300 {
                        let hz = low * (high / low).powf(i as f32 / 300.0);
                        let got = eq.response_db(hz);
                        let near = near * db.abs() / 6.0;
                        assert!((got - db).abs() < near, "{bands:?} {rate}, {hz} Hz: {got}");
                    }
                }
            }
        }
    }

    /// The same, on sound.
    #[test]
    fn what_the_sliders_show_is_heard() {
        let gains = [6.0, -3.0, 12.0, 0.0, -12.0, 3.0, 1.0, -6.0, 4.0, 8.0];
        for channels in [1, 2] {
            for (hz, db) in EqBands::Iso.frequencies().iter().zip(gains).skip(2) {
                let mut eq = at(44_100.0, EqBands::Iso, gains);
                let wave = wave(f64::from(*hz), 44_100.0, 22_050);
                let mut heard: Vec<f32> = wave.iter().flat_map(|x| vec![*x; channels]).collect();
                for block in heard.chunks_mut(441 * channels) {
                    eq.process(block, channels);
                }
                let loud = |samples: &[f32]| {
                    let half = &samples[samples.len() / 2..];
                    let sum: f64 = half.iter().map(|x| f64::from(*x).powi(2)).sum();
                    10.0 * (sum / half.len() as f64).log10() as f32
                };
                let got = loud(&heard) - loud(&wave);
                assert!((got - db).abs() < 0.05, "{hz} Hz: {got} dB, not {db}");
            }
        }
    }

    /// The bend between three samples: a step in the sound shows as a sharp
    /// one.
    fn sharpest(samples: &[f32]) -> f32 {
        samples
            .windows(3)
            .map(|w| (w[0] - 2.0 * w[1] + w[2]).abs())
            .fold(0.0, f32::max)
    }

    #[test]
    fn a_change_glides() {
        let rate = 48_000.0;
        let calm = sharpest(&wave(500.0, rate, 48_000));
        type Change = fn(&mut Equalizer);
        let up = [EQ_MAX_DB; BANDS];
        let changes: [(Change, Change); 3] = [
            (|_| {}, |eq| eq.set(true, EqBands::Iso, &[EQ_MAX_DB; BANDS])),
            (
                |eq| eq.set(true, EqBands::Iso, &[EQ_MAX_DB; BANDS]),
                |eq| eq.set(false, EqBands::Iso, &[EQ_MAX_DB; BANDS]),
            ),
            (
                |eq| eq.set(true, EqBands::Iso, &[EQ_MAX_DB; BANDS]),
                |eq| eq.set(true, EqBands::Winamp, &[EQ_MAX_DB; BANDS]),
            ),
        ];
        let boost = 10_f32.powf(up[0] / 20.0);
        for (i, (before, change)) in changes.iter().enumerate() {
            let mut eq = Equalizer::new(rate, EqBands::Iso);
            before(&mut eq);
            eq.reset();
            let mut heard = wave(500.0, rate, 48_000);
            let (a, b) = heard.split_at_mut(24_100);
            eq.process(a, 1);
            change(&mut eq);
            b.chunks_mut(480).for_each(|block| eq.process(block, 1));
            // Past the first samples, where the wave starts.
            let sharpest = sharpest(&heard[12_000..]);
            assert!(sharpest < calm * boost * 1.1, "{i}: {sharpest}, not {calm}");
        }
    }

    #[test]
    fn flat_it_leaves_every_sample_as_it_is() {
        let mut eq = Equalizer::new(48_000.0, EqBands::Winamp);
        let wave = wave(997.0, 48_000.0, 48_000);
        let untouched = |eq: &mut Equalizer| {
            let mut heard = wave.clone();
            eq.process(&mut heard, 2);
            eq.is_transparent() && heard == wave
        };
        assert!(untouched(&mut eq));
        eq.set(true, EqBands::Winamp, &[0.0; BANDS]);
        eq.process(&mut wave.clone(), 2);
        assert!(untouched(&mut eq), "every slider in the middle");

        eq.set(true, EqBands::Winamp, &[3.0; BANDS]);
        assert!(!untouched(&mut eq));
        eq.set(false, EqBands::Winamp, &[3.0; BANDS]);
        assert!(!eq.is_transparent(), "it has to ring out first");
        eq.process(&mut wave.clone(), 2);
        assert!(untouched(&mut eq), "off");
    }

    #[test]
    fn the_peak_is_the_highest_gain() {
        for bands in BOTH {
            for gains in curves() {
                let eq = at(44_100.0, bands, gains);
                let highest = (0..=20_000)
                    .map(|i| 20.0 * 1000_f32.powf(i as f32 / 20_000.0))
                    .map(|hz| eq.response_db(hz))
                    .fold(0.0, f32::max);
                assert!((eq.peak_db() - highest).abs() < 0.2, "{gains:?}");
            }
        }
        assert_eq!(at(44_100.0, EqBands::Iso, [-6.0; BANDS]).peak_db(), 0.0);
    }

    #[test]
    fn a_frequency_finds_its_band() {
        for bands in BOTH {
            for (i, hz) in bands.frequencies().iter().enumerate() {
                assert_eq!(bands.nearest(*hz), i);
                assert_eq!(bands.nearest(*hz * 1.05), i);
            }
        }
        assert_eq!(EqBands::Winamp.nearest(0.0), 0);
        assert_eq!(EqBands::Winamp.nearest(20_000.0), 9);
    }

    #[test]
    fn a_curve_moves_to_other_bands() {
        let gains = [8.0, 7.0, 5.0, 2.0, 0.0, 1.0, -3.0, -4.0, -5.0, -6.0];
        let winamp = EqBands::Iso.convert(&gains, EqBands::Winamp);
        // Both have a band at 1 and at 16 kHz.
        assert_eq!((winamp[4], winamp[9]), (1.0, -6.0));
        assert!((7.0..7.1).contains(&winamp[0]), "60 Hz: {}", winamp[0]);
        assert!((3.0..4.0).contains(&winamp[1]), "170 Hz: {}", winamp[1]);
        let back = EqBands::Winamp.convert(&winamp, EqBands::Iso);
        // Nothing is known below 60 Hz.
        assert_eq!(back[0], winamp[0]);
        assert_eq!(EqBands::Iso.convert(&gains, EqBands::Iso), gains);
    }
}
