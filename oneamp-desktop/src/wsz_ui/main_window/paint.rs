use super::{VisualizerMode, WszMainWindow};
use crate::wsz_ui::components::Slider;
use crate::wsz_ui::renderer::Part;
use egui::Pos2;
use oneamp_core::wsz::skin::SkinComponent;

impl WszMainWindow {
    pub(super) fn render_background(&mut self, ui: &mut egui::Ui, offset: Pos2) {
        self.renderer
            .render_component(ui, &SkinComponent::Main, offset);
    }

    pub(super) fn render_visualization(
        &mut self,
        ui: &mut egui::Ui,
        offset: Pos2,
        spectrum: &[f32],
        waveform: &oneamp_core::WaveformSnapshot,
        meter: &oneamp_core::MeterSnapshot,
        _delta_time: f32,
    ) {
        let scale = self.renderer.get_scale();

        if !spectrum.is_empty() {
            self.spectrum.update(spectrum);
        }
        if !waveform.is_empty() {
            self.oscilloscope.update(waveform);
        }
        self.peak_meter.update(meter);

        // Per WSZ_FORMAT.md main.bmp note: when stopped, the visualization
        // area is not drawn — the underlying main.bmp background shows
        // through. mono_stereo is its own thing and stays visible.
        let vis_colors = self.renderer.get_skin().vis_colors;
        let active = self.is_playing || self.is_paused;
        if active {
            match self.visualizer_mode {
                VisualizerMode::Spectrum => {
                    self.spectrum.render(ui, offset, scale, &vis_colors);
                }
                VisualizerMode::Oscilloscope => {
                    self.oscilloscope.render(ui, offset, scale, &vis_colors);
                }
                VisualizerMode::PeakMeter => {
                    self.peak_meter.render(ui, offset, scale, &vis_colors);
                }
                VisualizerMode::Off => {}
            }
        }
        self.mono_stereo.render(&mut self.renderer, ui, offset);
    }

    pub(super) fn render_play_state(&mut self, ui: &mut egui::Ui, offset: Pos2) {
        self.play_state.render(&mut self.renderer, ui, offset);
    }

    /// Render the four MM:SS digits from `nums.bmp`. The atlas holds 11
    /// 9×13 sprites laid out horizontally: `0`-`9` then a minus sign at
    /// index 10. The colon is part of `main.bmp`.
    pub(super) fn render_display(&mut self, ui: &mut egui::Ui, offset: Pos2) {
        let (display_x, display_y) = self.display.position();
        let (digit_w, digit_h) = self.display.digit_size();
        let time = self.display.time_digits();

        let atlas = match self
            .renderer
            .get_skin()
            .get_bitmap(&SkinComponent::Numbers)
            .cloned()
        {
            Some(a) => a,
            None => return,
        };

        // Spec WSZ §main.bmp: minute tens at x=48, minute ones at x=60,
        // second tens at x=78, second ones at x=90 → offsets [0,12,30,42]
        // relative to display_x=48. The 9-wide colon gap sits between
        // slots 1 and 2 (between x=60+9=69 and x=78).
        const SLOT_OFFSETS: [u32; 4] = [0, 12, 30, 42];
        const MINUS_SPRITE_INDEX: u32 = 10;

        for (i, &d) in time.digits.iter().enumerate() {
            let sprite_index = if i == 0 && time.minus {
                MINUS_SPRITE_INDEX
            } else {
                u32::from(d)
            };
            let sprite_x = sprite_index * digit_w;
            if let Some(region) = atlas.extract_region(sprite_x, 0, digit_w, digit_h) {
                let abs_x = display_x + SLOT_OFFSETS[i];
                let pos = self.renderer.skin_to_screen(abs_x, display_y, offset);
                self.renderer
                    .render_region(ui, &region, pos, &format!("digit_{}", i));
            }
        }
    }

    /// `posbar.bmp`: the rail (248×10), then the thumb (29×10) at rest and
    /// held.
    pub(super) fn render_position_slider(&mut self, ui: &mut egui::Ui, offset: Pos2) {
        if !self.can_seek() {
            return;
        }
        let slider = &self.position_slider;
        let thumb = if slider.is_held() { 278 } else { 248 };
        let parts = [
            ((0, 0, 248, 10), (slider.x, slider.y)),
            ((thumb, 0, 29, 10), (slider.thumb_x(), slider.y)),
        ];
        self.renderer
            .draw(ui, offset, &SkinComponent::PosBar, &parts);
    }

    pub(super) fn render_buttons(&mut self, ui: &mut egui::Ui, offset: Pos2) {
        // Each button declares its source atlas (cbuttons.bmp or shufrep.bmp).
        // We extract per-button so the two atlases co-exist without aliasing.
        //
        // The cache key MUST include the sprite atlas coordinates: pressed
        // and unpressed sprites of the same button share the same render
        // position, and a single `button_{:?}` key would cause the texture
        // cache to lock onto whichever variant got rendered first — the
        // press feedback would then never appear.
        let button_regions: Vec<_> = self
            .buttons
            .buttons()
            .iter()
            .filter_map(|button| {
                let (btn_w, btn_h) = button.button_type.size();
                let (sprite_x, sprite_y) = button.get_current_sprite_coords();
                let atlas = self
                    .renderer
                    .get_skin()
                    .get_bitmap(&button.button_type.source_atlas())?;
                atlas
                    .extract_region(sprite_x, sprite_y, btn_w, btn_h)
                    .map(|region| {
                        (
                            region,
                            button.button_type.position(),
                            format!("button_{:?}_{}_{}", button.button_type, sprite_x, sprite_y),
                        )
                    })
            })
            .collect();

        for (button_region, (btn_x, btn_y), name) in button_regions {
            let pos = self.renderer.skin_to_screen(btn_x, btn_y, offset);
            self.renderer.render_region(ui, &button_region, pos, &name);
        }
    }

    /// `volume.bmp`: 28 rails (68×13, one every 15 lines), from silence to
    /// the loudest, then the thumb (14×11) held and at rest.
    pub(super) fn render_volume_slider(&mut self, ui: &mut egui::Ui, offset: Pos2) {
        let slider = &self.volume_slider;
        let rail = (slider.value() * 27.0).round() as u32;
        let parts = [
            ((0, rail * 15, 68, 13), (slider.x, slider.y)),
            (thumb_part(slider), (slider.thumb_x(), slider.y + 1)),
        ];
        self.renderer
            .draw(ui, offset, &SkinComponent::Volume, &parts);
    }

    /// `balance.bmp`: as `volume.bmp`, from the centre to either side; its
    /// rails are the 38 pixels from the tenth on.
    pub(super) fn render_balance_slider(&mut self, ui: &mut egui::Ui, offset: Pos2) {
        let slider = &self.balance_slider;
        let rail = ((slider.value() * 2.0 - 1.0).abs() * 27.0).round() as u32;
        let parts = [
            ((9, rail * 15, 38, 13), (slider.x, slider.y)),
            (thumb_part(slider), (slider.thumb_x(), slider.y + 1)),
        ];
        self.renderer
            .draw(ui, offset, &SkinComponent::Balance, &parts);
    }
}

/// The thumb in `volume.bmp` and `balance.bmp`.
fn thumb_part(slider: &Slider) -> Part {
    (if slider.is_held() { 0 } else { 15 }, 422, 14, 11)
}
