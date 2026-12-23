//! Second-order filters for one or two channels.

use std::f64::consts::{SQRT_2, TAU};

/// `b0 b1 b2 a1 a2`, with `a0` at 1.
pub(crate) type Coefs = [f64; 5];

/// New coefficients are reached over this time: a change doesn't click, and
/// doesn't lag either.
const RAMP_SECS: f64 = 0.010;
/// A bell has this share of its height, in dB, at the width it is given.
const SHARE: f64 = 0.3;
/// Below this height, in dB, a bell is as good as flat.
const FLAT_DB: f64 = 1e-3;

/// Changes nothing.
pub(crate) const FLAT: Coefs = [1.0, 0.0, 0.0, 0.0, 0.0];

/// A filter whose coefficients glide when they change.
#[derive(Debug, Clone)]
pub(crate) struct Biquad {
    now: Coefs,
    target: Coefs,
    step: Coefs,
    /// Frames until `target` is reached.
    ramp: u32,
    /// Both channels of the last inputs and outputs: x1, x2, y1, y2.
    past: [[f64; 2]; 4],
}

impl Biquad {
    pub fn new(coefs: Coefs) -> Self {
        Self {
            now: coefs,
            target: coefs,
            step: [0.0; 5],
            ramp: 0,
            past: [[0.0; 2]; 4],
        }
    }

    /// The coefficients it has, or is on its way to.
    pub fn target(&self) -> &Coefs {
        &self.target
    }

    pub fn set(&mut self, target: Coefs, rate: f64) {
        let frames = ramp_frames(rate);
        self.target = target;
        self.step = std::array::from_fn(|i| (target[i] - self.now[i]) / f64::from(frames));
        self.ramp = frames;
    }

    /// Forget what was played, and be where it was going.
    pub fn reset(&mut self) {
        self.now = self.target;
        self.ramp = 0;
        self.past = [[0.0; 2]; 4];
    }

    #[inline(always)]
    pub fn tick(&mut self, x: [f64; 2]) -> [f64; 2] {
        if self.ramp > 0 {
            self.ramp -= 1;
            self.now = if self.ramp == 0 {
                self.target
            } else {
                std::array::from_fn(|i| self.now[i] + self.step[i])
            };
        }
        let [b0, b1, b2, a1, a2] = self.now;
        let [x1, x2, y1, y2] = self.past;
        let y =
            std::array::from_fn(|c| b0 * x[c] + b1 * x1[c] + b2 * x2[c] - a1 * y1[c] - a2 * y2[c]);
        self.past = [x, x1, y, y1];
        y
    }

    /// Drop what has faded to nothing: such numbers slow a processor down a
    /// hundredfold. Once a block is enough.
    pub fn settle(&mut self) {
        for v in self.past.iter_mut().flatten() {
            if v.abs() < 1e-30 {
                *v = 0.0;
            }
        }
    }
}

pub(crate) fn ramp_frames(rate: f64) -> u32 {
    (rate * RAMP_SECS).round().max(1.0) as u32
}

/// Run `samples` (one or two channels) through `filters`, one after the
/// other, rounded once at the end.
pub(crate) fn run(filters: &mut [Biquad], samples: &mut [f32], channels: usize) {
    match channels {
        1 => {
            for s in samples.iter_mut() {
                let x = [f64::from(*s), 0.0];
                *s = filters.iter_mut().fold(x, |x, f| f.tick(x))[0] as f32;
            }
        }
        2 => {
            for frame in samples.as_chunks_mut::<2>().0 {
                let x = frame.map(f64::from);
                *frame = filters
                    .iter_mut()
                    .fold(x, |x, f| f.tick(x))
                    .map(|y| y as f32);
            }
        }
        _ => {}
    }
    for f in filters {
        f.settle();
    }
}

/// Where a frequency is on the unit circle, as [`power`] needs it.
pub(crate) fn place(hz: f64, rate: f64) -> f64 {
    (TAU / 2.0 * hz / rate).sin().powi(2)
}

/// The square of the gain at a [`place`].
pub(crate) fn power(c: &Coefs, place: f64) -> f64 {
    let part = |p0: f64, p1: f64, p2: f64| {
        let (even, odd) = (p0 + p1 + p2, p0 - p1 + p2);
        even * even * (1.0 - place) + odd * odd * place - 16.0 * p0 * p2 * place * (1.0 - place)
    };
    part(c[0], c[1], c[2]) / part(1.0, c[3], c[4])
}

/// A bell of `db` around `hz`, which has [`SHARE`] of that `octaves` away.
/// A cut is the exact inverse of the boost.
///
/// The usual way from an analog filter to a digital one squeezes everything
/// below half the sample rate: a bell at 16 kHz comes out three times too
/// narrow at 44.1 kHz. Here the poles are those of the analog filter and the
/// zeros are placed for the right gain at 0 Hz and at the top of the bell
/// (M. Vicanek, "Matched Second Order Digital Filters", 2016), so it keeps
/// its shape at every rate.
pub(crate) fn bell(rate: f64, hz: f64, octaves: f64, db: f64) -> Coefs {
    let height = db.abs().max(FLAT_DB);
    let gain = 10_f64.powf(height / 20.0);
    let damping = {
        let ratio = octaves.exp2();
        let share = 10_f64.powf(SHARE * height / 10.0);
        let width = (ratio - 1.0 / ratio) * ((share - 1.0) / (gain - share / gain)).sqrt();
        0.5 * width / gain.sqrt()
    };
    let w = TAU * hz / rate;
    let a1 = -2.0 * (-damping * w).exp() * ((1.0 - damping * damping).max(0.0).sqrt() * w).cos();
    let a2 = (-2.0 * damping * w).exp();
    if db.abs() < FLAT_DB {
        return [1.0, a1, a2, a1, a2];
    }

    // The power of both polynomials is a sum of three terms, which are known
    // for the poles and wanted for the zeros.
    let s = place(hz, rate);
    let c = 1.0 - s;
    let (p0, p1, p2) = ((1.0 + a1 + a2).powi(2), (1.0 - a1 + a2).powi(2), -4.0 * a2);
    let top = gain * gain * (p0 * c + p1 * s + p2 * 4.0 * c * s);
    let slope = gain * gain * (p1 - p0 + 4.0 * (c - s) * p2);
    let q2 = (top - slope * s - p0) / (4.0 * s * s);
    let q1 = (slope + p0 + 4.0 * (s - c) * q2).max(0.0);
    let (even, odd) = (p0.sqrt(), q1.sqrt());
    let mean = (even + odd) / 2.0;
    let b0 = (mean + (mean * mean + q2).max(0.0).sqrt()) / 2.0;
    let b1 = (even - odd) / 2.0;
    let b2 = -q2 / (4.0 * b0);

    if db > 0.0 {
        [b0, b1, b2, a1, a2]
    } else {
        [1.0 / b0, a1 / b0, a2 / b0, b1 / b0, b2 / b0]
    }
}

/// `db` under `hz`, nothing far above it (R. Bristow-Johnson's cookbook, at
/// the steepest slope that has no bump).
pub(crate) fn low_shelf(rate: f64, hz: f64, db: f64) -> Coefs {
    shelf(rate, hz, db, 1.0)
}

/// `db` above `hz`, nothing far under it.
pub(crate) fn high_shelf(rate: f64, hz: f64, db: f64) -> Coefs {
    shelf(rate, hz, db, -1.0)
}

/// The two shelves mirror each other in the frequency: `side` is 1 for the
/// low one and -1 for the high one.
fn shelf(rate: f64, hz: f64, db: f64, side: f64) -> Coefs {
    if hz >= rate / 2.0 {
        return FLAT;
    }
    let a = 10_f64.powf(db / 40.0);
    let w = TAU * hz / rate;
    let cos = side * w.cos();
    let alpha = a.sqrt() * SQRT_2 * w.sin();
    let (up, down) = (a + 1.0, a - 1.0);
    let a0 = up + down * cos + alpha;
    [
        a * (up - down * cos + alpha) / a0,
        side * 2.0 * a * (down - up * cos) / a0,
        a * (up - down * cos - alpha) / a0,
        side * -2.0 * (down + up * cos) / a0,
        (up + down * cos - alpha) / a0,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATES: [f64; 6] = [8e3, 44.1e3, 48e3, 96e3, 192e3, 384e3];

    fn db_at(coefs: &Coefs, hz: f64, rate: f64) -> f64 {
        10.0 * power(coefs, place(hz, rate)).log10()
    }

    /// Both halves of a filter: what it does comes to an end, and so does
    /// what its inverse does.
    fn assert_stable([b0, b1, b2, a1, a2]: Coefs, what: &str) {
        for (first, second) in [(a1, a2), (b1 / b0, b2 / b0)] {
            assert!(
                second.abs() < 1.0 && first.abs() < 1.0 + second,
                "{what}: {first} {second}"
            );
        }
    }

    #[test]
    fn a_bell_is_as_high_and_as_wide_as_asked() {
        for rate in RATES {
            for hz in [31.5, 60.0, 1000.0, 3500.0, 16_000.0] {
                if hz >= rate / 2.0 {
                    continue;
                }
                for octaves in [0.2, 1.0, 1.6] {
                    for db in (-30..=30).map(f64::from) {
                        let bell = bell(rate, hz, octaves, db);
                        let what = format!("{rate} {hz} {octaves} {db}");
                        assert_stable(bell, &what);
                        let top = db_at(&bell, hz, rate);
                        assert!((top - db).abs() < 1e-4, "{what}: {top}");
                        let side = db_at(&bell, hz / octaves.exp2(), rate);
                        // Less so right under half the sample rate.
                        let near = if rate > 40e3 { 0.04 } else { 0.11 };
                        assert!(
                            (side - SHARE * db).abs() <= near * db.abs() + 1e-3,
                            "{what}: {side}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn a_bell_keeps_its_shape_at_every_rate() {
        let fine = bell(384e3, 12_000.0, 1.0, 12.0);
        let coarse = bell(44.1e3, 12_000.0, 1.0, 12.0);
        for hz in [1000.0, 6000.0, 9000.0, 14_000.0, 18_000.0, 20_000.0] {
            let (a, b) = (db_at(&fine, hz, 384e3), db_at(&coarse, hz, 44.1e3));
            assert!((a - b).abs() < 1.0, "{hz} Hz: {a} {b}");
        }
    }

    #[test]
    fn a_shelf_is_level_on_both_sides() {
        for rate in [44.1e3, 192e3] {
            for db in [-12.0, 0.0, 6.0] {
                let low = low_shelf(rate, 200.0, db);
                let high = high_shelf(rate, 4000.0, db);
                for (coefs, up, middle, down) in
                    [(low, 5.0, 200.0, 8000.0), (high, 20_000.0, 4000.0, 100.0)]
                {
                    assert_stable(coefs, "shelf");
                    assert!((db_at(&coefs, up, rate) - db).abs() < 0.05);
                    assert!((db_at(&coefs, middle, rate) - db / 2.0).abs() < 0.01);
                    assert!(db_at(&coefs, down, rate).abs() < 0.05);
                }
            }
        }
        assert_eq!(high_shelf(8e3, 4000.0, 6.0), FLAT);
    }
}
