//! What there is in the equalizer, where, and how the skin draws it. All in
//! skin pixels.

use crate::wsz_ui::renderer::Part;
use egui::{Pos2, Rect, Vec2};
use oneamp_core::{EQ_MAX_DB, EqBands, EqCurve};

const BANDS: usize = 10;

fn rect((x, y, w, h): Part) -> Rect {
    Rect::from_min_size(Pos2::new(x as f32, y as f32), Vec2::new(w as f32, h as f32))
}

/// The right and lower edges belong to what follows.
fn contains(place: Part, at: Pos2) -> bool {
    let Rect { min, max } = rect(place);
    (min.x..max.x).contains(&at.x) && (min.y..max.y).contains(&at.y)
}

/// How far down from +12 dB, of `travel`.
fn depth(db: f32, travel: u32) -> f32 {
    (EQ_MAX_DB - db).clamp(0.0, 2.0 * EQ_MAX_DB) / (2.0 * EQ_MAX_DB) * travel as f32
}

/// What can be clicked, except the sliders.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Spot {
    Close,
    Enabled,
    Auto,
    Presets,
    // The marks between the preamp and the bands put all bands there.
    Highest,
    Flat,
    Lowest,
}

impl Spot {
    const ALL: [Self; 7] = [
        Self::Close,
        Self::Enabled,
        Self::Auto,
        Self::Presets,
        Self::Highest,
        Self::Flat,
        Self::Lowest,
    ];

    fn place(self) -> Part {
        match self {
            Self::Close => (264, 3, 9, 9),
            Self::Enabled => (14, 18, 25, 12),
            Self::Auto => (39, 18, 33, 12),
            Self::Presets => (217, 18, 44, 12),
            Self::Highest => (42, 35, 32, 9),
            Self::Flat => (42, 64, 32, 9),
            Self::Lowest => (42, 94, 32, 9),
        }
    }

    pub fn rect(self) -> Rect {
        rect(self.place())
    }

    pub fn all() -> impl Iterator<Item = Self> {
        Self::ALL.into_iter()
    }

    pub fn at(at: Pos2) -> Option<Self> {
        Self::all().find(|spot| contains(spot.place(), at))
    }

    /// How the skin draws it, pressed or not and with what it switches on or
    /// off, and where; `None` when the background shows it already.
    pub fn sprite(self, pressed: bool, on: bool) -> Option<(Part, (u32, u32))> {
        let (x, y, w, h) = self.place();
        let across = 59 * u32::from(on) + 118 * u32::from(pressed);
        let from = match self {
            Self::Close if pressed => (0, 125),
            Self::Enabled => (10 + across, 119),
            Self::Auto => (35 + across, 119),
            Self::Presets => (224, if pressed { 176 } else { 164 }),
            _ => return None,
        };
        Some(((from.0, from.1, w, h), (x, y)))
    }

    /// Hover hint (see `wsz_ui::tip`).
    pub fn tip(self) -> &'static str {
        match self {
            Self::Close => "Close",
            Self::Enabled => "Equalizer on / off",
            Self::Auto => "Auto: some tracks have a curve of their own",
            Self::Presets => "Presets: load, save, delete",
            Self::Highest => "All bands to +12 dB",
            Self::Flat => "All bands to 0 dB",
            Self::Lowest => "All bands to -12 dB",
        }
    }
}

/// The preamp, or a band by its number from the lowest on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EqSlider {
    Preamp,
    Band(usize),
}

impl EqSlider {
    const TOP: u32 = 38;
    const HEIGHT: u32 = 63;
    const WIDTH: u32 = 14;
    const THUMB: u32 = 11;
    /// How far the thumb goes.
    const TRAVEL: u32 = Self::HEIGHT - Self::THUMB;

    pub fn all() -> impl Iterator<Item = Self> {
        [Self::Preamp].into_iter().chain((0..BANDS).map(Self::Band))
    }

    pub fn at(at: Pos2) -> Option<Self> {
        Self::all().find(|slider| contains(slider.place(), at))
    }

    fn place(self) -> Part {
        let x = match self {
            Self::Preamp => 21,
            Self::Band(band) => 78 + 18 * band as u32,
        };
        (x, Self::TOP, Self::WIDTH, Self::HEIGHT)
    }

    pub fn rect(self) -> Rect {
        rect(self.place())
    }

    /// Where it is, in dB.
    pub fn of(self, curve: &EqCurve) -> f32 {
        match self {
            Self::Preamp => curve.preamp_db,
            Self::Band(band) => curve.gains_db[band],
        }
    }

    /// `curve` with this slider put there.
    pub fn put(self, curve: EqCurve, db: f32) -> EqCurve {
        match self {
            Self::Preamp => EqCurve {
                preamp_db: db,
                ..curve
            }
            .sanitized(),
            Self::Band(band) => curve.with_band(band, db),
        }
    }

    pub fn name(self, bands: EqBands) -> String {
        match self {
            Self::Preamp => "Preamp".to_owned(),
            Self::Band(band) => match bands.frequencies()[band] {
                hz if hz >= 1000.0 => format!("{} kHz", hz / 1000.0),
                hz => format!("{hz} Hz"),
            },
        }
    }

    /// The strip behind the thumb, and the thumb: from a sheet, and to where
    /// in the window. There are 28 strips, from the one for -12 dB on.
    pub fn sprites(self, db: f32, held: bool) -> [(Part, (u32, u32)); 2] {
        const STRIPS: u32 = 28;
        const IN_A_ROW: u32 = 14;
        let (x, y, w, h) = self.place();
        let strip = STRIPS - 1 - depth(db, STRIPS - 1).round() as u32;
        let strip_at = (13 + 15 * (strip % IN_A_ROW), 164 + 65 * (strip / IN_A_ROW));
        let thumb = (0, if held { 176 } else { 164 }, Self::THUMB, Self::THUMB);
        let down = depth(db, Self::TRAVEL).round() as u32;
        [
            ((strip_at.0, strip_at.1, w, h), (x, y)),
            (thumb, (x + 1, y + down)),
        ]
    }

    /// Where on the thumb this is, from its top: a slider is taken as it lies
    /// under the mouse, or by the middle of the thumb when the mouse is next
    /// to it.
    pub fn grip(self, db: f32, at: Pos2) -> f32 {
        let on_thumb = at.y - Self::TOP as f32 - depth(db, Self::TRAVEL);
        if (0.0..=Self::THUMB as f32).contains(&on_thumb) {
            on_thumb
        } else {
            Self::THUMB as f32 / 2.0
        }
    }

    /// Where a thumb that is held there goes with the mouse: to a tenth of a
    /// dB, and to 0 dB when close to it.
    pub fn drag(self, grip: f32, at: Pos2) -> f32 {
        let down = (at.y - Self::TOP as f32 - grip) / Self::TRAVEL as f32;
        let db = EQ_MAX_DB - down.clamp(0.0, 1.0) * 2.0 * EQ_MAX_DB;
        if db.abs() < 0.6 {
            0.0
        } else {
            (db * 10.0).round() / 10.0
        }
    }
}

/// The small display with the curve.
pub mod graph {
    use super::*;

    const X: u32 = 86;
    const Y: u32 = 17;
    pub const WIDTH: usize = 113;
    const HEIGHT: u32 = 19;
    /// The columns of the lowest and of the next band.
    const FIRST: f32 = 2.0;
    const STEP: f32 = 12.0;

    /// The frequency of a column. As the sliders, the bands are at the same
    /// distance from each other, whatever they are.
    fn frequency(bands: EqBands, column: usize) -> f32 {
        let hz = bands.frequencies();
        let place = (column as f32 - FIRST) / STEP;
        let low = (place.max(0.0) as usize).min(BANDS - 2);
        hz[low] * (hz[low + 1] / hz[low]).powf(place - low as f32)
    }

    /// How deep under the upper edge the gain at each column is.
    pub fn heights(curve: &EqCurve) -> [u32; WIDTH] {
        let mut eq = oneamp_core::Equalizer::new(48_000.0, curve.bands);
        eq.set(true, curve.bands, &curve.gains_db);
        std::array::from_fn(|column| {
            let db = eq.response_db(frequency(curve.bands, column));
            depth(db, HEIGHT - 1).round() as u32
        })
    }

    /// The empty display, the line of the preamp and the curve, in the
    /// colors the skin has for each height.
    pub fn sprites(preamp_db: f32, heights: &[u32; WIDTH]) -> Vec<(Part, (u32, u32))> {
        let line = depth(preamp_db, HEIGHT - 1).round() as u32;
        let width = WIDTH as u32;
        let mut sprites = vec![
            ((0, 294, width, HEIGHT), (X, Y)),
            ((0, 314, width, 1), (X, Y + line)),
        ];
        let before = heights.first().into_iter().chain(heights);
        for (column, (from, to)) in before.zip(heights).enumerate() {
            // Down or up to the height of the column before, but for one.
            let (top, bottom) = if from < to {
                (from + 1, *to)
            } else {
                (*to, (*from).saturating_sub(1).max(*to))
            };
            let part = (115, 294 + top, 1, bottom - top + 1);
            sprites.push((part, (X + column as u32, Y + top)));
        }
        sprites
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn the_curve_goes_through_the_sliders() {
            for bands in [EqBands::Iso, EqBands::Winamp] {
                let gains = [6.0, 4.0, 2.0, 0.0, -2.0, -4.0, -2.0, 0.0, 3.0, 6.0];
                let curve = EqCurve::new(bands, gains);
                let heights = heights(&curve);
                for (band, (hz, db)) in bands.frequencies().iter().zip(gains).enumerate() {
                    let column = 2 + 12 * band;
                    assert!((frequency(bands, column) / hz - 1.0).abs() < 1e-5);
                    let away = heights[column] as f32 - depth(db, HEIGHT - 1);
                    assert!(away.abs() < 0.6, "{hz} Hz: {away}");
                }
                assert!(frequency(bands, 0) > 20.0 && frequency(bands, WIDTH - 1) < 20_000.0);
            }
        }

        #[test]
        fn the_curve_has_no_holes() {
            let mut heights = [9; WIDTH];
            heights[10] = 0;
            heights[11] = 18;
            let curve = &sprites(0.0, &heights)[2..];
            let runs: Vec<_> = curve[9..13]
                .iter()
                .map(|(part, to)| (to.1 - Y, part.3))
                .collect();
            assert_eq!(runs, [(9, 1), (0, 9), (1, 18), (9, 9)]);
            for (part, (_, y)) in curve {
                assert_eq!(part.1 - 294, y - Y);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `eqmain.bmp` is 275 pixels wide and 315 high.
    fn is_on_the_sheet((x, y, w, h): Part) -> bool {
        x + w <= 275 && y + h <= 315
    }

    #[test]
    fn everything_has_a_place_of_its_own() {
        let window = Rect::from_min_size(Pos2::ZERO, Vec2::new(275.0, 116.0));
        let places: Vec<Rect> = Spot::all()
            .map(Spot::rect)
            .chain(EqSlider::all().map(EqSlider::rect))
            .collect();
        for (i, place) in places.iter().enumerate() {
            assert!(window.contains_rect(*place));
            for other in &places[i + 1..] {
                assert!(
                    !place.intersect(*other).is_positive(),
                    "{place:?} {other:?}"
                );
            }
        }
        for spot in Spot::all() {
            for bits in 0..4 {
                if let Some((part, _)) = spot.sprite(bits & 1 > 0, bits & 2 > 0) {
                    assert!(is_on_the_sheet(part), "{spot:?}");
                }
            }
        }
    }

    #[test]
    fn a_slider_has_the_strip_of_its_gain() {
        let sprites = |db| EqSlider::Band(0).sprites(db, false);
        // From the lowest, in the upper row, to the highest.
        let strip = |db: f32| {
            let ((x, y, ..), _) = sprites(db)[0];
            ((x - 13) / 15, (y - 164) / 65)
        };
        assert_eq!(strip(-12.0), (0, 0));
        assert_eq!(strip(-0.5), (13, 0));
        assert_eq!(strip(0.5), (0, 1));
        assert_eq!(strip(12.0), (13, 1));
        let top = |db: f32| sprites(db)[1].1.1;
        assert_eq!((top(12.0), top(0.0), top(-12.0)), (38, 64, 90));
        for tenth in -120..=120 {
            for (part, _) in sprites(tenth as f32 / 10.0) {
                assert!(is_on_the_sheet(part));
            }
        }
    }

    #[test]
    fn a_click_on_the_thumb_moves_nothing() {
        let slider = EqSlider::Band(3);
        let x = slider.rect().center().x;
        for db in [-12.0, -7.3, 0.0, 4.1, 12.0] {
            let top = 38.0 + depth(db, EqSlider::TRAVEL);
            for within in [0.1, 5.0, 10.9] {
                let at = Pos2::new(x, top + within);
                assert_eq!(slider.drag(slider.grip(db, at), at), db);
            }
        }
        // Next to it, its middle goes to the mouse.
        let at = Pos2::new(x, 38.0);
        assert_eq!(slider.drag(slider.grip(0.0, at), at), 12.0);
        let middle = Pos2::new(x, 70.0);
        assert_eq!(slider.drag(slider.grip(12.0, middle), middle), 0.0);
    }

    #[test]
    fn sliders_are_named_after_their_frequency() {
        let names = |bands| [0, 4, 9].map(|band| EqSlider::Band(band).name(bands));
        assert_eq!(names(EqBands::Iso), ["31.5 Hz", "500 Hz", "16 kHz"]);
        assert_eq!(names(EqBands::Winamp), ["60 Hz", "1 kHz", "16 kHz"]);
    }
}
