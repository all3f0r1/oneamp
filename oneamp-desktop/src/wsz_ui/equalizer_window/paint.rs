use super::parts::{EqSlider, Spot, graph};
use super::{EqualizerView, EqualizerWindow};
use egui::{Color32, Pos2, Rect, Stroke, Ui};
use oneamp_core::EqBands;
use oneamp_core::wsz::skin::SkinComponent;
use std::time::Instant;

impl EqualizerWindow {
    pub(super) fn paint(&mut self, ui: &Ui, offset: Pos2, view: &EqualizerView) {
        let title = if self.focused { 134 } else { 149 };
        let mut parts = vec![((0, 0, 275, 116), (0, 0)), ((0, title, 275, 14), (0, 0))];
        let heights = match self.graph {
            Some((curve, heights)) if curve == view.curve => heights,
            _ => graph::heights(&view.curve),
        };
        self.graph = Some((view.curve, heights));
        parts.extend(graph::sprites(view.curve.preamp_db, &heights));
        for slider in EqSlider::all() {
            let held = self.held.is_some_and(|(held, _)| held == slider);
            parts.extend(slider.sprites(slider.of(&view.curve), held));
        }
        let pressed = self.held_spot(ui, offset);
        parts.extend(Spot::all().filter_map(|spot| {
            let on = match spot {
                Spot::Enabled => view.enabled,
                Spot::Auto => view.auto,
                _ => false,
            };
            spot.sprite(pressed == Some(spot), on)
        }));

        let iso = SkinComponent::EqMainIso;
        let sheet =
            if view.curve.bands == EqBands::Iso && self.renderer.get_skin().has_component(&iso) {
                iso
            } else {
                SkinComponent::EqMain
            };
        self.renderer.draw(ui, offset, &sheet, &parts);
        self.paint_flash(ui, offset);
    }

    /// A frame around a band, which fades out.
    fn paint_flash(&mut self, ui: &Ui, offset: Pos2) {
        self.flash.take_if(|(_, until)| *until <= Instant::now());
        let Some((band, until)) = self.flash else {
            return;
        };
        let left = until.duration_since(Instant::now()).as_secs_f32();
        let strength = (left / Self::FLASH.as_secs_f32() * 255.0) as u8;
        let color = Color32::from_rgba_unmultiplied(120, 240, 120, strength);
        let scale = self.renderer.get_scale();
        let place = EqSlider::Band(band).rect();
        let rect = Rect::from_min_size(offset + place.min.to_vec2() * scale, place.size() * scale);
        ui.painter()
            .rect_stroke(rect.expand(scale), scale, Stroke::new(1.5 * scale, color));
        ui.ctx().request_repaint();
    }
}
