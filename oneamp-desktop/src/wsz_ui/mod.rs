pub mod components;
pub mod cursor;
pub mod equalizer_window;
pub mod main_window;
pub mod playlist_window;
pub mod renderer;
pub mod shade_window;
pub mod skin_theme;
pub mod texture_cache;

pub use equalizer_window::EqualizerWindow;
pub use main_window::WszMainWindow;
pub use playlist_window::PlaylistWindow;
pub use shade_window::ShadeWindow;

/// Hover hint for a skinned control: the sprites only say "EJECT", "CROP",
/// "O A I D V", so each window registers one per clickable area.
/// `Sense::hover()` and registered after the window's widgets, so it shows
/// over them without taking clicks. Delay handled here: egui's
/// `on_hover_text` never opened in these windows.
pub(crate) fn tip(ui: &egui::Ui, rect: egui::Rect, text: &str) {
    // Position in the id: two areas may share a text (logo and `O`).
    let id = ui
        .id()
        .with(("tip", text, rect.min.x as i32, rect.min.y as i32));
    let r = ui.interact(rect, id, egui::Sense::hover());
    if !r.hovered() {
        return;
    }
    let (still, since_click, down, now, turned) = ui.ctx().input(|i| {
        (
            i.pointer.time_since_last_movement(),
            i.pointer.time_since_last_click(),
            i.pointer.any_down(),
            i.time,
            i.raw_scroll_delta != egui::Vec2::ZERO,
        )
    });
    let wheel = egui::Id::new("wheel last turned");
    let since_wheel = ui.ctx().data_mut(|d| {
        let last = d.get_temp_mut_or(wheel, f64::NEG_INFINITY);
        if turned {
            *last = now;
        }
        (now - *last) as f32
    });
    // Hidden while pressing, and after a click or a turn of the wheel until
    // the pointer moves: what it changed is shown next to it.
    if down || since_click.min(since_wheel) < still {
        return;
    }
    let delay = ui.style().interaction.tooltip_delay;
    if still < delay {
        ui.ctx().request_repaint_after_secs(delay - still);
        return;
    }
    egui::show_tooltip_at_pointer(ui.ctx(), ui.layer_id(), r.id, |ui| {
        ui.label(text);
    });
}

/// The mouse wheel in whole notches. A touchpad gives fractions of them,
/// which add up.
#[derive(Default)]
pub(crate) struct Wheel(f32);

impl Wheel {
    /// Notches turned since the last frame, upwards positive.
    pub fn turned(&mut self, ctx: &egui::Context) -> Option<f32> {
        let notch = ctx.options(|o| o.line_scroll_speed);
        self.add(ctx.input(|i| i.raw_scroll_delta.y) / notch)
    }

    fn add(&mut self, notches: f32) -> Option<f32> {
        // The other way: at once, not after making up for the rest.
        if notches * self.0 < 0.0 {
            self.0 = 0.0;
        }
        self.0 += notches;
        let whole = self.0.trunc();
        self.0 -= whole;
        (whole != 0.0).then_some(whole)
    }
}

/// `3:05`, or `1:02:05` from an hour on.
pub(crate) fn fmt_hms(secs: f32) -> String {
    let s = secs.max(0.0) as u32;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_touchpad_turns_the_wheel_too() {
        let mut wheel = super::Wheel::default();
        assert_eq!(wheel.add(1.0), Some(1.0));
        assert_eq!(wheel.add(-3.0), Some(-3.0));
        assert_eq!(wheel.add(0.0), None);
        let small: Vec<_> = (0..8).filter_map(|_| wheel.add(0.25)).collect();
        assert_eq!(small, [1.0, 1.0]);
        assert_eq!((wheel.add(0.75), wheel.add(-1.0)), (None, Some(-1.0)));
    }

    #[test]
    fn times_have_hours_only_when_needed() {
        assert_eq!(super::fmt_hms(0.0), "0:00");
        assert_eq!(super::fmt_hms(125.9), "2:05");
        assert_eq!(super::fmt_hms(3725.0), "1:02:05");
    }
}
