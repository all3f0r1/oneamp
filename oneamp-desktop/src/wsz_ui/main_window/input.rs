use super::spots::Spot;
use super::{Format, MainWindowAction, PlayState, WszMainWindow};
use crate::audio::Transport;
use crate::wsz_ui::components::MenuKind;
use egui::{Pos2, Rect, Ui, Vec2};

/// Map a 0..1 horizontal position across the spectrum strip to the
/// closest of the 10 EQ band indices. The strip is shown on a
/// log-frequency scale spanning ≈21 Hz → ≈21 kHz (FFT bin range with
/// the 0.95 × Nyquist cap); we mirror that here so a click halfway
/// across the strip lands on the band sitting at the geometric mean
/// of the range.
fn nearest_eq_band(frac: f32) -> usize {
    // Same band centres the engine uses; duplicated to avoid pulling
    // the whole oneamp_core::equalizer_presets module just for the
    // constant. Keep this in sync with EQ_FREQUENCIES.
    const EQ_HZ: [f32; 10] = [
        31.5, 63.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0,
    ];
    let f_lo = 21.0_f32.ln();
    let f_hi = 21_000.0_f32.ln();
    let target_ln = f_lo + frac.clamp(0.0, 1.0) * (f_hi - f_lo);
    let mut best = 0usize;
    let mut best_dist = f32::INFINITY;
    for (i, &hz) in EQ_HZ.iter().enumerate() {
        let d = (hz.ln() - target_ln).abs();
        if d < best_dist {
            best_dist = d;
            best = i;
        }
    }
    best
}

impl WszMainWindow {
    /// Where the pointer is, in skin pixels.
    fn pointer(&self, ui: &Ui, offset: Pos2) -> Option<Pos2> {
        let at = ui.input(|i| i.pointer.latest_pos())?;
        Some(((at - offset) / self.renderer.get_scale()).to_pos2())
    }

    fn spot_at(&self, at: Pos2) -> Option<Spot> {
        Spot::ALL.into_iter().find(|spot| {
            // The right and lower edges belong to what follows.
            let Rect { min, max } = spot.rect();
            let inside = (min.x..max.x).contains(&at.x) && (min.y..max.y).contains(&at.y);
            inside && (self.custom_chrome || !spot.is_in_title_bar())
        })
    }

    /// The spot drawn as pressed.
    pub(super) fn held_spot(&self, ui: &Ui, offset: Pos2) -> Option<Spot> {
        let under = self.spot_at(self.pointer(ui, offset)?);
        self.pressed.filter(|pressed| under == Some(*pressed))
    }

    pub(super) fn handle_input(&mut self, ui: &Ui, offset: Pos2) -> Option<MainWindowAction> {
        let at = self.pointer(ui, offset)?;
        let mut action = None;

        // Pressed and let go can come in the same frame.
        let (any_press, press, release, down, right_click) = ui.input(|i| {
            let p = &i.pointer;
            (
                p.any_pressed(),
                p.primary_pressed(),
                p.primary_released(),
                p.primary_down(),
                p.secondary_clicked(),
            )
        });
        let menu_was_open = any_press && self.main_menu.dismiss();
        if press {
            self.pressed = self.spot_at(at);
            if menu_was_open && self.pressed.is_some_and(Spot::opens_menu) {
                self.pressed = None;
            }
            if self.can_seek() {
                self.position_slider.take(at);
            }
            self.volume_slider.take(at);
            self.balance_slider.take(at);
        }

        // The track goes on until the thumb is let go: one seek, not one per
        // frame.
        self.position_slider.drag(at);
        if self.position_slider.is_held() {
            let (to, total) = (self.position_slider.value(), self.clock.total);
            self.title_scroller.show_message(format!(
                "Seek to: {}/{} ({:.0}%)",
                crate::wsz_ui::fmt_hms(to * total),
                crate::wsz_ui::fmt_hms(total),
                to * 100.0
            ));
        }
        if let Some(value) = self.volume_slider.drag(at) {
            let volume = value * oneamp_core::MAX_VOLUME;
            action = Some(MainWindowAction::SetVolume(volume));
        }
        if let Some(value) = self.balance_slider.drag(at) {
            action = Some(MainWindowAction::SetBalance(value * 2.0 - 1.0));
        }

        // Before letting go of anything: neither starts on a button.
        if self.move_window(ui, offset, at) {
            action = Some(MainWindowAction::ToggleShade);
        }

        if release
            && let Some(spot) = self.pressed
            && self.spot_at(at) == Some(spot)
        {
            action = self.click(ui, spot, at);
        }
        if !down {
            self.pressed = None;
            if let Some(value) = self.position_slider.release() {
                action = Some(MainWindowAction::Seek(value * self.clock.total));
            }
            self.volume_slider.release();
            self.balance_slider.release();
        }

        let window = Rect::from_min_size(Pos2::ZERO, Vec2::new(275.0, 116.0));
        if !window.contains(at) {
            return action;
        }
        if right_click {
            let kind = match self.spot_at(at) {
                Some(Spot::Visualizer | Spot::VisualizerMenu) => MenuKind::Visualizer,
                _ => MenuKind::Main,
            };
            self.main_menu.open(kind, at);
        }
        if let Some(notches) = self.wheel.turned(ui.ctx()) {
            action = Some(if self.can_seek() && self.position_slider.contains(at) {
                MainWindowAction::SeekBy(notches * 5.0)
            } else if self.balance_slider.contains(at) {
                MainWindowAction::StepBalance(notches * 10.0)
            } else {
                MainWindowAction::StepVolume(notches * 5.0)
            });
        }
        action
    }

    /// Move the window by whatever isn't a button or a slider, unless the
    /// system gave it a border to move it by. True for a double click on the
    /// title bar.
    ///
    /// `StartDrag` must be sent once: more would lock the pointer in a move
    /// that never ends.
    fn move_window(&self, ui: &Ui, offset: Pos2, at: Pos2) -> bool {
        if !self.custom_chrome {
            return false;
        }
        let size = Vec2::new(275.0, 116.0) * self.renderer.get_scale();
        let response = ui.interact(
            Rect::from_min_size(offset, size),
            egui::Id::new("window_drag_area"),
            egui::Sense::click_and_drag(),
        );
        let sliders = [
            &self.position_slider,
            &self.volume_slider,
            &self.balance_slider,
        ];
        if self.pressed.is_some() || sliders.iter().any(|slider| slider.is_held()) {
            return false;
        }
        if response.drag_started_by(egui::PointerButton::Primary) {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }
        response.double_clicked() && at.y < 14.0
    }

    fn click(&mut self, ui: &Ui, spot: Spot, at: Pos2) -> Option<MainWindowAction> {
        use MainWindowAction as A;
        // Menus open next to what opens them.
        let Rect { min, max } = spot.rect();
        match spot {
            Spot::Menu => self
                .main_menu
                .open(MenuKind::Main, Pos2::new(min.x, max.y + 1.0)),
            Spot::Options => self.main_menu.open(MenuKind::Main, Pos2::new(max.x, min.y)),
            Spot::VisualizerMenu => self
                .main_menu
                .open(MenuKind::Visualizer, Pos2::new(max.x, min.y)),
            Spot::Minimize => ui
                .ctx()
                .send_viewport_cmd(egui::ViewportCommand::Minimized(true)),
            Spot::Close => ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close),
            Spot::Time => self.clock.show_remaining = !self.clock.show_remaining,
            Spot::Visualizer if ui.input(|i| i.modifiers.shift) => {
                let across = (at.x - min.x) / spot.rect().width();
                return Some(A::OpenEqualizerAtBand(nearest_eq_band(across)));
            }
            Spot::Visualizer => self.visualizer_mode = self.visualizer_mode.next(),
            Spot::Mini => return Some(A::ToggleShade),
            Spot::OnTop => return Some(A::ToggleAlwaysOnTop),
            Spot::DoubleSize => return Some(A::ToggleDoubleSize),
            Spot::Previous => return Some(A::Transport(Transport::Previous)),
            Spot::Play => return Some(A::Transport(Transport::Play)),
            Spot::Pause => return Some(A::Transport(Transport::Pause)),
            Spot::Stop => return Some(A::Transport(Transport::Stop)),
            Spot::Next => return Some(A::Transport(Transport::Next)),
            Spot::Eject => return Some(A::OpenFile),
            Spot::Shuffle => return Some(A::ToggleShuffle),
            Spot::Repeat => return Some(A::CycleRepeat),
            Spot::Equalizer => return Some(A::ToggleEqualizer),
            Spot::Playlist => return Some(A::TogglePlaylist),
            Spot::About => return Some(A::ShowAbout),
        }
        None
    }

    /// Whether what this spot switches is on.
    pub(super) fn is_on(&self, spot: Spot) -> bool {
        let Some(now) = &self.menu_context else {
            return false;
        };
        match spot {
            Spot::OnTop => now.always_on_top,
            Spot::DoubleSize => now.double_size,
            Spot::Shuffle => now.shuffle,
            Spot::Repeat => now.repeat != oneamp_core::RepeatMode::Off,
            Spot::Equalizer => now.eq_visible,
            Spot::Playlist => now.playlist_visible,
            _ => false,
        }
    }

    /// Hover hints for every clickable area (see `wsz_ui::tip`).
    pub(super) fn render_tips(&self, ui: &Ui, offset: Pos2) {
        let scale = self.renderer.get_scale();
        let tip = |place: Rect, text: &str| {
            let rect =
                Rect::from_min_size(offset + place.min.to_vec2() * scale, place.size() * scale);
            crate::wsz_ui::tip(ui, rect, text);
        };
        for spot in Spot::ALL {
            if self.custom_chrome || !spot.is_in_title_bar() {
                tip(spot.rect(), spot.tip());
            }
        }
        tip(self.volume_slider.rect(), "Volume (mouse wheel: ±5%)");
        tip(self.balance_slider.rect(), "Balance (mouse wheel: ±10%)");
        if self.can_seek() {
            tip(self.position_slider.rect(), "Seek (mouse wheel: ±5 s)");
        }
        let format = self.format.as_ref().map(Format::describe);
        if let Some(format) = format.filter(|text| !text.is_empty()) {
            let displays = Rect::from_min_max(Pos2::new(109.0, 41.0), Pos2::new(268.0, 53.0));
            tip(displays, &format);
        }
    }

    /// Whether there is a track with a known length: a radio station has
    /// none, and shows no seek bar.
    pub(super) fn can_seek(&self) -> bool {
        self.play_state != PlayState::Stopped && self.clock.total > 0.0
    }
}
