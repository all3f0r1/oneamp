use super::{VisualizerMode, WszMainWindow};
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

    pub(super) fn render_position_slider(&mut self, ui: &mut egui::Ui, offset: Pos2) {
        // Per WSZ_FORMAT.md: when stopped, the position bar is not drawn —
        // the underlying main.bmp background shows through.
        if !self.is_playing && !self.is_paused {
            return;
        }
        // posbar.bmp is a single 248×10 track + two 29×10 thumb sprites
        // (unpressed at x=248, pressed at x=278). The thumb is composited on
        // top of the static track at `progress * (248 - 29)`.
        let posbar = match self
            .renderer
            .get_skin()
            .get_bitmap(&SkinComponent::PosBar)
            .cloned()
        {
            Some(a) => a,
            None => return,
        };
        let (slider_x, slider_y) = self.position_slider.position();
        let track_h = posbar.height.min(10);

        if let Some(track) = posbar.extract_region(0, 0, 248, track_h) {
            let pos = self.renderer.skin_to_screen(slider_x, slider_y, offset);
            self.renderer.render_region(ui, &track, pos, "posbar_track");
        }

        if posbar.width >= 277 {
            let thumb_x_in_atlas = if self.position_slider.is_dragging {
                278
            } else {
                248
            };
            if let Some(thumb) = posbar.extract_region(thumb_x_in_atlas, 0, 29, track_h) {
                let progress = self.position_slider.progress.clamp(0.0, 1.0);
                let thumb_skin_x = slider_x + (progress * (248.0 - 29.0)) as u32;
                let pos = self.renderer.skin_to_screen(thumb_skin_x, slider_y, offset);
                self.renderer.render_region(ui, &thumb, pos, "posbar_thumb");
            }
        }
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

    pub(super) fn render_volume_slider(&mut self, ui: &mut egui::Ui, offset: Pos2) {
        // volume.bmp: 28 rail frames stacked at y=0,15,30,...,405 (68×13 each)
        // + thumb at (15,422) unpressed / (0,422) pressed (14×11). Frame index
        // = round(value × 27).
        let atlas = match self
            .renderer
            .get_skin()
            .get_bitmap(&SkinComponent::Volume)
            .cloned()
        {
            Some(a) => a,
            None => return,
        };
        if atlas.width < 68 || atlas.height < 13 {
            return;
        }

        let (slider_x, slider_y) = self.volume_slider.position();
        let frame = self.volume_slider.get_frame();

        if let Some(rail) = atlas.extract_region(0, frame * 15, 68, 13) {
            let pos = self.renderer.skin_to_screen(slider_x, slider_y, offset);
            self.renderer.render_region(ui, &rail, pos, "volume_rail");
        }

        if atlas.height >= 433 {
            let thumb_x_in_atlas = if self.volume_slider.is_dragging {
                0
            } else {
                15
            };
            if let Some(thumb) = atlas.extract_region(thumb_x_in_atlas, 422, 14, 11) {
                let value = self.volume_slider.value.clamp(0.0, 1.0);
                let thumb_skin_x = slider_x + (value * (68.0 - 14.0)) as u32;
                // Thumb is 11 px tall vs the 13-px rail — center it vertically (+1).
                let pos = self
                    .renderer
                    .skin_to_screen(thumb_skin_x, slider_y + 1, offset);
                self.renderer.render_region(ui, &thumb, pos, "volume_thumb");
            }
        }
    }

    pub(super) fn render_balance_slider(&mut self, ui: &mut egui::Ui, offset: Pos2) {
        // balance.bmp: same vertical stripe layout as volume but the visible
        // portion is the central 38 px (cols 9..47). Thumb at (15,422) /
        // (0,422). Frame index from |balance| (centered = filler).
        let atlas = match self
            .renderer
            .get_skin()
            .get_bitmap(&SkinComponent::Balance)
            .cloned()
        {
            Some(a) => a,
            None => return,
        };
        if atlas.width < 47 || atlas.height < 13 {
            return;
        }

        let (slider_x, slider_y) = self.balance_slider.position();
        let frame = self.balance_slider.get_frame();

        if let Some(rail) = atlas.extract_region(9, frame * 15, 38, 13) {
            let pos = self.renderer.skin_to_screen(slider_x, slider_y, offset);
            self.renderer.render_region(ui, &rail, pos, "balance_rail");
        }

        if atlas.height >= 433 {
            let thumb_x_in_atlas = if self.balance_slider.is_dragging {
                0
            } else {
                15
            };
            if let Some(thumb) = atlas.extract_region(thumb_x_in_atlas, 422, 14, 11) {
                let normalized = (self.balance_slider.value + 1.0) / 2.0;
                let thumb_skin_x = slider_x + (normalized.clamp(0.0, 1.0) * (38.0 - 14.0)) as u32;
                let pos = self
                    .renderer
                    .skin_to_screen(thumb_skin_x, slider_y + 1, offset);
                self.renderer
                    .render_region(ui, &thumb, pos, "balance_thumb");
            }
        }
    }
}
