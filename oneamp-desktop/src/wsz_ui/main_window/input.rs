use super::spots::Spot;
use super::{Format, MainWindowAction, PlayState, WszMainWindow};
use crate::audio::Transport;
use crate::wsz_ui::components::{MenuKind, TitleScroller};
use crate::wsz_ui::cursor::HotArea;
use egui::{PointerButton, Pos2, Rect, Ui};

/// The band of the equalizer closest to what the spectrum shows at `across`
/// of its width.
fn nearest_eq_band(across: f32) -> usize {
    let shown = oneamp_core::visualization::spectrum_hz(across.clamp(0.0, 1.0));
    let away = |band: usize| (oneamp_core::EQ_FREQUENCIES[band] / shown).ln().abs();
    (0..oneamp_core::EQ_FREQUENCIES.len())
        .min_by(|a, b| away(*a).total_cmp(&away(*b)))
        .unwrap_or(0)
}

impl WszMainWindow {
    fn to_skin(&self, at: Pos2, offset: Pos2) -> Pos2 {
        ((at - offset) / self.renderer.get_scale()).to_pos2()
    }

    /// Where the pointer is, in skin pixels.
    fn pointer(&self, ui: &Ui, offset: Pos2) -> Option<Pos2> {
        let at = ui.input(|i| i.pointer.latest_pos())?;
        Some(self.to_skin(at, offset))
    }

    /// What can be clicked now, and where. A window with borders of the
    /// system has the buttons of the title bar there; in mini mode there is
    /// nothing but the title bar.
    pub(super) fn spots(&self) -> impl Iterator<Item = (Spot, Rect)> + use<> {
        let title_bar = self.custom_chrome || self.mini;
        Spot::shown(self.mini).filter(move |(spot, _)| title_bar || !spot.is_in_title_bar())
    }

    fn spot_at(&self, at: Pos2) -> Option<Spot> {
        // The right and lower edges belong to what follows.
        self.spots()
            .find(|(_, Rect { min, max })| {
                (min.x..max.x).contains(&at.x) && (min.y..max.y).contains(&at.y)
            })
            .map(|(spot, _)| spot)
    }

    /// The spot drawn as pressed.
    pub(super) fn held_spot(&self, ui: &Ui, offset: Pos2) -> Option<Spot> {
        let under = self.spot_at(self.pointer(ui, offset)?);
        self.pressed.filter(|pressed| under == Some(*pressed))
    }

    pub(super) fn handle_input(
        &mut self,
        ui: &Ui,
        offset: Pos2,
        actions: &mut Vec<MainWindowAction>,
    ) {
        self.move_window(ui, offset, actions);

        // One after the other, each where it happened: when the computer is
        // busy several come at once, and the pointer is somewhere else by
        // then.
        let buttons: Vec<(Pos2, PointerButton, bool)> = ui.input(|i| {
            let events = i.events.iter().filter_map(|event| match event {
                egui::Event::PointerButton {
                    pos,
                    button,
                    pressed,
                    ..
                } => Some((*pos, *button, *pressed)),
                _ => None,
            });
            events.collect()
        });
        for (at, button, pressed) in buttons {
            let at = self.to_skin(at, offset);
            match (button, pressed) {
                (_, true) => self.press(at, button),
                (PointerButton::Primary, false) => {
                    self.drag_sliders(at, actions);
                    if let Some(spot) = self.pressed.take()
                        && self.spot_at(at) == Some(spot)
                    {
                        actions.extend(self.click(ui, spot, at));
                    }
                    self.release_sliders(actions);
                }
                (PointerButton::Secondary, false) => {
                    let still = self.right_pressed.take();
                    if still.is_some_and(|from| from.distance(at) < 4.0) {
                        self.open_menu(at);
                    }
                }
                _ => {}
            }
        }

        let Some(at) = self.pointer(ui, offset) else {
            return;
        };
        self.drag_sliders(at, actions);
        // Let go outside of the window, or while the system moved it.
        if !ui.input(|i| i.pointer.primary_down()) {
            self.pressed = None;
            self.release_sliders(actions);
        }
        if self.position_slider.is_held() {
            let (to, total) = (self.position_slider.value(), self.clock.total);
            self.title_scroller.show_message(format!(
                "Seek to: {}/{} ({:.0}%)",
                crate::wsz_ui::fmt_hms(to * total),
                crate::wsz_ui::fmt_hms(total),
                to * 100.0
            ));
        }
        if Rect::from_min_size(Pos2::ZERO, self.size()).contains(at)
            && let Some(notches) = self.wheel.turned(ui.ctx())
        {
            actions.push(if self.can_seek() && self.position_slider.contains(at) {
                MainWindowAction::SeekBy(notches * 5.0)
            } else if !self.mini && self.balance_slider.contains(at) {
                MainWindowAction::StepBalance(notches * 10.0)
            } else {
                MainWindowAction::StepVolume(notches * 5.0)
            });
        }
    }

    fn press(&mut self, at: Pos2, button: PointerButton) {
        let menu_was_open = self.main_menu.dismiss();
        match button {
            PointerButton::Primary => {
                self.pressed = self
                    .spot_at(at)
                    .filter(|spot| !(menu_was_open && spot.opens_menu()));
                if self.can_seek() {
                    self.position_slider.take(at);
                }
                if !self.mini {
                    self.volume_slider.take(at);
                    self.balance_slider.take(at);
                }
            }
            PointerButton::Secondary => self.right_pressed = Some(at),
            _ => {}
        }
    }

    fn open_menu(&mut self, at: Pos2) {
        if Rect::from_min_size(Pos2::ZERO, self.size()).contains(at) {
            let kind = match self.spot_at(at) {
                Some(Spot::Visualizer | Spot::VisualizerMenu) => MenuKind::Visualizer,
                _ => MenuKind::Main,
            };
            self.main_menu.open(kind, at);
        }
    }

    /// The volume and the balance follow the thumb; the track only goes
    /// where it is let go.
    fn drag_sliders(&mut self, at: Pos2, actions: &mut Vec<MainWindowAction>) {
        self.position_slider.drag(at);
        if let Some(value) = self.volume_slider.drag(at) {
            let volume = value * oneamp_core::MAX_VOLUME;
            actions.push(MainWindowAction::SetVolume(volume));
        }
        if let Some(value) = self.balance_slider.drag(at) {
            actions.push(MainWindowAction::SetBalance(value * 2.0 - 1.0));
        }
    }

    fn release_sliders(&mut self, actions: &mut Vec<MainWindowAction>) {
        if let Some(value) = self.position_slider.release() {
            actions.push(MainWindowAction::Seek(value * self.clock.total));
        }
        self.volume_slider.release();
        self.balance_slider.release();
    }

    /// Move the window by whatever isn't a button or a slider, unless the
    /// system gave it a border to move it by. A double click on the title
    /// bar enters the mini mode or leaves it.
    ///
    /// `StartDrag` must be sent once: more would lock the pointer in a move
    /// that never ends.
    fn move_window(&self, ui: &Ui, offset: Pos2, actions: &mut Vec<MainWindowAction>) {
        let response = ui.interact(
            Rect::from_min_size(offset, self.size() * self.renderer.get_scale()),
            egui::Id::new("window_drag_area"),
            egui::Sense::click_and_drag(),
        );
        let origin = ui.input(|i| i.pointer.press_origin());
        let on_nothing =
            |at: Pos2| self.spot_at(at).is_none() && self.slider_at(at) == HotArea::Normal;
        if self.custom_chrome
            && response.drag_started_by(PointerButton::Primary)
            && origin.is_some_and(|at| on_nothing(self.to_skin(at, offset)))
        {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }
        let clicked = response.interact_pointer_pos();
        if response.double_clicked()
            && let Some(at) = clicked.map(|at| self.to_skin(at, offset))
            && at.y < 14.0
            && on_nothing(at)
        {
            actions.push(MainWindowAction::ToggleMini);
        }
    }

    fn click(&mut self, ui: &Ui, spot: Spot, at: Pos2) -> Option<MainWindowAction> {
        use MainWindowAction as A;
        // Menus open next to what opens them.
        let place = self.spots().find(|(other, _)| *other == spot)?.1;
        let Rect { min, max } = place;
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
                let across = (at.x - min.x) / place.width();
                return Some(A::OpenEqualizerAtBand(nearest_eq_band(across)));
            }
            Spot::Visualizer => self.visualizer_mode = self.visualizer_mode.next(),
            Spot::Mini => return Some(A::ToggleMini),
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
        for (spot, place) in self.spots() {
            tip(place, spot.tip(self.mini));
        }
        if self.can_seek() {
            tip(self.position_slider.rect(), "Seek (mouse wheel: ±5 s)");
        }
        if self.mini {
            // There is no room for the title: it shows over the name of the
            // player.
            let title = self.title_scroller.text();
            if !title.is_empty() {
                let name = Rect::from_min_max(Pos2::new(16.0, 0.0), Pos2::new(77.0, 14.0));
                tip(name, title);
            }
            return;
        }
        tip(self.volume_slider.rect(), "Volume (mouse wheel: ±5%)");
        tip(self.balance_slider.rect(), "Balance (mouse wheel: ±10%)");
        let format = self.format.as_ref().map(Format::describe);
        if let Some(format) = format.filter(|text| !text.is_empty()) {
            let displays = Rect::from_min_max(Pos2::new(109.0, 41.0), Pos2::new(268.0, 53.0));
            tip(displays, &format);
        }
    }

    /// The slider at this place, or `Normal`.
    fn slider_at(&self, at: Pos2) -> HotArea {
        if self.can_seek() && self.position_slider.contains(at) {
            HotArea::PosBar
        } else if !self.mini && self.volume_slider.contains(at) {
            HotArea::VolBar
        } else if !self.mini && self.balance_slider.contains(at) {
            HotArea::VolBal
        } else {
            HotArea::Normal
        }
    }

    /// The cursor of the skin for this place, in skin pixels.
    pub fn hot_area(&self, at: Pos2) -> HotArea {
        let slider = self.slider_at(at);
        match self.spot_at(at) {
            Some(Spot::Close) if self.mini => HotArea::MiniClose,
            Some(Spot::Minimize) if self.mini => HotArea::MiniMin,
            Some(Spot::Mini) if self.mini => HotArea::MiniWinBut,
            _ if self.mini && slider == HotArea::PosBar => HotArea::MiniPosBar,
            _ if self.mini => HotArea::MiniNormal,
            Some(Spot::Menu | Spot::Options) => HotArea::MainMenu,
            Some(Spot::Minimize) => HotArea::Min,
            Some(Spot::Mini) => HotArea::WinBut,
            Some(Spot::Close) => HotArea::Close,
            None if at.y < 14.0 => HotArea::TitleBar,
            None if TitleScroller::display().contains(at) => HotArea::SongName,
            _ => slider,
        }
    }

    /// Whether there is a track with a known length: a radio station has
    /// none, and shows no seek bar.
    pub(super) fn can_seek(&self) -> bool {
        self.play_state != PlayState::Stopped && self.clock.total > 0.0
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_click_on_the_spectrum_finds_the_band_under_it() {
        let bands: Vec<usize> = (0..=9)
            .map(|x| super::nearest_eq_band(x as f32 / 9.0))
            .collect();
        assert_eq!(bands, [0, 1, 2, 3, 4, 5, 6, 7, 8, 9]);
    }
}
