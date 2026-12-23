//! The equalizer: a slider for each band, the curve they make together, and
//! the presets.

mod input;
mod menu;
mod paint;
mod parts;

use super::components::Menu;
use super::main_window::MainWindowAction;
use super::renderer::WszRenderer;
use egui::{Context, Pos2, Vec2};
use oneamp_core::wsz::skin::WszSkin;
use oneamp_core::{EqCurve, PresetManager};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub use parts::EqSlider;
use parts::{Spot, graph};

/// What can be asked for in the window of the equalizer, or with its keys.
#[derive(Debug, Clone, PartialEq)]
pub enum EqualizerAction {
    ToggleEnabled,
    ToggleAuto,
    /// In dB.
    SetSlider(EqSlider, f32),
    /// To the next multiple of this many dB, up or down.
    StepSlider(EqSlider, f32),
    /// To 0 dB, and the preamp to what the curve needs.
    ResetSlider(EqSlider),
    SetAllBands(f32),
    /// The curve of a preset.
    Load(EqCurve),
    LoadFile,
    /// Ask for a name for the curve.
    SavePreset,
    SaveFile,
    /// Have the curve for the track that plays only.
    SaveForTrack,
    DeletePreset(String),
    DeleteForTrack,
}

/// What the equalizer shows. The app hands it over for each frame.
pub struct EqualizerView<'a> {
    pub enabled: bool,
    pub auto: bool,
    pub curve: EqCurve,
    /// The user's own.
    pub presets: &'a PresetManager,
    /// Whether the track that plays has a curve of its own; `None` when
    /// there is no track.
    pub for_track: Option<bool>,
}

pub struct EqualizerWindow {
    renderer: WszRenderer,
    /// The window that was clicked last: its title bar is the bright one.
    focused: bool,
    /// Where the button of the mouse went down, until it comes up.
    pressed: Option<Spot>,
    /// The same for the right button, in skin pixels.
    right_pressed: Option<Pos2>,
    /// The slider that the mouse holds, and where on its thumb.
    held: Option<(EqSlider, f32)>,
    /// The slider that was pressed last, and when: twice in a row resets it.
    last_press: Option<(EqSlider, f64)>,
    wheel: super::Wheel,
    /// The slider the wheel was turned over, and until when to say where it
    /// is now.
    stepped: Option<(EqSlider, Instant)>,
    menu: Menu,
    /// A band to point out, until then.
    flash: Option<(usize, Instant)>,
    /// The curve that was drawn last, and its height at each column of the
    /// small display.
    graph: Option<(EqCurve, [u32; graph::WIDTH])>,
}

impl EqualizerWindow {
    /// In skin pixels.
    pub const SIZE: Vec2 = Vec2::new(275.0, 116.0);
    const FLASH: Duration = Duration::from_millis(1500);

    pub fn new(skin: Arc<WszSkin>, scale: f32) -> Self {
        Self {
            renderer: WszRenderer::new(skin, scale),
            focused: false,
            pressed: None,
            right_pressed: None,
            held: None,
            last_press: None,
            wheel: Default::default(),
            stepped: None,
            menu: Menu::new("oneamp_presets_menu"),
            flash: None,
            graph: None,
        }
    }

    /// Points per skin pixel.
    pub fn set_scale(&mut self, scale: f32) {
        self.renderer.set_scale(scale);
    }

    pub fn set_skin(&mut self, skin: Arc<WszSkin>) {
        self.renderer.set_skin(skin);
    }

    pub fn set_focused(&mut self, focused: bool) {
        self.focused = focused;
    }

    /// Point out a band for a moment.
    pub fn flash_band(&mut self, band: usize) {
        self.flash = Some((band, Instant::now() + Self::FLASH));
    }

    /// Show it `top` skin pixels under the upper edge of the window of `ctx`.
    pub fn show(&mut self, ctx: &Context, view: &EqualizerView, top: f32) -> Vec<MainWindowAction> {
        let scale = self.renderer.get_scale();
        let size = Self::SIZE * scale;
        egui::Area::new(egui::Id::new("wsz_equalizer_window"))
            .fixed_pos(Pos2::new(0.0, top * scale))
            .order(egui::Order::Middle)
            .show(ctx, |ui| {
                ui.set_min_size(size);
                ui.set_max_size(size);
                let offset = ui.max_rect().min;
                let mut actions = Vec::new();
                self.handle_input(ui, offset, view, &mut actions);
                self.paint(ui, offset, view);
                if self.menu.is_open() {
                    actions.extend(self.menu.show(ctx, scale, &menu::items(view)));
                }
                self.render_tips(ui, offset, view);
                actions
            })
            .inner
    }
}
