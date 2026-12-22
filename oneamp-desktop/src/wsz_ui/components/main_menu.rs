//! The menus of the main window: the main one, opened with the logo of the
//! title bar, `O` or the right button, and the one of the visualizer.
//!
//! ## Layout
//!
//! Each panel is as wide as its longest label. A submenu opens on the right of
//! its parent row, or on the left where the screen ends.
//!
//! ## Typography
//!
//! Text uses the font of the skin (`fonts::skin_font`). Checkmarks and submenu
//! arrows are drawn as shapes: pixel fonts have neither `✓` nor `▸`.
//!
//! ## Dismissal
//!
//! A menu is a window of its own. It closes with Escape, with a press in the
//! player, or when it loses the keyboard focus to another window.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use egui::{Color32, FontId, Pos2, Rect, Sense, Stroke, Ui, Vec2};

use crate::wsz_ui::main_window::{MainWindowAction, VisualizerMode};

/// One row in the menu (top-level or inside a submenu). Leaf rows emit
/// `action` on click; parent rows show `submenu` on hover.
#[derive(Clone)]
pub struct MenuItem {
    pub label: String,
    /// `None` for parent rows whose only job is to spawn a submenu.
    pub action: Option<MainWindowAction>,
    /// Leading checkmark gutter. `None` skips the gutter entirely;
    /// `Some(b)` reserves it and paints the check primitive if `b`.
    pub checked: Option<bool>,
    /// Nested submenu. Mutually exclusive with `action`.
    pub submenu: Vec<MenuItem>,
    /// Separator line painted ABOVE this row (group divider).
    pub separator_above: bool,
}

impl MenuItem {
    pub fn action(label: impl Into<String>, action: MainWindowAction) -> Self {
        Self {
            label: label.into(),
            action: Some(action),
            checked: None,
            submenu: Vec::new(),
            separator_above: false,
        }
    }

    pub fn toggle(label: impl Into<String>, action: MainWindowAction, on: bool) -> Self {
        Self {
            label: label.into(),
            action: Some(action),
            checked: Some(on),
            submenu: Vec::new(),
            separator_above: false,
        }
    }

    pub fn parent(label: impl Into<String>, submenu: Vec<MenuItem>) -> Self {
        Self {
            label: label.into(),
            action: None,
            checked: None,
            submenu,
            separator_above: false,
        }
    }

    pub fn with_separator(mut self) -> Self {
        self.separator_above = true;
        self
    }
}

/// Which menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuKind {
    Main,
    Visualizer,
}

#[derive(Default)]
pub struct MainMenu {
    /// The open menu, and where its corner is in the main window, in skin
    /// pixels.
    open: Option<(MenuKind, Pos2)>,
    /// The row open at each level: the panel of level `i + 1` is the submenu
    /// of row `armed_path[i]`.
    armed_path: Vec<usize>,
    /// The menu had the keyboard focus. Some window managers never give it
    /// to a menu, which then stays open without it.
    had_focus: bool,
    closed: Option<Instant>,
}

impl MainMenu {
    /// A press in the player takes the focus from the menu, which may close
    /// before the press is known of here.
    const SAME_PRESS: Duration = Duration::from_millis(200);

    pub fn open(&mut self, kind: MenuKind, at: Pos2) {
        *self = Self {
            open: Some((kind, at)),
            ..Self::default()
        };
    }

    pub fn is_open(&self) -> Option<MenuKind> {
        self.open.map(|(kind, _)| kind)
    }

    /// Close the menu, for a press in the player. True if there was one: a
    /// press on its button is meant to close it, not to open it again.
    pub fn dismiss(&mut self) -> bool {
        let just_closed = self.closed.is_some_and(|t| t.elapsed() < Self::SAME_PRESS);
        let open = self.open.is_some();
        self.close();
        open || just_closed
    }

    fn close(&mut self) {
        if self.open.is_some() {
            *self = Self {
                closed: Some(Instant::now()),
                ..Self::default()
            };
        }
    }

    /// Show the open menu, with `items`, and return what was picked.
    ///
    /// It is a window of the system, without borders and above the others:
    /// the player is too small for it.
    pub fn render(
        &mut self,
        parent_ctx: &egui::Context,
        scale: f32,
        items: &[MenuItem],
    ) -> Option<MainWindowAction> {
        let (_, at) = self.open?;
        let font_id = crate::fonts::skin_font(10.0 * scale);
        let row_h = (font_id.size + 4.0 * scale).max(14.0 * scale);

        let (window, screen, escape) = parent_ctx.input(|i| {
            let v = i.viewport();
            (
                v.outer_rect.map_or(Pos2::ZERO, |r| r.min),
                v.monitor_size.unwrap_or(Vec2::splat(4096.0)),
                i.key_pressed(egui::Key::Escape),
            )
        });
        let corner = window + at.to_vec2() * scale;
        let panels = layout_panels(
            items,
            &self.armed_path,
            |items| panel_width(parent_ctx, items, &font_id, scale),
            row_h,
            around(corner, screen),
        );
        // What the window of the menu has to cover, from the corner.
        let all = panels
            .iter()
            .fold(Rect::NOTHING, |all, p| all.union(p.rect));

        let armed_path = std::mem::take(&mut self.armed_path);
        let mut had_focus = self.had_focus;
        let (picked, next_armed, close) = parent_ctx.show_viewport_immediate(
            egui::ViewportId::from_hash_of("oneamp_main_menu"),
            egui::ViewportBuilder::default()
                .with_title("OneAmp menu")
                .with_inner_size(all.size())
                .with_position(corner + all.min.to_vec2())
                .with_decorations(false)
                .with_resizable(false)
                .with_transparent(true)
                .with_window_level(egui::WindowLevel::AlwaysOnTop)
                .with_active(true)
                .with_taskbar(false),
            |ctx, _class| {
                let mut picked: Option<MainWindowAction> = None;
                let mut next_armed: Vec<usize> = Vec::with_capacity(armed_path.len() + 1);

                egui::Area::new(egui::Id::new("oneamp_main_menu_area"))
                    .fixed_pos(Pos2::ZERO)
                    .order(egui::Order::Foreground)
                    .show(ctx, |ui| {
                        for (level, panel) in panels.iter().enumerate() {
                            let rect = panel.rect.translate(-all.min.to_vec2());
                            let armed = armed_path.get(level).copied();
                            Self::paint_panel(ui, rect);

                            let any_with_checked = panel.items.iter().any(|i| i.checked.is_some());
                            let mut hovered_submenu: Option<usize> = None;
                            let mut hovered_any_row = false;
                            for (i, item) in panel.items.iter().enumerate() {
                                let row_top = rect.min.y + i as f32 * row_h;
                                let row_rect = Rect::from_min_size(
                                    Pos2::new(rect.min.x, row_top),
                                    Vec2::new(rect.width(), row_h),
                                );
                                let response = ui.interact(
                                    row_rect,
                                    egui::Id::new(("menu_row", level, i)),
                                    Sense::click(),
                                );
                                Self::paint_row(
                                    ui,
                                    row_rect,
                                    item,
                                    scale,
                                    &font_id,
                                    response.hovered() || armed == Some(i),
                                    any_with_checked,
                                );

                                if item.separator_above && i > 0 {
                                    let sep_y = row_top + 1.0;
                                    ui.painter().line_segment(
                                        [
                                            Pos2::new(rect.min.x + 6.0 * scale, sep_y),
                                            Pos2::new(rect.max.x - 6.0 * scale, sep_y),
                                        ],
                                        Stroke::new(1.0_f32, Color32::from_rgb(80, 120, 60)),
                                    );
                                }

                                if response.hovered() {
                                    hovered_any_row = true;
                                    if !item.submenu.is_empty() {
                                        hovered_submenu = Some(i);
                                    }
                                }
                                if response.clicked()
                                    && let Some(action) = &item.action
                                {
                                    picked = Some(action.clone());
                                }
                            }

                            // On a row, open its submenu or close the one of
                            // another row. Off the rows of this panel, the
                            // mouse may be on its way to the submenu.
                            let next_idx = if hovered_any_row {
                                hovered_submenu
                            } else {
                                armed.filter(|&i| {
                                    panel.items.get(i).is_some_and(|it| !it.submenu.is_empty())
                                })
                            };
                            next_armed.extend(next_idx);
                        }
                    });

                let close = ctx.input(|i| {
                    had_focus |= i.focused;
                    // Next to a short panel, the window is see-through.
                    let beside = i.pointer.any_pressed()
                        && i.pointer.latest_pos().is_some_and(|at| {
                            let at = at + all.min.to_vec2();
                            !panels.iter().any(|panel| panel.rect.contains(at))
                        });
                    i.viewport().close_requested()
                        || i.key_pressed(egui::Key::Escape)
                        || (had_focus && !i.focused)
                        || beside
                });
                if close || picked.is_some() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                // The rows light up under the mouse at once.
                ctx.request_repaint();

                (picked, next_armed, close)
            },
        );

        self.armed_path = next_armed;
        self.had_focus = had_focus;
        if picked.is_some() || close || escape {
            self.close();
        }
        picked
    }

    fn paint_panel(ui: &Ui, rect: Rect) {
        ui.painter()
            .rect_filled(rect, 0.0, Color32::from_rgb(20, 20, 20));
        // Inset the stroke by half its width so the 1-px green border
        // is fully inside the panel rect. Without this, the stroke is
        // centred on the edge — half outside — and panels flush against
        // the popup viewport boundary lose those outside halves to
        // viewport clipping, which is why the top / left / right /
        // bottom edges would silently drop in v1.0.3.
        ui.painter().rect_stroke(
            rect.shrink(0.5),
            0.0,
            Stroke::new(1.0_f32, Color32::from_rgb(120, 200, 80)),
        );
    }

    fn paint_row(
        ui: &Ui,
        rect: Rect,
        item: &MenuItem,
        scale: f32,
        font_id: &FontId,
        highlighted: bool,
        reserve_check_gutter: bool,
    ) {
        if highlighted {
            // Inset the highlight by 1 unit on every side so it sits
            // strictly inside the panel's 1-px green border instead of
            // painting over it. The row rect spans the full panel width,
            // and rows 0 / N-1 touch the panel's top / bottom edge — so
            // without this inset the hover fill clobbers the border on
            // any edge the row is flush against, which was the symptom
            // reported in 1.0.6.
            ui.painter()
                .rect_filled(rect.shrink(1.0), 0.0, Color32::from_rgb(40, 80, 40));
        }

        // Geometry constants (all in egui-units, multiplied by scale at
        // the point of use). The check gutter only reserves space when at
        // least one row in the panel uses it — pure-leaf submenus
        // (Lecteur, …) don't waste a 14-px column on nothing.
        let check_gutter = if reserve_check_gutter { 14.0 } else { 4.0 } * scale;
        let arrow_gutter = if item.submenu.is_empty() {
            6.0 * scale
        } else {
            14.0 * scale
        };

        // Checkmark — drawn as two stroked segments, not the `✓` glyph,
        // so bitmap fonts that don't ship U+2713 render the same shape.
        if matches!(item.checked, Some(true)) {
            let cx = rect.min.x + 7.0 * scale;
            let cy = rect.center().y;
            let s = 3.0 * scale;
            let stroke = Stroke::new(1.5 * scale, Color32::from_rgb(0, 220, 80));
            ui.painter().line_segment(
                [Pos2::new(cx - s, cy), Pos2::new(cx - s * 0.3, cy + s * 0.8)],
                stroke,
            );
            ui.painter().line_segment(
                [
                    Pos2::new(cx - s * 0.3, cy + s * 0.8),
                    Pos2::new(cx + s, cy - s * 0.7),
                ],
                stroke,
            );
        }

        // Label.
        ui.painter().text(
            Pos2::new(rect.min.x + check_gutter, rect.center().y),
            egui::Align2::LEFT_CENTER,
            item.label.as_str(),
            font_id.clone(),
            Color32::from_rgb(220, 220, 220),
        );

        // Submenu arrow — filled right-pointing triangle, drawn from
        // primitives so it doesn't depend on `▸` being in the font.
        if !item.submenu.is_empty() {
            let ax = rect.max.x - arrow_gutter * 0.5;
            let ay = rect.center().y;
            let s = 3.0 * scale;
            let points = vec![
                Pos2::new(ax - s * 0.5, ay - s),
                Pos2::new(ax - s * 0.5, ay + s),
                Pos2::new(ax + s * 0.7, ay),
            ];
            ui.painter().add(egui::Shape::convex_polygon(
                points,
                Color32::from_rgb(180, 220, 180),
                Stroke::NONE,
            ));
        }
    }
}

/// Output devices listed in a menu before the rest are cut off.
const MAX_DEVICE_ROWS: usize = 12;

/// Shorten `s` to at most `max_chars` characters, ending in `…` when
/// cut. Counts `char`s, never bytes: slicing a device name by byte
/// index panics when the cut lands inside a multi-byte character.
fn ellipsize(s: &str, max_chars: usize) -> String {
    match s.char_indices().nth(max_chars) {
        None => s.to_string(),
        Some(_) => {
            let end = s.char_indices().nth(max_chars - 1).map_or(0, |(i, _)| i);
            format!("{}…", &s[..end])
        }
    }
}

/// Width of a single panel: max label width across every row plus the
/// check / arrow gutters reserved for that panel. Rounded up so the
/// rightmost label has a small margin from the panel border. Takes a
/// `&Context` so it can be called both inside an `Ui` (legacy) and
/// outside of one (popup viewport layout pre-pass).
fn panel_width(ctx: &egui::Context, items: &[MenuItem], font_id: &FontId, scale: f32) -> f32 {
    let any_with_checked = items.iter().any(|i| i.checked.is_some());
    let any_with_submenu = items.iter().any(|i| !i.submenu.is_empty());
    let left_gutter = if any_with_checked { 14.0 } else { 4.0 } * scale;
    let right_gutter = if any_with_submenu { 16.0 } else { 8.0 } * scale;

    let mut max_text = 0.0_f32;
    for item in items {
        crate::fonts::need(ctx, font_id, &item.label);
        let galley_w = ctx.fonts(|f| {
            let galley = f.layout_no_wrap(item.label.clone(), font_id.clone(), Color32::WHITE);
            galley.size().x
        });
        if galley_w > max_text {
            max_text = galley_w;
        }
    }
    (max_text + left_gutter + right_gutter).ceil()
}

/// An open menu or submenu, and where it is from the corner of the first.
#[derive(Clone, Copy)]
struct Panel<'a> {
    items: &'a [MenuItem],
    rect: Rect,
}

/// The screen, seen from `corner`. Only its size is known: of several next to
/// each other, the first one is taken for the others.
fn around(corner: Pos2, screen: Vec2) -> Rect {
    let on_screen = Vec2::new(
        corner.x.rem_euclid(screen.x.max(1.0)),
        corner.y.rem_euclid(screen.y.max(1.0)),
    );
    Rect::from_min_size(Pos2::ZERO - on_screen, screen)
}

/// The menu, then the submenu of each armed row, all within `room`.
fn layout_panels<'a>(
    root: &'a [MenuItem],
    armed_path: &[usize],
    width: impl Fn(&[MenuItem]) -> f32,
    row_h: f32,
    room: Rect,
) -> Vec<Panel<'a>> {
    let size = |items: &[MenuItem]| Vec2::new(width(items), row_h * items.len() as f32);
    let fit = |at: Pos2, size: Vec2| {
        let at = at.min(room.max - size).max(room.min);
        Rect::from_min_size(at, size)
    };
    let mut panels = vec![Panel {
        items: root,
        rect: fit(Pos2::ZERO, size(root)),
    }];
    for &row in armed_path {
        let Panel { items, rect } = panels[panels.len() - 1];
        let Some(items) = items.get(row).map(|item| &item.submenu[..]) else {
            break;
        };
        if items.is_empty() {
            break;
        }
        let size = size(items);
        let right = rect.right() + size.x <= room.right();
        let x = if right {
            rect.right()
        } else {
            rect.left() - size.x
        };
        let at = Pos2::new(x, rect.top() + row as f32 * row_h);
        panels.push(Panel {
            items,
            rect: fit(at, size),
        });
    }
    panels
}

/// What the menus and the buttons of the main window show as switched on or
/// chosen. Handed over by the app for each frame.
pub struct MenuContext {
    pub shuffle: bool,
    pub repeat: oneamp_core::RepeatMode,
    pub always_on_top: bool,
    pub muted: bool,
    pub crossfade_enabled: bool,
    pub replaygain: oneamp_core::ReplayGainMode,
    pub mono_enabled: bool,
    pub loudness_enabled: bool,
    pub track_notifications_enabled: bool,
    pub shade_mode: bool,
    pub eq_visible: bool,
    pub playlist_visible: bool,
    pub detached_windows: bool,
    pub visualizer_mode: VisualizerMode,
    pub visualizer_options: super::visualization::VisualizerOptions,
    pub user_scale: Option<f32>,
    pub double_size: bool,
    pub output_devices: Vec<String>,
    pub current_output_device: Option<String>,
    pub recent_paths: Vec<PathBuf>,
    pub sleep_timer_minutes: Option<u32>,
    /// Whether "Stop after current track" is currently armed. Drives the
    /// matching ✓ in the Player menu. Session-only on the app side, so
    /// this is purely a mirror — not persisted.
    pub stop_after_current: bool,
    /// Whether the "Resume long files" preference is on. Drives the
    /// ✓ in the Audio menu. Persisted via `AppConfig::resume_long_files`.
    pub resume_long_files: bool,
}

/// What is in a menu. All labels are in English, as the rest of the player.
pub fn menu_items(kind: MenuKind, ctx: &MenuContext) -> Vec<MenuItem> {
    match kind {
        MenuKind::Main => main_menu(ctx),
        MenuKind::Visualizer => visualizer_menu(ctx),
    }
}

fn visualizer_menu(ctx: &MenuContext) -> Vec<MenuItem> {
    use super::visualization::{FalloffSpeed as Fs, OscilloscopeStyle as Os};
    use MainWindowAction as A;
    use VisualizerMode as Vm;

    let options = ctx.visualizer_options;
    let mode = |label, mode| {
        MenuItem::toggle(
            label,
            A::SetVisualizerMode(mode),
            ctx.visualizer_mode == mode,
        )
    };
    let falloff = |label, speed| {
        MenuItem::toggle(
            label,
            A::SetSpectrumFalloff(speed),
            options.spectrum_falloff == speed,
        )
    };
    let style = |label, style| {
        MenuItem::toggle(
            label,
            A::SetOscilloscopeStyle(style),
            options.oscilloscope_style == style,
        )
    };
    vec![
        mode("Spectrum", Vm::Spectrum),
        mode("Oscilloscope", Vm::Oscilloscope),
        mode("Peak meter", Vm::PeakMeter),
        mode("Off", Vm::Off),
        MenuItem::toggle(
            "Spectrum peak hold",
            A::SetSpectrumPeakHold(!options.spectrum_peak_hold),
            options.spectrum_peak_hold,
        )
        .with_separator(),
        MenuItem::parent(
            "Spectrum falloff",
            vec![
                falloff("Slow", Fs::Slow),
                falloff("Medium", Fs::Medium),
                falloff("Fast", Fs::Fast),
            ],
        ),
        MenuItem::parent(
            "Oscilloscope style",
            vec![
                style("Lines", Os::Lines),
                style("Dots", Os::Dots),
                style("Solid", Os::Solid),
            ],
        ),
    ]
}

fn main_menu(ctx: &MenuContext) -> Vec<MenuItem> {
    use MainWindowAction as A;

    let mut recent_items: Vec<MenuItem> = ctx
        .recent_paths
        .iter()
        .take(10)
        .map(|p| {
            let label = p
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("Unknown")
                .to_string();
            MenuItem::action(label, A::PlayRecent(p.clone()))
        })
        .collect();
    if recent_items.is_empty() {
        recent_items.push(MenuItem {
            label: "(empty)".to_string(),
            action: None,
            checked: None,
            submenu: Vec::new(),
            separator_above: false,
        });
    }

    let player_menu = vec![
        MenuItem::action("Open file…", A::OpenFile),
        MenuItem::action("Open folder…", A::OpenFolder),
        MenuItem::action("Jump to file…", A::JumpToFile),
        MenuItem::action("Load playlist…", A::LoadPlaylist),
        MenuItem::action("Save playlist…", A::SavePlaylist).with_separator(),
        MenuItem::toggle(
            "Stop after current",
            A::ToggleStopAfterCurrent,
            ctx.stop_after_current,
        ),
        MenuItem::action("Clear playlist", A::ClearPlaylist),
        MenuItem::parent("Recent", recent_items).with_separator(),
        MenuItem::action("Quit", A::Quit).with_separator(),
    ];

    // Integer-only scale presets. Fractional scales (1.25, 1.5, …)
    // sub-pixel-sample the WSZ sprite atlas — every Winamp pixel ends
    // up as some pixels-of-irregular-width on screen, the visible
    // "soft and uneven" look that's wrong for a pixel-perfect skin
    // player. We deliberately don't offer them in the UI; the boot
    // path also clamps any legacy fractional value persisted from
    // an older OneAmp up to the next integer (see
    // `OneAmpApp::new`).
    fn scale_matches(a: Option<f32>, b: f32) -> bool {
        a.is_some_and(|v| (v - b).abs() < 0.005)
    }
    let scale_presets: &[f32] = &[1.0, 2.0, 3.0, 4.0];
    let mut scale_menu = Vec::with_capacity(scale_presets.len() + 1);
    scale_menu.push(
        MenuItem::toggle(
            "Auto (DPI)",
            A::SetUserScale(None),
            ctx.user_scale.is_none(),
        )
        .with_separator(),
    );
    for &s in scale_presets.iter() {
        let label = format!("{:.0}×", s);
        scale_menu.push(MenuItem::toggle(
            label,
            A::SetUserScale(Some(s)),
            scale_matches(ctx.user_scale, s),
        ));
    }

    let display_menu = vec![
        MenuItem::parent("Scale", scale_menu),
        MenuItem::parent("Visualizer", visualizer_menu(ctx)),
        MenuItem::toggle("Mini mode (shade)", A::ToggleShade, ctx.shade_mode).with_separator(),
        MenuItem::toggle("Equalizer", A::ToggleEqualizer, ctx.eq_visible),
        MenuItem::toggle("Playlist", A::TogglePlaylist, ctx.playlist_visible),
        MenuItem::toggle(
            "Detached windows",
            A::ToggleDetachedWindows,
            ctx.detached_windows,
        ),
        MenuItem::toggle("Always on top", A::ToggleAlwaysOnTop, ctx.always_on_top).with_separator(),
        MenuItem::action("Change skin…", A::PickSkin),
    ];

    let mut output_items = vec![MenuItem::toggle(
        "Default device",
        A::SelectOutputDevice(None),
        ctx.current_output_device.is_none(),
    )];
    for name in ctx.output_devices.iter().take(MAX_DEVICE_ROWS) {
        let label = ellipsize(name, 28);
        let on = ctx.current_output_device.as_deref() == Some(name.as_str());
        output_items.push(MenuItem::toggle(
            label,
            A::SelectOutputDevice(Some(name.clone())),
            on,
        ));
    }

    let sleep_menu = vec![
        MenuItem::toggle(
            "Off",
            A::SetSleepTimer(None),
            ctx.sleep_timer_minutes.is_none(),
        ),
        MenuItem::toggle(
            "15 minutes",
            A::SetSleepTimer(Some(15)),
            ctx.sleep_timer_minutes == Some(15),
        )
        .with_separator(),
        MenuItem::toggle(
            "30 minutes",
            A::SetSleepTimer(Some(30)),
            ctx.sleep_timer_minutes == Some(30),
        ),
        MenuItem::toggle(
            "60 minutes",
            A::SetSleepTimer(Some(60)),
            ctx.sleep_timer_minutes == Some(60),
        ),
        MenuItem::toggle(
            "90 minutes",
            A::SetSleepTimer(Some(90)),
            ctx.sleep_timer_minutes == Some(90),
        ),
    ];

    use oneamp_core::ReplayGainMode as Rg;
    let replaygain_menu = vec![
        MenuItem::toggle(
            "Off",
            A::SetReplayGainMode(Rg::Off),
            ctx.replaygain == Rg::Off,
        ),
        MenuItem::toggle(
            "Track",
            A::SetReplayGainMode(Rg::Track),
            ctx.replaygain == Rg::Track,
        ),
        MenuItem::toggle(
            "Album",
            A::SetReplayGainMode(Rg::Album),
            ctx.replaygain == Rg::Album,
        ),
        MenuItem::toggle(
            "Auto (album → track)",
            A::SetReplayGainMode(Rg::Auto),
            ctx.replaygain == Rg::Auto,
        ),
        MenuItem::action("Analyze untagged files", A::AnalyzeReplayGain).with_separator(),
    ];

    let audio_menu = vec![
        MenuItem::toggle("Mute", A::ToggleMute, ctx.muted),
        MenuItem::toggle("Crossfade", A::ToggleCrossfade, ctx.crossfade_enabled).with_separator(),
        MenuItem::parent("ReplayGain", replaygain_menu),
        MenuItem::toggle("Mono", A::ToggleMono, ctx.mono_enabled),
        MenuItem::toggle("Loudness", A::ToggleLoudness, ctx.loudness_enabled),
        MenuItem::toggle(
            "Track notifications",
            A::ToggleTrackNotifications,
            ctx.track_notifications_enabled,
        ),
        MenuItem::toggle(
            "Resume long files",
            A::ToggleResumeLongFiles,
            ctx.resume_long_files,
        )
        .with_separator(),
        MenuItem::parent("Output device", output_items),
        MenuItem::parent("Sleep timer", sleep_menu),
    ];

    let help_menu = vec![
        MenuItem::action("Preferences…", A::ShowPreferences),
        MenuItem::action("Keyboard shortcuts", A::ShowHotkeys),
        MenuItem::action("Welcome screen…", A::ShowWelcome).with_separator(),
        MenuItem::action("Check for updates", A::CheckForUpdates).with_separator(),
        MenuItem::action("About OneAmp", A::ShowAbout),
    ];

    vec![
        MenuItem::parent("Player", player_menu),
        MenuItem::parent("View", display_menu),
        MenuItem::parent("Audio", audio_menu),
        MenuItem::parent("Help", help_menu),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menus_stay_on_the_screen() {
        let leaf = || MenuItem::action("x", MainWindowAction::Quit);
        let wide = MenuItem::parent("wide", (0..10).map(|_| leaf()).collect());
        let root = [leaf(), wide];
        let width = |items: &[MenuItem]| if items.len() == 10 { 200.0 } else { 100.0 };
        let layout = |corner: Pos2| {
            let room = around(corner, Vec2::new(1000.0, 800.0));
            let panels = layout_panels(&root, &[1, 3], width, 20.0, room);
            let [menu, submenu] = &panels[..] else {
                panic!("{} panels", panels.len());
            };
            assert!(room.contains_rect(menu.rect) && room.contains_rect(submenu.rect));
            (menu.rect.min, submenu.rect.min)
        };
        let at = |x: f32, y: f32| Pos2::new(x, y);
        assert_eq!(layout(at(10.0, 10.0)), (at(0.0, 0.0), at(100.0, 20.0)));
        // No room on the right for the submenu, nor below.
        assert_eq!(layout(at(750.0, 750.0)), (at(0.0, 0.0), at(-200.0, -150.0)));
        // Nor for the menu, on the second screen.
        assert_eq!(layout(at(1950.0, 10.0)).0, at(-50.0, 0.0));
    }

    #[test]
    fn ellipsize_counts_chars_not_bytes() {
        assert_eq!(ellipsize("short", 24), "short");
        assert_eq!(ellipsize("abcdef", 6), "abcdef");
        assert_eq!(ellipsize("abcdefg", 6), "abcde…");
        // Byte 23 of this name falls inside `—`: the old `&name[..23]` panicked.
        let name = "Écouteurs Bluetooth — Sony WH-1000XM4 stéréo";
        let short = ellipsize(name, 24);
        assert_eq!(short.chars().count(), 24);
        assert!(short.ends_with('…'));
        assert_eq!(ellipsize(name, 28).chars().count(), 28);
    }
}
