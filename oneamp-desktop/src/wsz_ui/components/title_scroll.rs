//! The title display: the current track, scrolling when it is too long,
//! and for a moment what a control was just set to.

use super::super::renderer::WszRenderer;
use super::bitmap_font::Line;
use egui::{Pos2, Rect, Ui, vec2};
use std::time::{Duration, Instant};

/// Between the end of the title and its beginning, which follows.
const SEPARATOR: &str = " *** ";
/// Upper left corner of the text, and the room it has.
const POSITION: (u32, u32) = (111, 27);
const WIDTH: f32 = 154.0;
/// Upper and lower edge of the display, for letters taller than the skin's.
const DISPLAY: (u32, u32) = (24, 36);
/// Skin pixels per second.
const SPEED: f32 = 20.0;
/// Seconds the beginning of a new title stays in place.
const HOLD: f32 = 2.0;
const MESSAGE: Duration = Duration::from_millis(1200);

pub struct TitleScroller {
    text: String,
    message: Option<(String, Instant)>,
    /// Skin pixels gone by; negative as long as the title is held.
    scrolled: f32,
    updated: Instant,
}

impl TitleScroller {
    pub fn new() -> Self {
        Self {
            text: String::new(),
            message: None,
            scrolled: 0.0,
            updated: Instant::now(),
        }
    }

    pub fn set_text(&mut self, text: String) {
        if self.text != text {
            self.text = text;
            self.scrolled = -HOLD * SPEED;
            self.message = None;
        }
    }

    /// Where it is in the main window, in skin pixels.
    pub fn display() -> Rect {
        let (left, (top, bottom)) = (POSITION.0 as f32, DISPLAY);
        Rect::from_x_y_ranges(left..=left + WIDTH, top as f32..=bottom as f32)
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// Show `message` in place of the title for a moment.
    pub fn show_message(&mut self, message: String) {
        self.message = Some((message, Instant::now() + MESSAGE));
    }

    pub fn render(&mut self, renderer: &mut WszRenderer, ui: &mut Ui, offset: Pos2) {
        let now = Instant::now();
        let elapsed = (now - std::mem::replace(&mut self.updated, now)).as_secs_f32();
        self.message.take_if(|(_, until)| *until <= now);

        let scale = renderer.get_scale();
        let corner = |x: f32, y: u32| offset + vec2(x * scale, y as f32 * scale);
        let (x, y) = (POSITION.0 as f32, POSITION.1);
        let display = Self::display() * scale;
        let display = display.translate(offset.to_vec2());
        ui.scope(|ui| {
            ui.set_clip_rect(display.intersect(ui.clip_rect()));
            let text = self.message.as_ref().map_or(&self.text, |(m, _)| m);
            let line = Line::new(renderer, ui, text);
            if self.message.is_some() || line.width(scale) <= WIDTH {
                line.draw(renderer, ui, corner(x, y));
                return;
            }
            let line = Line::new(renderer, ui, &format!("{text}{SEPARATOR}"));
            let width = line.width(scale);
            self.scrolled = (self.scrolled + elapsed * SPEED) % width;
            let mut at = x - self.scrolled.max(0.0);
            while at < x + WIDTH {
                // On whole pixels of the screen, for the letters to keep
                // their shape.
                let mut start = corner(at, y);
                start.x = ui.painter().round_to_pixel(start.x);
                line.draw(renderer, ui, start);
                at += width;
            }
        });
    }
}
