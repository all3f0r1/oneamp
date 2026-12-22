//! How the main window is drawn: parts of the sheets of the skin, each at
//! its place.

use super::spots::Spot;
use super::{PlayState, WszMainWindow};
use crate::wsz_ui::components::{Slider, bitmap_font};
use crate::wsz_ui::renderer::Part;
use egui::{Pos2, Rect, Ui};
use oneamp_core::wsz::skin::SkinComponent as Sheet;

impl WszMainWindow {
    /// `no_audio`: there is nothing to play with.
    pub(super) fn paint(&mut self, ui: &mut Ui, offset: Pos2, no_audio: bool) {
        if self.mini {
            self.paint_mini(ui, offset);
        } else {
            self.paint_full(ui, offset, no_audio);
        }
        self.paint_spots(ui, offset);
    }

    fn paint_full(&mut self, ui: &mut Ui, offset: Pos2, no_audio: bool) {
        self.draw(ui, offset, Sheet::Main, &[((0, 0, 275, 116), (0, 0))]);
        if self.custom_chrome {
            // Bright while the window has the focus, and another pair of
            // strips when there is no audio.
            let strip = match (no_audio, self.soft_focused) {
                (false, true) => 0,
                (false, false) => 15,
                (true, true) => 57,
                (true, false) => 72,
            };
            self.draw(
                ui,
                offset,
                Sheet::TitleBar,
                &[((27, strip, 275, 14), (0, 0))],
            );
        }
        self.draw(ui, offset, Sheet::TitleBar, &[((304, 0, 8, 43), (10, 22))]);
        self.paint_visualizer(ui, offset, (24, 43), (76, 16));
        self.paint_play_state(ui, offset);
        self.paint_format(ui, offset);
        if self.play_state != PlayState::Stopped {
            self.paint_time(ui, offset);
        }
        self.title_scroller.render(&mut self.renderer, ui, offset);
        self.paint_sliders(ui, offset);
    }

    pub(super) fn draw(
        &mut self,
        ui: &Ui,
        offset: Pos2,
        sheet: Sheet,
        parts: &[(Part, (u32, u32))],
    ) {
        self.renderer.draw(ui, offset, &sheet, parts);
    }

    /// Nothing while stopped: the background shows through.
    pub(super) fn paint_visualizer(
        &self,
        ui: &Ui,
        offset: Pos2,
        (x, y): (u32, u32),
        size: (u32, u32),
    ) {
        if self.play_state == PlayState::Stopped {
            return;
        }
        self.visualizer.paint(
            ui,
            self.visualizer_mode,
            self.renderer.skin_to_screen(x, y, offset),
            size,
            self.renderer.get_scale(),
            &self.renderer.get_skin().vis_colors,
        );
    }

    /// `playpaus.bmp`: play, pause and stop (9×9 each), and from the 36th
    /// pixel on a pair of lamps (3×9), green when the sound goes on and red
    /// while it waits for data.
    fn paint_play_state(&mut self, ui: &mut Ui, offset: Pos2) {
        let (sign, lamps) = match self.play_state {
            PlayState::Playing => (0, Some(36)),
            PlayState::Buffering => (0, Some(39)),
            PlayState::Paused => (9, None),
            PlayState::Stopped => (18, None),
        };
        let mut parts = vec![((sign, 0, 9, 9), (26, 28))];
        parts.extend(lamps.map(|x| ((x, 0, 3, 9), (24, 28))));
        self.draw(ui, offset, Sheet::PlayPaus, &parts);
    }

    /// The figures of `nums_ex.bmp`, or of `numbers.bmp` in older skins, on
    /// both sides of the colon of the background.
    fn paint_time(&mut self, ui: &mut Ui, offset: Pos2) {
        let time = self.clock.reading();
        let extended = self
            .renderer
            .get_skin()
            .get_bitmap(&Sheet::NumsEx)
            .is_some();
        let figure = |n: u32, x: u32| ((n % 10 * 9, 0, 9, 13), (x, 26));
        let mut parts = vec![
            figure(time.minutes / 10, 48),
            figure(time.minutes, 60),
            figure(time.seconds / 10, 78),
            figure(time.seconds, 90),
        ];
        if time.minutes >= 100 {
            parts.push(figure(time.minutes / 100, 36));
        } else if time.minus {
            // The older sheet has none: it takes the middle of the `2`.
            parts.push(if extended {
                ((99, 0, 9, 13), (38, 26))
            } else {
                ((20, 6, 5, 1), (40, 32))
            });
        }
        let sheet = if extended {
            Sheet::NumsEx
        } else {
            Sheet::Numbers
        };
        self.draw(ui, offset, sheet, &parts);
    }

    /// Bitrate, sample rate, and `monoster.bmp`: stereo (29×12) and mono
    /// (27×12), lit above and dark below.
    fn paint_format(&mut self, ui: &mut Ui, offset: Pos2) {
        let format = self.format.unwrap_or_default();
        for (value, width, x) in [(format.kbps, 3, 111), (format.hertz / 1000, 2, 156)] {
            if value > 0 {
                let at = self.renderer.skin_to_screen(x, 43, offset);
                bitmap_font::draw(&mut self.renderer, ui, &fit(value, width), at);
            }
        }
        let row = |lit: bool| if lit { 0 } else { 12 };
        let (stereo, mono) = (format.channels > 1, format.channels == 1);
        self.draw(
            ui,
            offset,
            Sheet::MonoSter,
            &[
                ((0, row(stereo), 29, 12), (239, 41)),
                ((29, row(mono), 27, 12), (212, 41)),
            ],
        );
    }

    fn paint_sliders(&mut self, ui: &mut Ui, offset: Pos2) {
        // `posbar.bmp`: the rail (248×10), then the thumb (29×10) at rest and
        // held.
        if self.can_seek() {
            let slider = &self.position_slider;
            let thumb = if slider.is_held() { 278 } else { 248 };
            let parts = [
                ((0, 0, 248, 10), (slider.x, slider.y)),
                ((thumb, 0, 29, 10), (slider.thumb_x(), slider.y)),
            ];
            self.draw(ui, offset, Sheet::PosBar, &parts);
        }
        // `volume.bmp`: 28 rails (68×13, one every 15 lines), from silence to
        // the loudest, then the thumb (14×11) held and at rest.
        let thumb = |slider: &Slider| {
            let x = if slider.is_held() { 0 } else { 15 };
            ((x, 422, 14, 11), (slider.thumb_x(), slider.y + 1))
        };
        let slider = &self.volume_slider;
        let rail = (slider.value() * 27.0).round() as u32;
        let parts = [
            ((0, rail * 15, 68, 13), (slider.x, slider.y)),
            thumb(slider),
        ];
        self.draw(ui, offset, Sheet::Volume, &parts);
        // `balance.bmp`: as `volume.bmp`, from the centre to either side; its
        // rails are the 38 pixels from the tenth on.
        let slider = &self.balance_slider;
        let rail = ((slider.value() * 2.0 - 1.0).abs() * 27.0).round() as u32;
        let parts = [
            ((9, rail * 15, 38, 13), (slider.x, slider.y)),
            thumb(slider),
        ];
        self.draw(ui, offset, Sheet::Balance, &parts);
    }

    fn paint_spots(&mut self, ui: &mut Ui, offset: Pos2) {
        let held = self.held_spot(ui, offset);
        let shown: Vec<(Spot, Rect)> = self.spots().collect();
        for (spot, place) in shown {
            let sprite = spot.sprite(self.mini, held == Some(spot), self.is_on(spot));
            if let Some((sheet, part)) = sprite {
                let corner = (place.min.x as u32, place.min.y as u32);
                self.draw(ui, offset, sheet, &[(part, corner)]);
            }
        }
    }
}

/// `value` on the right of a display of `width` figures. When there are too
/// few of them, it is given in hundreds: `14H` for 1411.
fn fit(value: u32, width: usize) -> String {
    let mut text = value.to_string();
    if text.len() > width {
        text = format!("{}H", value / 100);
    }
    format!("{text:>width$}")
}

#[cfg(test)]
mod tests {
    #[test]
    fn small_displays_never_lie() {
        assert_eq!(super::fit(320, 3), "320");
        assert_eq!(super::fit(64, 3), " 64");
        assert_eq!(super::fit(1411, 3), "14H");
        assert_eq!(super::fit(192, 2), "1H");
        assert_eq!(super::fit(8, 2), " 8");
    }
}
