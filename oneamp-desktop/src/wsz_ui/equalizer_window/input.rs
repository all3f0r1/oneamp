use super::parts::{EqSlider, Spot};
use super::{EqualizerAction as E, EqualizerView, EqualizerWindow};
use crate::wsz_ui::cursor::HotArea;
use crate::wsz_ui::main_window::MainWindowAction;
use egui::{PointerButton, Pos2, Rect, Ui};
use std::time::{Duration, Instant};

/// Two presses within this many seconds are a double click.
const DOUBLE_CLICK: f64 = 0.35;
/// How long to say where the wheel put a slider.
const STEPPED: Duration = Duration::from_millis(1200);

impl EqualizerWindow {
    fn to_skin(&self, at: Pos2, offset: Pos2) -> Pos2 {
        ((at - offset) / self.renderer.get_scale()).to_pos2()
    }

    /// Where the pointer is, in skin pixels.
    pub(super) fn pointer(&self, ui: &Ui, offset: Pos2) -> Option<Pos2> {
        let at = ui.input(|i| i.pointer.latest_pos())?;
        Some(self.to_skin(at, offset))
    }

    /// The button drawn as pressed: that of the menu as long as it is open.
    pub(super) fn held_spot(&self, ui: &Ui, offset: Pos2) -> Option<Spot> {
        if self.menu.is_open() {
            return Some(Spot::Presets);
        }
        let under = Spot::at(self.pointer(ui, offset)?);
        self.pressed.filter(|pressed| under == Some(*pressed))
    }

    pub(super) fn handle_input(
        &mut self,
        ui: &Ui,
        offset: Pos2,
        view: &EqualizerView,
        actions: &mut Vec<MainWindowAction>,
    ) {
        let inside = |at| Rect::from_min_size(Pos2::ZERO, Self::SIZE).contains(at);
        for (at, button, pressed) in crate::wsz_ui::mouse_buttons(ui) {
            let at = self.to_skin(at, offset);
            match (button, pressed) {
                (PointerButton::Primary, true) => {
                    let menu_was_open = self.menu.dismiss();
                    self.pressed =
                        Spot::at(at).filter(|spot| !(menu_was_open && *spot == Spot::Presets));
                    let now = ui.input(|i| i.time);
                    actions.extend(self.press_slider(at, now, view));
                }
                (PointerButton::Primary, false) => {
                    actions.extend(self.drag(at, view));
                    self.held = None;
                    if let Some(spot) = self.pressed.take()
                        && Spot::at(at) == Some(spot)
                    {
                        actions.extend(self.click(spot, offset));
                    }
                }
                (PointerButton::Secondary, true) => {
                    self.menu.dismiss();
                    self.right_pressed = Some(at);
                }
                (PointerButton::Secondary, false) => {
                    let from = self.right_pressed.take();
                    if from.is_some_and(|from| from.distance(at) < 4.0) && inside(at) {
                        self.open_menu(at, offset);
                    }
                }
                _ => {}
            }
        }

        let Some(at) = self.pointer(ui, offset) else {
            return;
        };
        actions.extend(self.drag(at, view));
        // Let go outside of the window, or while the system moved it.
        if !ui.input(|i| i.pointer.primary_down()) {
            (self.pressed, self.held) = (None, None);
        }
        if inside(at)
            && let Some(notches) = self.wheel.turned(ui.ctx())
        {
            actions.push(if let Some(slider) = EqSlider::at(at) {
                self.stepped = Some((slider, Instant::now() + STEPPED));
                MainWindowAction::Equalizer(E::StepSlider(slider, notches))
            } else {
                MainWindowAction::StepVolume(notches * 5.0)
            });
        }
    }

    fn press_slider(
        &mut self,
        at: Pos2,
        now: f64,
        view: &EqualizerView,
    ) -> Option<MainWindowAction> {
        let before = self.last_press.take();
        let slider = EqSlider::at(at)?;
        if before.is_some_and(|(last, then)| last == slider && now - then < DOUBLE_CLICK) {
            return Some(MainWindowAction::Equalizer(E::ResetSlider(slider)));
        }
        self.last_press = Some((slider, now));
        self.held = Some((slider, slider.grip(slider.of(&view.curve), at)));
        None
    }

    fn drag(&self, at: Pos2, view: &EqualizerView) -> Option<MainWindowAction> {
        let (slider, grip) = self.held?;
        let (is, to) = (slider.of(&view.curve), slider.drag(grip, at));
        // One that is between two tenths stays there until it is moved.
        ((is - to).abs() > 0.05).then_some(MainWindowAction::Equalizer(E::SetSlider(slider, to)))
    }

    fn open_menu(&mut self, at: Pos2, offset: Pos2) {
        let at = at.to_vec2() * self.renderer.get_scale();
        self.menu.open(offset + at);
    }

    fn click(&mut self, spot: Spot, offset: Pos2) -> Option<MainWindowAction> {
        Some(MainWindowAction::Equalizer(match spot {
            Spot::Close => return Some(MainWindowAction::ToggleEqualizer),
            Spot::Presets => {
                self.open_menu(spot.rect().left_bottom(), offset);
                return None;
            }
            Spot::Enabled => E::ToggleEnabled,
            Spot::Auto => E::ToggleAuto,
            Spot::Highest => E::SetAllBands(oneamp_core::EQ_MAX_DB),
            Spot::Flat => E::SetAllBands(0.0),
            Spot::Lowest => E::SetAllBands(-oneamp_core::EQ_MAX_DB),
        }))
    }

    /// Hover hints; and where a slider is, as long as it is moved.
    pub(super) fn render_tips(&self, ui: &Ui, offset: Pos2, view: &EqualizerView) {
        let scale = self.renderer.get_scale();
        let tip = |place: Rect, text: &str| {
            let rect =
                Rect::from_min_size(offset + place.min.to_vec2() * scale, place.size() * scale);
            crate::wsz_ui::tip(ui, rect, text);
        };
        for spot in Spot::all() {
            tip(spot.rect(), spot.tip());
        }
        let under = self.pointer(ui, offset).and_then(EqSlider::at);
        let stepped = self
            .stepped
            .filter(|(slider, until)| Instant::now() < *until && under == Some(*slider));
        let moved = self.held.map(|(slider, _)| slider);
        if let Some(slider) = moved.or(stepped.map(|(slider, _)| slider)) {
            let id = egui::Id::new("moved slider");
            egui::show_tooltip_at_pointer(ui.ctx(), ui.layer_id(), id, |ui| {
                ui.add(egui::Label::new(describe(slider, view)).extend());
            });
            return;
        }
        if let Some(slider) = under {
            let reset = match slider {
                EqSlider::Band(_) => "0 dB".to_owned(),
                EqSlider::Preamp => {
                    let safe = view.curve.safe_preamp_db();
                    format!("{safe:+.1} dB, as low as the curve needs")
                }
            };
            let text = format!("{}\nDouble click: {reset}", describe(slider, view));
            tip(slider.rect(), &text);
        }
    }

    /// Whether nothing is there that takes a click, in skin pixels.
    pub fn is_empty_at(&self, at: Pos2) -> bool {
        Spot::at(at).is_none() && EqSlider::at(at).is_none()
    }

    /// The cursor of the skin for this place, in skin pixels.
    pub fn hot_area(&self, at: Pos2) -> HotArea {
        if Spot::at(at) == Some(Spot::Close) {
            HotArea::EqClose
        } else if at.y < 14.0 {
            HotArea::EqTitle
        } else if EqSlider::at(at).is_some() {
            HotArea::EqSlid
        } else {
            HotArea::EqNormal
        }
    }
}

fn describe(slider: EqSlider, view: &EqualizerView) -> String {
    let (name, db) = (slider.name(view.curve.bands), slider.of(&view.curve));
    format!("{name}: {db:+.1} dB")
}
