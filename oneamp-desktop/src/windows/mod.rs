//! The windows of the player: main, equalizer and playlist, in one window
//! of the system or in one each.

pub mod layout;

use eframe::egui;
use egui::{Pos2, Rect, Vec2};
use oneamp_core::wsz::skin::WszSkin;
use std::ops::Range;
use std::sync::Arc;

use super::wsz_ui::cursor::{CursorOverlay, HotArea};
use super::wsz_ui::equalizer_window::EqualizerAction;
pub use super::wsz_ui::main_window::MainWindowAction;
pub use super::wsz_ui::playlist_window::PlaylistAction;
pub use super::wsz_ui::{EqualizerWindow, PlaylistWindow, WszMainWindow};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Win {
    Main = 0,
    Equalizer = 1,
    Playlist = 2,
}

const EQ_VIEWPORT: &str = "oneamp_equalizer_window";
const PL_VIEWPORT: &str = "oneamp_playlist_window";

/// Actions collected from windows in one update cycle.
pub struct WindowActions {
    pub main: Vec<MainWindowAction>,
    pub playlist: PlaylistAction,
}

/// Coordinates all WSZ windows
pub struct WszWindowCoordinator {
    main_window: WszMainWindow,
    playlist_window: PlaylistWindow,
    equalizer_window: EqualizerWindow,

    /// Points per skin pixel.
    scale: f32,
    show_playlist: bool,
    show_equalizer: bool,
    /// Equalizer and playlist that the mini mode hides: they come back when
    /// it is left.
    hidden_by_mini: [bool; 2],
    /// The one that was clicked last: its title bar is the bright one, and
    /// its keys apply. The system only knows about the window they share.
    active: Win,
    /// Last viewport size we requested via `ViewportCommand::InnerSize`. Used
    /// to detect when docked sub-windows (EQ, etc.) toggle visibility so we
    /// only resize when the target actually changes.
    last_viewport_size: Option<egui::Vec2>,
    /// Owns the cached cursor textures + paints the active skin's `.cur`
    /// at the pointer position each frame. Empty when the skin ships no
    /// cursors — falls back to the OS arrow then.
    cursor_overlay: CursorOverlay,
    /// Detached mode: EQ and playlist live in their own OS windows,
    /// dragged by their title bars and snapped magnetically. Off = the
    /// historical single-viewport stack.
    detached: bool,
    /// Main window screen position in physical pixels, as last read from
    /// the OS. Diffed each frame to drag the docked group along. Physical
    /// so a zoom change (dialogs switch egui's global zoom) isn't read as
    /// a move.
    main_pos: Option<Pos2>,
    /// EQ / playlist top-left relative to the main window, in skin
    /// pixels. `None` = the docked default under the player. Relative so
    /// the layout follows the main window wherever the window manager
    /// places it; skin pixels so it survives scale and zoom changes.
    offsets: [Option<Vec2>; 2],
    /// Sub-window currently spawned as an OS window; its spawn position
    /// is kept so the viewport builder doesn't re-send it every frame
    /// (which would fight the window manager during a move).
    spawned_at: [Option<Pos2>; 2],
    /// Until this time (egui seconds) our model owns a sub-window's
    /// position: we just spawned or moved it, and re-send the move if the
    /// OS hasn't applied it. Afterwards the OS position is read back as
    /// a user move.
    enforce_until: [f64; 2],
    /// Last time each window (main, EQ, playlist) was moved by the user.
    /// Once it has been still for `SNAP_SETTLE`, it snaps magnetically.
    moved_at: [Option<f64>; 3],
    /// Press on a sub-window title bar that may turn into a move.
    title_press: Option<(Win, Pos2)>,
    /// Key events received by a detached sub-window, replayed into the
    /// root viewport next frame so global shortcuts keep working
    /// whichever OS window has keyboard focus.
    forwarded_keys: Vec<egui::Event>,
    forwarded_modifiers: egui::Modifiers,
    /// Files dropped onto a detached sub-window, for the app to add.
    forwarded_drops: Vec<std::path::PathBuf>,
}

impl WszWindowCoordinator {
    /// Build a coordinator with an initial equalizer state (used so the EQ
    /// window can render the persisted curve from `AppConfig` immediately).
    pub fn with_initial(
        skin: WszSkin,
        scale: f32,
        custom_chrome: bool,
        eq_gains: &[f32],
        eq_preamp_db: f32,
        eq_enabled: bool,
    ) -> Self {
        let skin = Arc::new(skin);

        Self {
            main_window: WszMainWindow::new(skin.clone(), scale, custom_chrome),
            playlist_window: PlaylistWindow::new(skin.clone(), scale),
            equalizer_window: EqualizerWindow::new(skin, scale, eq_gains, eq_preamp_db, eq_enabled),
            scale,
            show_playlist: false,
            show_equalizer: false,
            hidden_by_mini: [false; 2],
            active: Win::Main,
            last_viewport_size: None,
            cursor_overlay: CursorOverlay::new(scale),
            detached: false,
            main_pos: None,
            offsets: [None, None],
            spawned_at: [None, None],
            enforce_until: [0.0; 2],
            moved_at: [None; 3],
            title_press: None,
            forwarded_keys: Vec::new(),
            forwarded_modifiers: egui::Modifiers::NONE,
            forwarded_drops: Vec::new(),
        }
    }

    /// Bundle of actions emitted in a single `update` cycle.
    #[allow(clippy::too_many_arguments)]
    pub fn collect_actions(
        &mut self,
        ctx: &egui::Context,
        audio_engine: Option<&oneamp_core::AudioEngine>,
        events: &[oneamp_core::AudioEvent],
        playlist_entries: &[oneamp_core::PlaylistEntry],
        playlist_current: Option<usize>,
        playlist_selected: &std::collections::BTreeSet<usize>,
        playlist_queued: &[Option<usize>],
        menu: crate::wsz_ui::components::MenuContext,
        user_eq_presets: Vec<oneamp_core::equalizer_presets::EqualizerPreset>,
        playlist_display_format: &str,
    ) -> WindowActions {
        let always_on_top = menu.always_on_top;
        if !events.is_empty() {
            self.main_window.update(events);
            self.equalizer_window.update(events);
            self.playlist_window.update(events);
        }

        // Before they draw themselves. Never from the focus the system
        // reports: windows without its borders have none on Wayland.
        if let Some(at) = ctx.input(|i| {
            let pressed = i.pointer.primary_pressed();
            pressed.then(|| i.pointer.latest_pos()).flatten()
        }) && let Some((win, _)) = self.window_at(at)
        {
            self.active = win;
        }
        self.main_window.set_soft_focused(self.active == Win::Main);
        self.equalizer_window
            .set_focused(self.active == Win::Equalizer);
        self.playlist_window
            .set_focused(self.active == Win::Playlist);
        self.equalizer_window.set_user_presets(user_eq_presets);
        self.main_window.set_menu_context(menu);

        let mut main_actions = self.main_window.show(ctx, audio_engine);
        let mut playlist_action = PlaylistAction::None;
        if self.detached {
            self.track_main_window(ctx);
            let (eq_action, pl_action) = self.show_detached(
                ctx,
                audio_engine,
                always_on_top,
                playlist_entries,
                playlist_current,
                playlist_selected,
                playlist_queued,
                playlist_display_format,
            );
            main_actions.extend(eq_action);
            playlist_action = pl_action;
        } else {
            for (win, rows) in self.stack() {
                let top = rows.start as u32;
                match win {
                    Win::Main => {}
                    Win::Equalizer => match self.equalizer_window.show(ctx, audio_engine, top) {
                        Some(EqualizerAction::Close) => self.toggle_equalizer(),
                        Some(other) => main_actions.push(eq_action_to_main(other)),
                        None => {}
                    },
                    Win::Playlist => {
                        playlist_action = self.playlist_window.show(
                            ctx,
                            top,
                            playlist_entries,
                            playlist_current,
                            playlist_selected,
                            playlist_queued,
                            playlist_display_format,
                        );
                        if matches!(playlist_action, PlaylistAction::Close) {
                            self.toggle_playlist();
                            playlist_action = PlaylistAction::None;
                        }
                    }
                }
            }
        }

        // Resize the OS viewport to fit whatever sub-windows are docked
        // below the main player. Done once per frame so both opening and
        // closing the EQ are reflected immediately. We send the cmd only
        // when the target changes — Wayland in particular is sensitive to
        // redundant resize requests.
        //
        // We must keep `min ≤ max` at every intermediate state. The window
        // starts non-resizable (main.rs pins min=max=275×116), so opening
        // the playlist would push min above the still-pinned max and trip
        // wl_surface protocol error 4 ("Invalid min/max size"). Order:
        // when growing, raise max first; when shrinking, drop min first.
        let target_size = self.target_viewport_size();
        if self.last_viewport_size != Some(target_size) {
            let growing = match self.last_viewport_size {
                Some(prev) => target_size.x > prev.x || target_size.y > prev.y,
                None => true,
            };
            if growing {
                ctx.send_viewport_cmd(egui::ViewportCommand::MaxInnerSize(target_size));
                ctx.send_viewport_cmd(egui::ViewportCommand::MinInnerSize(target_size));
            } else {
                ctx.send_viewport_cmd(egui::ViewportCommand::MinInnerSize(target_size));
                ctx.send_viewport_cmd(egui::ViewportCommand::MaxInnerSize(target_size));
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(target_size));
            self.last_viewport_size = Some(target_size);
        }

        WindowActions {
            main: main_actions,
            playlist: playlist_action,
        }
    }

    /// The windows shown in the one of the player, from top to bottom, and
    /// the rows of skin pixels they take in it.
    fn stack(&self) -> Vec<(Win, Range<f32>)> {
        let mut stack = Vec::new();
        let mut top = 0.0;
        for win in [Win::Main, Win::Equalizer, Win::Playlist] {
            if win == Win::Main || (self.is_shown(win) && !self.detached) {
                let bottom = top + self.window_size(win).y;
                stack.push((win, top..bottom));
                top = bottom;
            }
        }
        stack
    }

    /// The window at `at` in the one of the player, and where in it, in skin
    /// pixels.
    fn window_at(&self, at: Pos2) -> Option<(Win, Pos2)> {
        let at = at / self.scale;
        let (win, rows) = self
            .stack()
            .into_iter()
            .find(|(_, rows)| rows.contains(&at.y))?;
        let inside = (0.0..275.0).contains(&at.x);
        inside.then(|| (win, Pos2::new(at.x, at.y - rows.start)))
    }

    /// The size the window of the player needs, in points.
    fn target_viewport_size(&self) -> egui::Vec2 {
        let mut height = 0.0_f32;
        for (win, rows) in self.stack() {
            height = height.max(rows.end);
            if win == Win::Equalizer {
                // The open list of presets hangs below it.
                let list = self.equalizer_window.preset_menu_overlay_extra_skin();
                height = height.max(rows.end + list as f32);
            }
        }
        Vec2::new(275.0, height) * self.scale
    }

    /// Render EQ and playlist as their own OS viewports. Returns the EQ's
    /// main-window-level action (save-preset dialog) and the playlist
    /// action, mirroring the docked path.
    #[allow(clippy::too_many_arguments)]
    fn show_detached(
        &mut self,
        ctx: &egui::Context,
        audio_engine: Option<&oneamp_core::AudioEngine>,
        always_on_top: bool,
        entries: &[oneamp_core::PlaylistEntry],
        current: Option<usize>,
        selected: &std::collections::BTreeSet<usize>,
        queued: &[Option<usize>],
        display_format: &str,
    ) -> (Option<MainWindowAction>, PlaylistAction) {
        let ppp = ctx.pixels_per_point();
        let scale = self.scale;
        // Viewport rect in points for a sub-window.
        let viewport_rect = |this: &Self, win: Win| -> Option<Rect> {
            let main = this.main_pos?;
            let r = this.skin_rect(win)?;
            let min = (main + r.min.to_vec2() * ppp * scale) / ppp;
            Some(Rect::from_min_size(min, r.size() * scale))
        };
        let level = if always_on_top {
            egui::WindowLevel::AlwaysOnTop
        } else {
            egui::WindowLevel::Normal
        };
        let builder = |title: &str, spawn: Pos2, rect: Rect| {
            egui::ViewportBuilder::default()
                .with_title(title)
                .with_position(spawn)
                .with_inner_size(rect.size())
                .with_decorations(false)
                .with_resizable(false)
                .with_transparent(true)
                .with_window_level(level)
                // One taskbar entry for the player, like Winamp: Windows
                // honours `taskbar`, X11 WMs skip utility windows.
                .with_taskbar(false)
                .with_window_type(egui::X11WindowType::Utility)
        };
        let mut main_action = None;
        let mut playlist_action = PlaylistAction::None;

        if self.show_equalizer
            && let Some(mut rect) = viewport_rect(self, Win::Equalizer)
        {
            // The preset dropdown paints below the EQ floor; grow the OS
            // window so it isn't clipped.
            let overflow = self.equalizer_window.preset_menu_overlay_extra_skin();
            rect.max.y += overflow as f32 * self.scale;
            if self.spawned_at[0].is_none() {
                self.enforce_until[0] = ctx.input(|i| i.time) + 0.5;
            }
            let spawn = *self.spawned_at[0].get_or_insert(rect.min);
            let (action, closed) = ctx.show_viewport_immediate(
                egui::ViewportId::from_hash_of(EQ_VIEWPORT),
                builder("OneAmp Equalizer", spawn, rect),
                |cctx, _| {
                    self.sub_viewport_frame(cctx, Win::Equalizer, rect.size());
                    let action = self.equalizer_window.show(cctx, audio_engine, 0);
                    (action, cctx.input(|i| i.viewport().close_requested()))
                },
            );
            match action {
                Some(EqualizerAction::Close) => self.show_equalizer = false,
                Some(other) => main_action = Some(eq_action_to_main(other)),
                None => {}
            }
            if closed {
                self.show_equalizer = false;
            }
        }

        if self.show_playlist
            && let Some(rect) = viewport_rect(self, Win::Playlist)
        {
            if self.spawned_at[1].is_none() {
                self.enforce_until[1] = ctx.input(|i| i.time) + 0.5;
            }
            let spawn = *self.spawned_at[1].get_or_insert(rect.min);
            let (action, closed) = ctx.show_viewport_immediate(
                egui::ViewportId::from_hash_of(PL_VIEWPORT),
                builder("OneAmp Playlist", spawn, rect),
                |cctx, _| {
                    self.sub_viewport_frame(cctx, Win::Playlist, rect.size());
                    let action = self.playlist_window.show(
                        cctx,
                        0,
                        entries,
                        current,
                        selected,
                        queued,
                        display_format,
                    );
                    (action, cctx.input(|i| i.viewport().close_requested()))
                },
            );
            if matches!(action, PlaylistAction::Close) || closed {
                self.show_playlist = false;
            } else {
                playlist_action = action;
            }
        }
        if !self.show_equalizer {
            self.spawned_at[0] = None;
        }
        if !self.show_playlist {
            self.spawned_at[1] = None;
        }
        self.snap_settled_windows(ctx);
        (main_action, playlist_action)
    }

    /// Per-frame bookkeeping inside a detached sub-window: keep its
    /// render scale on the player's, route soft focus, forward keys to
    /// the root viewport and drive title-bar drags.
    fn sub_viewport_frame(&mut self, cctx: &egui::Context, win: Win, size: Vec2) {
        // The window may have been created before the render scale
        // settled, and the builder only re-sends a size when it changes:
        // enforce the size in points against what the OS reports.
        let actual = cctx.input(|i| i.viewport().inner_rect.map(|r| r.size()));
        if actual.is_some_and(|a| (a - size).length() > 0.5) {
            cctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size));
        }
        let (pressed, keys, modifiers, drops) = cctx.input(|i| {
            let keys: Vec<egui::Event> = i
                .events
                .iter()
                .filter(|e| matches!(e, egui::Event::Key { .. }))
                .cloned()
                .collect();
            let drops: Vec<std::path::PathBuf> = i
                .raw
                .dropped_files
                .iter()
                .filter_map(|f| f.path.clone())
                .collect();
            (i.pointer.primary_pressed(), keys, i.modifiers, drops)
        });
        self.forwarded_drops.extend(drops);
        if pressed {
            self.active = win;
        }
        if !keys.is_empty() {
            self.forwarded_keys.extend(keys);
            self.forwarded_modifiers = modifiers;
            cctx.request_repaint_of(egui::ViewportId::ROOT);
        }
        self.track_sub_window(cctx, win);
        if let Some(at) = cctx.input(|i| i.pointer.latest_pos()) {
            let area = self.hot_area(win, at / self.scale);
            let skin = self.main_window.skin();
            self.cursor_overlay.paint(cctx, skin, area);
        }
    }

    pub fn take_forwarded_drops(&mut self) -> Vec<std::path::PathBuf> {
        std::mem::take(&mut self.forwarded_drops)
    }

    /// Replay key events captured by detached sub-windows into the root
    /// viewport's input, so the app's keyboard handling (which reads the
    /// root context) sees them. Call at the top of the frame.
    pub fn inject_forwarded_input(&mut self, ctx: &egui::Context) {
        if self.forwarded_keys.is_empty() {
            return;
        }
        let keys = std::mem::take(&mut self.forwarded_keys);
        let modifiers = self.forwarded_modifiers;
        ctx.input_mut(|i| {
            i.modifiers = modifiers;
            i.events.extend(keys);
        });
    }

    /// In skin pixels.
    fn window_size(&self, win: Win) -> Vec2 {
        match win {
            Win::Main => self.main_window.size(),
            Win::Equalizer => Vec2::new(275.0, EqualizerWindow::HEIGHT as f32),
            Win::Playlist => Vec2::new(275.0, self.playlist_window.height_skin() as f32),
        }
    }

    fn is_shown(&self, win: Win) -> bool {
        match win {
            Win::Main => true,
            Win::Equalizer => self.show_equalizer,
            Win::Playlist => self.show_playlist,
        }
    }

    /// Offset of a sub-window relative to main, in skin pixels; defaults
    /// reproduce the docked stack (EQ under main, playlist under EQ when
    /// it's open).
    fn offset(&self, win: Win) -> Vec2 {
        let below_main = self.main_window.size().y;
        match win {
            Win::Main => Vec2::ZERO,
            Win::Equalizer => self.offsets[0].unwrap_or(Vec2::new(0.0, below_main)),
            Win::Playlist => self.offsets[1].unwrap_or_else(|| {
                let below_eq = if self.show_equalizer {
                    EqualizerWindow::HEIGHT as f32
                } else {
                    0.0
                };
                Vec2::new(0.0, below_main + below_eq)
            }),
        }
    }

    /// Rect of a visible window in skin pixels, relative to the main
    /// window's top-left. `None` when hidden.
    fn skin_rect(&self, win: Win) -> Option<Rect> {
        self.is_shown(win)
            .then(|| Rect::from_min_size(self.offset(win).to_pos2(), self.window_size(win)))
    }

    fn skin_rects(&self) -> [Option<Rect>; 3] {
        [
            self.skin_rect(Win::Main),
            self.skin_rect(Win::Equalizer),
            self.skin_rect(Win::Playlist),
        ]
    }

    /// Screen position (points of `vctx`) where `win` belongs.
    fn target_points(&self, vctx: &egui::Context, win: Win) -> Option<Pos2> {
        let ppp = vctx.pixels_per_point();
        let main = self.main_pos?;
        Some((main + self.offset(win) * ppp * self.scale) / ppp)
    }

    /// True when `local` (window-local points) is on a draggable part of
    /// a sub-window's title bar, i.e. not on its close button.
    fn in_drag_strip(&self, win: Win, local: Pos2) -> bool {
        let s = self.scale;
        let (x, y) = (local.x / s, local.y / s);
        match win {
            Win::Main => false,
            Win::Equalizer => y < 14.0 && x < 264.0,
            Win::Playlist => y < 20.0 && x < 254.0,
        }
    }

    fn viewport_id(win: Win) -> egui::ViewportId {
        match win {
            Win::Equalizer => egui::ViewportId::from_hash_of(EQ_VIEWPORT),
            Win::Playlist => egui::ViewportId::from_hash_of(PL_VIEWPORT),
            Win::Main => egui::ViewportId::ROOT,
        }
    }

    /// Main window moved (by the WM, from its own title-bar drag): carry
    /// the windows docked to it along and leave the others in place.
    fn track_main_window(&mut self, ctx: &egui::Context) {
        let ppp = ctx.pixels_per_point();
        let px_per_skin = ppp * self.scale;
        let (outer, now) = ctx.input(|i| (i.viewport().outer_rect.map(|r| r.min), i.time));
        let Some(m) = outer.map(|o| (o.to_vec2() * ppp).to_pos2()) else {
            return;
        };
        if let Some(prev) = self.main_pos
            && (m - prev).length() > 0.5
        {
            let delta_skin = (m - prev) / px_per_skin;
            self.main_pos = Some(m);
            let group = layout::docked_group(&self.skin_rects(), 0);
            for sub in [Win::Equalizer, Win::Playlist] {
                let k = sub as usize - 1;
                if group.contains(&(sub as usize)) {
                    if let Some(p) = self.target_points(ctx, sub) {
                        ctx.send_viewport_cmd_to(
                            Self::viewport_id(sub),
                            egui::ViewportCommand::OuterPosition(p),
                        );
                    }
                    self.enforce_until[k] = now + 0.3;
                } else {
                    self.offsets[k] = Some(self.offset(sub) - delta_skin);
                }
            }
            self.moved_at[0] = Some(now);
        }
        self.main_pos = Some(m);
    }

    /// Inside a sub-window's viewport: start a WM move from its title
    /// bar, and pick up where the user left it.
    fn track_sub_window(&mut self, cctx: &egui::Context, win: Win) {
        let (pressed, down, pointer, outer, now) = cctx.input(|i| {
            (
                i.pointer.primary_pressed(),
                i.pointer.primary_down(),
                i.pointer.latest_pos(),
                i.viewport().outer_rect.map(|r| r.min),
                i.time,
            )
        });
        if pressed
            && let Some(p) = pointer
            && self.in_drag_strip(win, p)
        {
            self.title_press = Some((win, p));
        }
        if let Some((w, start)) = self.title_press
            && w == win
        {
            if !down {
                self.title_press = None;
            } else if pointer.is_some_and(|p| (p - start).length() > 2.0) {
                self.title_press = None;
                cctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
            }
        }
        let k = win as usize - 1;
        let ppp = cctx.pixels_per_point();
        let px_per_skin = ppp * self.scale;
        if let (Some(c), Some(m)) = (outer, self.main_pos) {
            let offset = ((c.to_vec2() * ppp).to_pos2() - m) / px_per_skin;
            if (offset - self.offset(win)).length() * px_per_skin <= 1.0 {
                return;
            }
            if now < self.enforce_until[k] {
                if let Some(p) = self.target_points(cctx, win) {
                    cctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(p));
                }
            } else {
                self.offsets[k] = Some(offset);
                self.moved_at[win as usize] = Some(now);
            }
        }
    }

    /// Once a moved window has been still for a moment, pull it onto any
    /// edge within `layout::SNAP_DISTANCE` skin pixels. Main snaps with
    /// its docked group; the group then follows through
    /// `track_main_window`.
    fn snap_settled_windows(&mut self, ctx: &egui::Context) {
        const SNAP_SETTLE: f64 = 0.15;
        let now = ctx.input(|i| i.time);
        for win in [Win::Main, Win::Equalizer, Win::Playlist] {
            let idx = win as usize;
            if self.moved_at[idx].is_none_or(|t| now - t < SNAP_SETTLE) {
                continue;
            }
            self.moved_at[idx] = None;
            let rects = self.skin_rects();
            let group = if win == Win::Main {
                layout::docked_group(&rects, 0)
            } else {
                vec![idx]
            };
            let moving: Vec<Rect> = group.iter().filter_map(|&g| rects[g]).collect();
            let others: Vec<Rect> = (0..3)
                .filter(|g| !group.contains(g))
                .filter_map(|g| rects[g])
                .collect();
            let snap = layout::snap_offset(&moving, &others, None);
            if snap == Vec2::ZERO {
                continue;
            }
            match win {
                Win::Main => {
                    if let Some(m) = self.main_pos {
                        let ppp = ctx.pixels_per_point();
                        let p = (m + snap * ppp * self.scale) / ppp;
                        ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(p));
                    }
                }
                Win::Equalizer | Win::Playlist => {
                    let k = idx - 1;
                    self.offsets[k] = Some(self.offset(win) + snap);
                    if let Some(p) = self.target_points(ctx, win) {
                        ctx.send_viewport_cmd_to(
                            Self::viewport_id(win),
                            egui::ViewportCommand::OuterPosition(p),
                        );
                    }
                    self.enforce_until[k] = now + 0.3;
                }
            }
        }
    }

    /// Whether EQ and playlist live in their own OS windows.
    pub fn is_detached(&self) -> bool {
        self.detached
    }

    pub fn set_detached(&mut self, on: bool) {
        if self.detached != on {
            self.detached = on;
            if on {
                self.show_hidden();
            }
            self.spawned_at = [None, None];
            self.last_viewport_size = None;
        }
    }

    /// Sub-window offsets relative to main, `[equalizer, playlist]`, for
    /// persistence. `None` = docked default.
    pub fn subwindow_offsets(&self) -> [Option<[f32; 2]>; 2] {
        self.offsets.map(|o| o.map(|v| [v.x, v.y]))
    }

    /// Restore saved offsets. Anything farther than a screen away from
    /// main (saved on a monitor that's gone) falls back to the docked
    /// default so the window can't come back off-screen.
    pub fn set_subwindow_offsets(&mut self, offsets: [Option<[f32; 2]>; 2]) {
        const MAX_OFFSET: f32 = 2000.0;
        self.offsets = offsets.map(|o| {
            o.map(|[x, y]| Vec2::new(x, y))
                .filter(|v| v.x.abs() < MAX_OFFSET && v.y.abs() < MAX_OFFSET)
        });
    }

    /// Current playlist height in skin pixels, for persistence.
    pub fn playlist_height(&self) -> u32 {
        self.playlist_window.full_height_skin()
    }

    pub fn set_playlist_height(&mut self, h: u32) {
        self.playlist_window.set_full_height_skin(h);
    }

    /// Points per skin pixel. The player is magnified here rather than
    /// through egui's zoom, which is global to every viewport: dialogs
    /// render at native size without shrinking the player.
    pub fn set_scale(&mut self, scale: f32) {
        if (self.scale - scale).abs() < 0.001 {
            return;
        }
        self.scale = scale;
        self.main_window.set_scale(scale);
        self.playlist_window.set_scale(scale);
        self.equalizer_window.set_scale(scale);
        self.last_viewport_size = None;
    }

    pub fn toggle_playlist(&mut self) {
        self.set_playlist_visible(!self.show_playlist);
    }

    pub fn is_playlist_visible(&self) -> bool {
        self.show_playlist
    }

    pub fn set_playlist_visible(&mut self, on: bool) {
        self.show_playlist = on;
        self.hidden_by_mini[1] = false;
    }

    pub fn toggle_equalizer(&mut self) {
        self.set_equalizer_visible(!self.show_equalizer);
    }

    pub fn is_equalizer_visible(&self) -> bool {
        self.show_equalizer
    }

    pub fn set_equalizer_visible(&mut self, on: bool) {
        self.show_equalizer = on;
        self.hidden_by_mini[0] = false;
    }

    /// Whether equalizer and playlist are open, be they hidden by the mini
    /// mode, for persistence.
    pub fn open_windows(&self) -> [bool; 2] {
        [
            self.show_equalizer || self.hidden_by_mini[0],
            self.show_playlist || self.hidden_by_mini[1],
        ]
    }

    pub fn is_mini(&self) -> bool {
        self.main_window.is_mini()
    }

    /// The mini mode begins with the strip of the main window alone: the
    /// windows below it are hidden until it is left, or opened there.
    /// Windows of their own stay where they are, except those that touch the
    /// main window from below, which follow its edge.
    pub fn set_mini(&mut self, on: bool, ctx: &egui::Context) {
        if on == self.is_mini() {
            return;
        }
        let rects = self.skin_rects();
        let before = self.main_window.size().y;
        self.main_window.set_mini(on);
        if !self.detached {
            if on {
                self.hidden_by_mini = [self.show_equalizer, self.show_playlist];
                (self.show_equalizer, self.show_playlist) = (false, false);
            } else {
                self.show_hidden();
            }
            return;
        }
        let moved = Vec2::new(0.0, self.main_window.size().y - before);
        let attached = layout::docked_group(&rects, 0);
        for win in [Win::Equalizer, Win::Playlist] {
            let k = win as usize - 1;
            let below = rects[k + 1].is_some_and(|rect| rect.min.y > before - 1.0);
            if !below || !attached.contains(&(win as usize)) {
                continue;
            }
            self.offsets[k] = self.offsets[k].map(|offset| offset + moved);
            self.enforce_until[k] = ctx.input(|i| i.time) + 0.5;
        }
    }

    fn show_hidden(&mut self) {
        let [equalizer, playlist] = std::mem::take(&mut self.hidden_by_mini);
        self.show_equalizer |= equalizer;
        self.show_playlist |= playlist;
    }

    /// Briefly highlight the EQ band the user picked by Shift+clicking
    /// the spectrum visualiser. The paint code reads
    /// `flash_band` and renders a glow around that slider for ~1.5 s.
    /// Idempotent — calling it again resets the timer.
    pub fn flash_eq_band(&mut self, band: usize) {
        self.equalizer_window.flash_band(band);
    }

    /// Borrow the main window so the app can poke at its visualiser mode
    /// for persistence. Kept narrow on purpose — most app-level concerns
    /// go through `MainWindowAction` instead.
    pub fn main_window_mut(&mut self) -> &mut WszMainWindow {
        &mut self.main_window
    }

    /// Borrow the active skin. Used by sub-viewport dialogs to derive
    /// their painted title-bar palette and body theme without cloning
    /// the skin or duplicating ownership on `OneAmpApp`.
    pub fn active_skin(&self) -> &WszSkin {
        self.main_window.skin()
    }

    /// Snapshot of the EQ window's currently-applied preset name, if
    /// any. Returns `None` when the EQ has been edited manually since
    /// the last preset apply, when no EQ window exists (shouldn't
    /// happen post-init), or when the user hasn't picked a preset
    /// this session. Polled by the app each frame so the persisted
    /// `EqualizerConfig::current_preset` field stays in sync.
    pub fn equalizer_current_preset(&self) -> Option<&str> {
        self.equalizer_window.current_preset()
    }

    /// Push the persisted preset name back into the EQ window at
    /// boot. Mirrors what was saved last session so the dropdown's
    /// "currently selected" indicator survives a relaunch.
    pub fn set_equalizer_current_preset(&mut self, name: Option<String>) {
        self.equalizer_window.set_current_preset(name);
    }

    /// What the title display of the main window shows.
    pub fn set_title(&mut self, title: String) {
        self.main_window.set_title(title);
    }

    /// Mirror the app-owned EQ AUTO state onto the AUTO button.
    pub fn set_eq_auto(&mut self, on: bool) {
        self.equalizer_window.set_auto(on);
    }

    /// Which window's key bindings apply: the soft-focused visible one.
    pub fn focused_scope(&self) -> crate::app::keymap::Scope {
        use crate::app::keymap::Scope;
        match self.active {
            Win::Playlist if self.show_playlist => Scope::Playlist,
            Win::Equalizer if self.show_equalizer => Scope::Equalizer,
            _ => Scope::Global,
        }
    }

    /// Scroll the playlist so row `idx` is visible on its next paint.
    pub fn scroll_playlist_to(&mut self, idx: usize) {
        self.playlist_window.ensure_visible = Some(idx);
    }

    /// Dress every window in another skin.
    pub fn set_skin(&mut self, skin: WszSkin) {
        let skin = Arc::new(skin);
        self.main_window.set_skin(skin.clone());
        self.playlist_window.set_skin(skin.clone());
        self.equalizer_window.set_skin(skin);
        // Cursor textures captured a previous skin's bitmaps — drop them
        // so the next paint rebuilds from the new skin's `.cur` files.
        self.cursor_overlay.clear();
    }

    /// What is at `at` in a window, in skin pixels, for its cursor. Places
    /// without one of their own are `Normal`.
    fn hot_area(&self, win: Win, at: Pos2) -> HotArea {
        let (x, y) = (at.x as i32, at.y as i32);
        match win {
            Win::Main => self.main_window.hot_area(at),
            Win::Equalizer => eq_window_hot_area(x, y),
            Win::Playlist => playlist_window_hot_area(x, y, self.playlist_window.height_skin()),
        }
    }

    /// Hide the system cursor (when the skin ships any `.cur`) and paint
    /// the matching sprite at the pointer position. Called once per
    /// frame, after `collect_actions`, so the cursor sits on top of every
    /// window's content. No-op when the active skin has no cursors —
    /// the user keeps their OS arrow.
    pub fn paint_cursor(&mut self, ctx: &egui::Context) {
        if self.main_window.skin().cursors.is_empty() {
            return;
        }
        let pointer = match ctx.input(|i| i.pointer.latest_pos()) {
            Some(p) => p,
            None => return,
        };
        let area = self
            .window_at(pointer)
            .map_or(HotArea::Normal, |(win, at)| self.hot_area(win, at));
        let skin = self.main_window.skin();
        self.cursor_overlay.paint(ctx, skin, area);
    }
}

/// EQ-window actions the app handles, in the shared action vocabulary.
fn eq_action_to_main(a: EqualizerAction) -> MainWindowAction {
    use EqualizerAction as E;
    match a {
        E::SaveAsUserPreset => MainWindowAction::OpenSavePresetDialog,
        E::ToggleAuto => MainWindowAction::ToggleEqAuto,
        E::SaveAutoPreset => MainWindowAction::SaveEqAutoPreset,
        E::RemoveAutoPreset => MainWindowAction::RemoveEqAutoPreset,
        // Close is handled by the coordinator itself.
        E::Close => MainWindowAction::ToggleEqualizer,
    }
}

/// Pick a `HotArea` for a pointer at sub-window-local `(x, y)` inside the
/// equalizer window.
fn eq_window_hot_area(x: i32, y: i32) -> HotArea {
    if hit(x, y, 264, 3, 9, 9) {
        return HotArea::EqClose;
    }
    // Title bar drag area.
    if (0..14).contains(&y) {
        return HotArea::EqTitle;
    }
    // 11 vertical sliders (preamp + 10 bands) at y=38..101, 14×63 each.
    let track_x: [u32; 11] = [21, 78, 96, 114, 132, 150, 168, 186, 204, 222, 240];
    if (38..101).contains(&y) {
        for &tx in track_x.iter() {
            if hit(x, y, tx, 38, 14, 63) {
                return HotArea::EqSlid;
            }
        }
    }
    HotArea::EqNormal
}

/// Pick a `HotArea` for a pointer at sub-window-local `(x, y)` inside the
/// playlist window. `pl_h` is the current dynamic height in skin space —
/// the resize handle sits at (`pl_h - 27`, 257) once the user pulls the
/// window taller.
fn playlist_window_hot_area(x: i32, y: i32, pl_h: u32) -> HotArea {
    if hit(x, y, 275 - 11, 3, 9, 9) {
        return HotArea::PClose;
    }
    // Title bar (top 20 px including the cornerpieces).
    if (0..20).contains(&y) {
        return HotArea::PTBar;
    }
    let body_bot = pl_h.saturating_sub(38) as i32;
    let resize_y = body_bot + (89 - 72);
    if hit(x, y, 257, resize_y as u32, 19, 21) {
        return HotArea::PSize;
    }
    // Scroll groove on the right side, between title and bottom bars.
    if hit(x, y, 260, 20, 8, pl_h.saturating_sub(58)) {
        return HotArea::PVScroll;
    }
    HotArea::PNormal
}

/// True if `(x, y)` falls inside the rect `(rx..rx+w, ry..ry+h)`.
fn hit(x: i32, y: i32, rx: u32, ry: u32, w: u32, h: u32) -> bool {
    let rx = rx as i32;
    let ry = ry as i32;
    x >= rx && x < rx + w as i32 && y >= ry && y < ry + h as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn another_skin_changes_nothing_else() {
        use crate::wsz_ui::main_window::VisualizerMode::Oscilloscope;
        let skin = WszSkin::synthetic_default();
        let mut w =
            WszWindowCoordinator::with_initial(skin.clone(), 1.0, false, &[3.0; 10], -1.5, true);
        w.set_equalizer_current_preset(Some("Mine".into()));
        w.main_window.set_visualizer_mode(Oscilloscope);
        w.set_playlist_height(290);

        let mut other = skin;
        other.metadata.name = "Other".into();
        w.set_skin(other);
        assert_eq!(w.active_skin().metadata.name, "Other");
        assert_eq!(w.equalizer_current_preset(), Some("Mine"));
        assert_eq!(w.main_window.visualizer_mode(), Oscilloscope);
        assert_eq!(w.playlist_height(), 290);
    }

    #[test]
    fn the_mini_mode_hides_the_windows_below_until_it_is_left() {
        let ctx = egui::Context::default();
        let skin = WszSkin::synthetic_default();
        let mut w = WszWindowCoordinator::with_initial(skin, 2.0, true, &[0.0; 10], 0.0, true);
        w.set_equalizer_visible(true);
        w.set_playlist_visible(true);
        assert_eq!(w.target_viewport_size(), Vec2::new(550.0, 928.0));
        assert_eq!(
            w.window_at(Pos2::new(20.0, 240.0)).unwrap().0,
            Win::Equalizer
        );

        w.set_mini(true, &ctx);
        assert_eq!(w.target_viewport_size(), Vec2::new(550.0, 28.0));
        assert_eq!(w.open_windows(), [true, true]);
        // Opened and closed there.
        w.toggle_playlist();
        assert_eq!(w.target_viewport_size(), Vec2::new(550.0, 492.0));
        let (win, at) = w.window_at(Pos2::new(20.0, 30.0)).unwrap();
        assert_eq!((win, at), (Win::Playlist, Pos2::new(10.0, 1.0)));
        w.toggle_playlist();
        assert_eq!(w.open_windows(), [true, false]);

        w.set_mini(false, &ctx);
        assert_eq!((w.show_equalizer, w.show_playlist), (true, false));
    }

    #[test]
    fn windows_attached_below_follow_the_edge_of_the_mini_mode() {
        let ctx = egui::Context::default();
        let skin = WszSkin::synthetic_default();
        let mut w = WszWindowCoordinator::with_initial(skin, 1.0, true, &[0.0; 10], 0.0, true);
        w.set_detached(true);
        w.set_equalizer_visible(true);
        w.set_playlist_visible(true);
        // The equalizer below, the playlist at the right.
        w.set_subwindow_offsets([Some([0.0, 116.0]), Some([275.0, 0.0])]);
        w.set_mini(true, &ctx);
        assert_eq!(w.offset(Win::Equalizer), Vec2::new(0.0, 14.0));
        assert_eq!(w.offset(Win::Playlist), Vec2::new(275.0, 0.0));
        assert_eq!((w.show_equalizer, w.show_playlist), (true, true));
        w.set_mini(false, &ctx);
        assert_eq!(w.offset(Win::Equalizer), Vec2::new(0.0, 116.0));
    }
}
