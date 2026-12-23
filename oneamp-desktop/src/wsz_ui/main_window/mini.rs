//! How the main window is drawn in mini mode: a strip of `titlebar.bmp`,
//! with small displays in it.

use super::{PlayState, WszMainWindow};
use crate::wsz_ui::components::bitmap_font;
use egui::{Pos2, Ui};
use oneamp_core::wsz::skin::SkinComponent as Sheet;
use std::time::Instant;

impl WszMainWindow {
    pub(super) fn paint_mini(&mut self, ui: &mut Ui, offset: Pos2) {
        let strip = if self.soft_focused { 29 } else { 42 };
        self.draw(
            ui,
            offset,
            Sheet::TitleBar,
            &[((27, strip, 275, 14), (0, 0))],
        );
        self.paint_visualizer(ui, offset, (79, 5), (38, 5));
        self.paint_mini_time(ui, offset);
        if self.can_seek() {
            let slider = &self.position_slider;
            // The thumb leans to the side it is on.
            let thumb = 17 + (slider.value() * 3.0).min(2.0) as u32 * 3;
            let parts = [
                ((0, 36, 17, 7), (slider.x, slider.y)),
                ((thumb, 36, 3, 7), (slider.thumb_x(), slider.y)),
            ];
            self.draw(ui, offset, Sheet::TitleBar, &parts);
        }
    }

    /// The time in small letters, or for a moment what was just set.
    fn paint_mini_time(&mut self, ui: &Ui, offset: Pos2) {
        self.notice.take_if(|(_, until)| *until <= Instant::now());
        let (minus, first, second) = (127, 133, 138);
        let mut letters: Vec<(char, u32)> = Vec::new();
        if let Some((notice, _)) = &self.notice {
            letters.extend(notice.chars().zip((second - 5..).step_by(5)));
        } else if self.play_state != PlayState::Stopped {
            let mut clock = self.clock;
            if self.position_slider.is_held() {
                clock.current = self.position_slider.value() * clock.total;
            }
            let time = clock.reading();
            let digit = |n: u32| char::from_digit(n % 10, 10).unwrap_or('0');
            // The strip of some skins has the colon already, at the same
            // place.
            letters.extend([
                (':', 143),
                (digit(time.minutes / 10), first),
                (digit(time.minutes), second),
                (digit(time.seconds / 10), 147),
                (digit(time.seconds), 152),
            ]);
            if time.minutes >= 100 {
                letters.push((digit(time.minutes / 100), first - 5));
            } else if time.minus {
                letters.push(('-', minus));
            }
        }
        for (letter, x) in letters {
            let at = self.renderer.skin_to_screen(x, 4, offset);
            bitmap_font::draw(&mut self.renderer, ui, letter.encode_utf8(&mut [0; 4]), at);
        }
    }
}
