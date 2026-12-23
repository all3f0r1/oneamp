//! The visualizer of the main window: spectrum, oscilloscope or level
//! meter, drawn pixel by pixel in the colours of the skin's `viscolor.txt`.

use crate::wsz_ui::main_window::VisualizerMode;
use egui::{Color32, Mesh, Pos2, Rect, Shape, Ui, Vec2};
use oneamp_core::Visuals;
use oneamp_core::visualization::SPECTRUM_BANDS;
use oneamp_core::wsz::viscolor::VisColors;
use std::time::Instant;

/// What the height of a bar of the spectrum stands for.
const SPECTRUM_RANGE_DB: f32 = 60.0;
/// What the width of the meter stands for.
const METER_RANGE_DB: f32 = 40.0;

/// How the oscilloscope is drawn, as in Winamp.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum OscilloscopeStyle {
    /// An unbroken line.
    #[default]
    Lines,
    /// Its highest and lowest points only.
    Dots,
    /// Filled from the middle.
    Solid,
}

/// How fast the bars of the spectrum fall, and the marks above them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum FalloffSpeed {
    Slow,
    #[default]
    Medium,
    Fast,
}

impl FalloffSpeed {
    /// In heights of the display: per second for a bar, per second and per
    /// second for a mark, which starts slowly.
    fn rate(self) -> f32 {
        match self {
            FalloffSpeed::Slow => 1.0,
            FalloffSpeed::Medium => 2.0,
            FalloffSpeed::Fast => 4.0,
        }
    }
}

/// What the menu of the visualizer sets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct VisualizerOptions {
    /// Whether a mark stays above each bar of the spectrum for a moment.
    pub spectrum_peak_hold: bool,
    pub spectrum_falloff: FalloffSpeed,
    pub oscilloscope_style: OscilloscopeStyle,
}

impl Default for VisualizerOptions {
    fn default() -> Self {
        Self {
            spectrum_peak_hold: true,
            spectrum_falloff: FalloffSpeed::default(),
            oscilloscope_style: OscilloscopeStyle::default(),
        }
    }
}

/// A bar that rises at once and falls slowly, and the mark it leaves where
/// it was highest. All from 0 to 1.
#[derive(Debug, Clone, Copy, Default)]
struct Bar {
    height: f32,
    mark: f32,
    /// How fast the mark falls by now.
    fall: f32,
}

impl Bar {
    /// `top`: how high the mark must be at least.
    fn follow(&mut self, height: f32, top: f32, rate: f32, seconds: f32) {
        self.height = height.max(self.height - rate * seconds);
        let top = top.max(self.height);
        if top >= self.mark {
            (self.mark, self.fall) = (top, 0.0);
        } else {
            self.fall += rate * seconds;
            self.mark = top.max(self.mark - self.fall * seconds);
        }
    }
}

/// Position and size in skin pixels, and the line of `viscolor.txt` that
/// gives the colour.
type Block = (u32, u32, u32, u32, usize);

#[derive(Default)]
pub struct Visualizer {
    pub options: VisualizerOptions,
    spectrum: [Bar; SPECTRUM_BANDS],
    waveform: Vec<(f32, f32)>,
    /// Left and right.
    meter: [Bar; 2],
    updated: Option<Instant>,
}

impl Visualizer {
    /// Show nothing, until the next [`update`](Self::update).
    pub fn clear(&mut self) {
        *self = Self {
            options: self.options,
            ..Default::default()
        };
    }

    pub fn update(&mut self, heard: &Visuals) {
        let now = Instant::now();
        // After a pause the bars take up from where they were.
        let seconds = self
            .updated
            .replace(now)
            .map_or(0.0, |before| (now - before).as_secs_f32().min(0.1));
        self.follow(heard, seconds);
    }

    fn follow(&mut self, heard: &Visuals, seconds: f32) {
        let rate = self.options.spectrum_falloff.rate();
        for (bar, level) in self.spectrum.iter_mut().zip(heard.spectrum) {
            let height = (1.0 + level / SPECTRUM_RANGE_DB).clamp(0.0, 1.0);
            bar.follow(height, height, rate, seconds);
        }
        for (bar, (rms, peak)) in self.meter.iter_mut().zip(heard.rms.iter().zip(heard.peak)) {
            let share = |level: f32| (1.0 + 20.0 * level.log10() / METER_RANGE_DB).clamp(0.0, 1.0);
            bar.follow(share(*rms), share(peak), rate, seconds);
        }
        self.waveform.clone_from(&heard.waveform);
    }

    /// Draw in `size` skin pixels from `corner` on.
    pub fn paint(
        &self,
        ui: &Ui,
        mode: VisualizerMode,
        corner: Pos2,
        size: (u32, u32),
        scale: f32,
        colors: &VisColors,
    ) {
        let mut mesh = Mesh::default();
        for (x, y, w, h, color) in self.blocks(mode, size, colors) {
            let at = corner + Vec2::new(x as f32, y as f32) * scale;
            let [r, g, b] = colors[color];
            mesh.add_colored_rect(
                Rect::from_min_size(at, Vec2::new(w as f32, h as f32) * scale),
                Color32::from_rgb(r, g, b),
            );
        }
        ui.painter().add(Shape::mesh(mesh));
    }

    fn blocks(&self, mode: VisualizerMode, (w, h): (u32, u32), colors: &VisColors) -> Vec<Block> {
        if mode == VisualizerMode::Off {
            return Vec::new();
        }
        let mut blocks = vec![(0, 0, w, h, 0)];
        // The small display of the mini mode is plain.
        if h >= 16 {
            let dots = (1..h).step_by(2);
            blocks.extend(dots.flat_map(|y| (0..w).step_by(2).map(move |x| (x, y, 1, 1, 1))));
        }
        match mode {
            VisualizerMode::Spectrum => self.add_spectrum(&mut blocks, w, h),
            VisualizerMode::Oscilloscope => self.add_waveform(&mut blocks, w, h),
            VisualizerMode::PeakMeter => self.add_meter(&mut blocks, w, h, colors),
            VisualizerMode::Off => {}
        }
        blocks
    }

    /// Bars, one pixel apart.
    fn add_spectrum(&self, blocks: &mut Vec<Block>, w: u32, h: u32) {
        let pitch = w / SPECTRUM_BANDS as u32;
        for (bar, x) in self.spectrum.iter().zip((0..).step_by(pitch as usize)) {
            let rows = (bar.height * h as f32).round() as u32;
            blocks.extend((0..rows).map(|row| (x, h - 1 - row, pitch - 1, 1, heat(row, h))));
            let mark = (bar.mark * h as f32).round() as u32;
            if self.options.spectrum_peak_hold && mark > rows {
                blocks.push((x, h - mark, pitch - 1, 1, 23));
            }
        }
    }

    fn add_waveform(&self, blocks: &mut Vec<Block>, w: u32, h: u32) {
        let row = |s: f32| (((1.0 - s) * 0.5 * h as f32) as u32).min(h - 1);
        // From white in the middle to grey, in most skins.
        let color = |row: u32| {
            let middle = h as f32 / 2.0;
            18 + ((row as f32 + 0.5 - middle).abs() / middle * 5.0) as usize
        };
        let mut before: Option<(u32, u32)> = None;
        for x in 0..w {
            let part = |x: u32| x as usize * self.waveform.len() / w as usize;
            let part = &self.waveform[part(x)..part(x + 1)];
            let Some((low, high)) = part
                .iter()
                .copied()
                .reduce(|a, b| (a.0.min(b.0), a.1.max(b.1)))
            else {
                continue;
            };
            let (mut top, mut bottom) = (row(high), row(low));
            match self.options.oscilloscope_style {
                OscilloscopeStyle::Lines => {
                    let rows = (top, bottom);
                    if let Some((before_top, before_bottom)) = before {
                        top = top.min(before_bottom + 1);
                        bottom = bottom.max(before_top.saturating_sub(1));
                    }
                    before = Some(rows);
                }
                OscilloscopeStyle::Dots => {
                    blocks.push((x, top, 1, 1, color(top)));
                    top = bottom;
                }
                OscilloscopeStyle::Solid => {
                    top = top.min(h / 2);
                    bottom = bottom.max((h - 1) / 2);
                }
            }
            blocks.extend((top..=bottom).map(|row| (x, row, 1, 1, color(row))));
        }
    }

    /// The left channel above the right one.
    fn add_meter(&self, blocks: &mut Vec<Block>, w: u32, h: u32, colors: &VisColors) {
        // Some skins cut the bars of the spectrum into slices with a line of
        // the background every other step: these ones stay whole.
        let heat = |x: u32| {
            let color = heat(x, w);
            if colors[color] == colors[0] {
                color - 1
            } else {
                color
            }
        };
        let thick = (h - 1) / 2;
        for (bar, y) in self.meter.iter().zip([0, h - thick]) {
            let columns = (bar.height * w as f32).round() as u32;
            blocks.extend((0..columns).map(|x| (x, y, 1, thick, heat(x))));
            let mark = (bar.mark * w as f32).round() as u32;
            if mark > columns {
                blocks.push((mark - 1, y, 1, thick, 23));
            }
        }
    }
}

/// The colour of the `n`th step out of `of`: green to red in most skins.
fn heat(n: u32, of: u32) -> usize {
    17 - (n * 16 / of) as usize
}

#[cfg(test)]
mod tests {
    use super::*;
    use VisualizerMode::*;
    use oneamp_core::wsz::viscolor::DEFAULT_VIS_COLORS as COLORS;

    const MAIN: (u32, u32) = (76, 16);
    const MINI: (u32, u32) = (38, 5);

    fn loud() -> Visuals {
        Visuals {
            spectrum: [0.0; SPECTRUM_BANDS],
            waveform: vec![(-1.0, 1.0); 152],
            peak: [1.0; 2],
            rms: [1.0; 2],
        }
    }

    #[test]
    fn everything_stays_in_the_display() {
        let mut visualizer = Visualizer::default();
        for heard in [Visuals::silence(), loud(), Visuals::silence()] {
            visualizer.follow(&heard, 0.03);
            for style in [
                OscilloscopeStyle::Lines,
                OscilloscopeStyle::Dots,
                OscilloscopeStyle::Solid,
            ] {
                visualizer.options.oscilloscope_style = style;
                for (w, h) in [MAIN, MINI] {
                    for mode in [Spectrum, Oscilloscope, PeakMeter] {
                        for block in visualizer.blocks(mode, (w, h), &COLORS) {
                            let (x, y, bw, bh, color) = block;
                            assert!(bw > 0 && bh > 0, "{mode:?} {block:?}");
                            assert!(x + bw <= w && y + bh <= h, "{mode:?} {block:?}");
                            assert!(color < 24, "{mode:?} {block:?}");
                        }
                    }
                }
            }
        }
        assert!(visualizer.blocks(Off, MAIN, &COLORS).is_empty());
    }

    #[test]
    fn the_spectrum_has_a_bar_for_each_band() {
        let mut visualizer = Visualizer::default();
        visualizer.follow(&loud(), 0.0);
        for ((w, h), width, first, last) in [(MAIN, 3, 17, 2), (MINI, 1, 17, 5)] {
            let blocks = visualizer.blocks(Spectrum, (w, h), &COLORS);
            let bars: Vec<_> = blocks.iter().filter(|b| b.4 > 1).collect();
            assert_eq!(bars.len(), SPECTRUM_BANDS * h as usize);
            // A column of the background between two of them.
            assert!(bars.iter().all(|b| b.2 == width && b.0 % (width + 1) == 0));
            assert_eq!((bars[0].1, bars[0].4), (h - 1, first));
            assert_eq!((bars[h as usize - 1].1, bars[h as usize - 1].4), (0, last));
        }
    }

    #[test]
    fn bars_rise_at_once_and_fall_slowly() {
        let mut visualizer = Visualizer::default();
        visualizer.follow(&loud(), 0.03);
        assert_eq!(visualizer.spectrum[0].height, 1.0);
        for _ in 0..5 {
            visualizer.follow(&Visuals::silence(), 0.03);
        }
        // Medium: half a second from top to bottom. The mark hangs.
        let bar = visualizer.spectrum[0];
        assert!((bar.height - 0.7).abs() < 0.01, "{bar:?}");
        assert!(bar.mark > 0.95, "{bar:?}");
        for _ in 0..35 {
            visualizer.follow(&Visuals::silence(), 0.03);
        }
        let bar = visualizer.spectrum[0];
        assert_eq!((bar.height, bar.mark), (0.0, 0.0));
    }

    #[test]
    fn the_oscilloscope_draws_an_unbroken_line() {
        let mut visualizer = Visualizer::default();
        visualizer.follow(&Visuals::silence(), 0.0);
        let line: Vec<_> = visualizer
            .blocks(Oscilloscope, MAIN, &COLORS)
            .into_iter()
            .filter(|b| b.4 > 1)
            .collect();
        assert_eq!(line, (0..76).map(|x| (x, 8, 1, 1, 18)).collect::<Vec<_>>());

        // A square wave: its edges are drawn.
        let mut heard = Visuals::silence();
        for (i, column) in heard.waveform.iter_mut().enumerate() {
            *column = if i / 38 % 2 == 0 {
                (0.5, 0.5)
            } else {
                (-0.5, -0.5)
            };
        }
        visualizer.follow(&heard, 0.0);
        let blocks = visualizer.blocks(Oscilloscope, MAIN, &COLORS);
        let rows = |x: u32| blocks.iter().filter(|b| b.4 > 1 && b.0 == x).count();
        assert_eq!((rows(18), rows(19), rows(20)), (1, 8, 1));
    }
}
