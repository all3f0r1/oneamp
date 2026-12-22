mod input;
mod mini;
mod paint;
mod spots;

use super::components::{
    Clock, MainMenu, MenuContext, Slider, TitleScroller, Visualizer, menu_items,
};
use super::renderer::WszRenderer;
use crate::audio::Transport;
use egui::{Context, Pos2, Vec2};
use oneamp_core::wsz::skin::WszSkin;
use oneamp_core::{AudioEngine, AudioEvent, RepeatMode};
use spots::Spot;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How long the mini mode shows what was just set.
const NOTICE: Duration = Duration::from_millis(1200);

/// What the visualizer shows. A click on it goes on to the next one, as in
/// Winamp.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VisualizerMode {
    Spectrum,
    Oscilloscope,
    /// Levels of the left and right channels.
    PeakMeter,
    Off,
}

impl VisualizerMode {
    fn next(self) -> Self {
        match self {
            Self::Spectrum => Self::Oscilloscope,
            Self::Oscilloscope => Self::PeakMeter,
            Self::PeakMeter => Self::Off,
            Self::Off => Self::Spectrum,
        }
    }
}

/// Actions emitted by the main window that the application must handle
/// (because they require state outside the window itself, like the playlist).
#[derive(Debug, Clone)]
pub enum MainWindowAction {
    Transport(Transport),
    /// Go to this place of the track, in seconds.
    Seek(f32),
    /// Go this many seconds further, or back.
    SeekBy(f32),
    /// 1.0 is the level the files have.
    SetVolume(f32),
    /// To the next multiple of this many percent, up or down.
    StepVolume(f32),
    ToggleMute,
    /// From -1.0, left, to 1.0, right.
    SetBalance(f32),
    /// To the next multiple of this many percent, to the right or left.
    StepBalance(f32),
    /// Open a file dialog to add and play a track (Eject button).
    OpenFile,
    /// Open a folder picker and append every audio file found inside
    /// (recursive, depth-capped) to the playlist. Triggered from the
    /// clutterbar Options menu or from `Shift+L` / `Ctrl+Shift+O`.
    OpenFolder,
    /// To the mini mode, in which the main window is its title bar only, and
    /// back.
    ToggleMini,
    /// Show the About dialog (clicking the About hot area).
    ShowAbout,
    /// Flip shuffle on/off (Shuffle toggle).
    ToggleShuffle,
    /// Cycle repeat mode (Off → All → One → Off).
    CycleRepeat,
    /// Toggle equalizer window (EQ toggle).
    ToggleEqualizer,
    /// Toggle playlist window (PL toggle).
    TogglePlaylist,
    /// Switch between the docked single-window stack and detached,
    /// magnetically snapping EQ / playlist windows.
    ToggleDetachedWindows,
    /// Toggle "Always on Top" — the app sends the matching
    /// `ViewportCommand::WindowLevel` and persists the new state.
    ToggleAlwaysOnTop,
    /// Toggle equal-power crossfade between same-format tracks. The app
    /// flips the persisted flag and pushes `SetCrossfade(enabled,
    /// duration)` through to the audio engine.
    ToggleCrossfade,
    /// Arm or disarm "stop after current". When armed, the next
    /// `AudioEvent::Finished` is intercepted before the playlist auto-
    /// advance and the engine is sent `Stop` instead. Any user-initiated
    /// playback action (Play, Next, Previous, double-click in the
    /// playlist, …) silently disarms the flag — the user clearly wants
    /// to keep playing.
    ToggleStopAfterCurrent,
    /// Enable / disable "resume long files" — the app stashes a
    /// playback position for any file longer than
    /// `RESUME_MIN_DURATION_SECS` and seeks back to it the next time
    /// the file loads. Persisted via `AppConfig::resume_long_files`.
    ToggleResumeLongFiles,
    /// Shift+click on the spectrum visualiser opens the EQ window
    /// pre-focused on the band whose centre frequency is closest to
    /// the clicked x position. The band is in `0..10` (EQ_FREQUENCIES
    /// order: 31.5 Hz → 16 kHz). The window's `flash_band` paints a
    /// brief glow on that band so the user sees which one was picked.
    OpenEqualizerAtBand(usize),
    /// User clicked "Save as preset…" in the EQ window's PRESETS
    /// dropdown. The app opens the `PresetNameDialog`; on accept it
    /// pushes the new preset into `PresetManager` and refreshes the
    /// EQ window's user-preset list.
    OpenSavePresetDialog,
    /// Flip EQ AUTO: apply the playing track's auto-load preset, or go
    /// back to the global curve.
    ToggleEqAuto,
    /// Tie the current EQ curve to the playing track (auto-load).
    SaveEqAutoPreset,
    /// Forget the playing track's auto-load preset.
    RemoveEqAutoPreset,
    /// Pick the ReplayGain reference (Off / Track / Album / Auto).
    SetReplayGainMode(oneamp_core::ReplayGainMode),
    /// Audio → ReplayGain → "Analyze untagged files": measure playlist
    /// files that carry no ReplayGain tags, in the background.
    AnalyzeReplayGain,
    /// Toggle stereo→mono downmix (Audio → Mono). The app flips the
    /// persisted flag and pushes `SetMono` to the engine.
    ToggleMono,
    /// Toggle volume-dependent loudness compensation. The app flips
    /// the persisted flag and pushes `SetLoudnessEnabled` through to
    /// the audio engine.
    ToggleLoudness,
    /// Move the playback to another output device, at once. `None` means
    /// "host default"; `Some(name)` matches a row from
    /// `oneamp_core::list_output_devices`.
    SelectOutputDevice(Option<String>),
    /// Toggle the per-track `org.freedesktop.Notifications` toast. The app
    /// flips the persisted flag; no engine command — the notifier reads
    /// the flag directly when an `AudioEvent::TrackLoaded` arrives.
    ToggleTrackNotifications,
    /// User picked an entry from the "Recent files" section of the
    /// Options menu — open and play that file. The path is the absolute
    /// path the file was originally played from.
    PlayRecent(PathBuf),
    /// Load an M3U playlist from disk (Fichier menu).
    LoadPlaylist,
    /// Save the current playlist to an M3U on disk (Fichier menu).
    SavePlaylist,
    /// Empty the current playlist and stop playback.
    ClearPlaylist,
    /// User picked one of the integer UI-scale presets from the Affichage
    /// → Échelle submenu. `None` falls back to the DPI-derived auto
    /// heuristic; `Some(n)` forces a specific `pixels_per_point` value.
    SetUserScale(Option<f32>),
    /// Winamp's double size (`D` of the strip on the left): twice the scale
    /// that fits the display, or back to it.
    ToggleDoubleSize,
    /// User picked a visualizer mode from the Affichage → Visualiseur
    /// submenu. Same enum as the click-cycle on the visualizer zone.
    SetVisualizerMode(VisualizerMode),
    /// Toggle the spectrum analyzer's floating peak-hold marker.
    SetSpectrumPeakHold(bool),
    /// Set the spectrum analyzer's peak-fall speed.
    SetSpectrumFalloff(crate::wsz_ui::components::visualizer::FalloffSpeed),
    /// Set the oscilloscope render style (Lines / Dots / Solid).
    SetOscilloscopeStyle(crate::wsz_ui::components::visualizer::OscilloscopeStyle),
    /// User picked a sleep-timer duration from the Audio → Sleep timer
    /// submenu. `None` cancels the active timer; `Some(min)` arms a
    /// fresh one ending `min` minutes from now.
    SetSleepTimer(Option<u32>),
    /// Manual update check from the Aide menu. Same path as the
    /// startup `UpdateChecker` but ignores the dedup so the user can
    /// re-verify after they explicitly asked.
    CheckForUpdates,
    /// Open the WSZ skin picker dialog (Affichage menu). Same UX as
    /// pressing `Alt+S`.
    PickSkin,
    /// Toggle the hotkey cheat-sheet overlay (Aide menu, F1 parity).
    ShowHotkeys,
    /// Open the Preferences window (Ctrl+P).
    ShowPreferences,
    /// Open the Jump to file box (J / F3).
    JumpToFile,
    /// Reopen the first-launch welcome screen on demand. Originally a
    /// one-shot first-run-only viewport; surfaced under Help once we
    /// learned that users with existing configs had no way to access
    /// the centralised lang / scale / skin / default-player setup
    /// without manually flipping `first_run` in the config JSON.
    ShowWelcome,
    /// Close the app from the Lecteur menu — `ViewportCommand::Close`.
    Quit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PlayState {
    Stopped,
    Playing,
    /// Playing, but waiting for data.
    Buffering,
    Paused,
}

/// What is in the file that plays, for the small displays. 0: not known.
#[derive(Debug, Clone, Copy, Default)]
struct Format {
    kbps: u32,
    hertz: u32,
    channels: u16,
}

impl Format {
    /// In full: the displays have no room for all of it.
    fn describe(&self) -> String {
        let mut parts = Vec::new();
        if self.kbps > 0 {
            parts.push(format!("{} kbps", self.kbps));
        }
        if self.hertz > 0 {
            parts.push(format!("{} kHz", self.hertz as f32 / 1000.0));
        }
        match self.channels {
            0 => {}
            1 => parts.push("mono".to_string()),
            2 => parts.push("stereo".to_string()),
            n => parts.push(format!("{n} channels")),
        }
        parts.join(", ")
    }
}

pub struct WszMainWindow {
    renderer: WszRenderer,
    mini: bool,
    /// Where the button of the mouse went down, until it comes up.
    pressed: Option<Spot>,
    /// The same for the right button, in skin pixels.
    right_pressed: Option<Pos2>,
    position_slider: Slider,
    volume_slider: Slider,
    balance_slider: Slider,
    wheel: super::Wheel,
    clock: Clock,
    play_state: PlayState,
    format: Option<Format>,
    visualizer: Visualizer,
    title_scroller: TitleScroller,
    /// Shown for a moment in place of the time in mini mode, where there is
    /// no title display.
    notice: Option<(String, Instant)>,
    /// Last volume and mute, and balance, heard of: a change is announced
    /// in the title display.
    volume: Option<(f32, bool)>,
    balance: Option<f32>,
    /// Changed with a click on it, as in Winamp.
    visualizer_mode: VisualizerMode,
    main_menu: MainMenu,
    menu_context: Option<MenuContext>,
    /// Soft-focus flag pushed in by the coordinator: the OS only knows about
    /// the shared viewport, so this is how main goes "inactive" when the user
    /// clicks into the EQ or playlist sub-area.
    soft_focused: bool,
    /// When false, the OS provides window chrome — the in-skin drag handler
    /// must stay off, otherwise its `StartDrag` fights the compositor and
    /// traps the pointer in a perpetual move loop.
    custom_chrome: bool,
}

impl WszMainWindow {
    /// Points per skin pixel.
    pub fn set_scale(&mut self, scale: f32) {
        self.renderer.set_scale(scale);
    }

    /// Dress the window in another skin; everything it shows stays.
    pub fn set_skin(&mut self, skin: Arc<WszSkin>) {
        self.renderer.set_skin(skin);
    }

    pub fn new(skin: Arc<WszSkin>, scale: f32, custom_chrome: bool) -> Self {
        Self {
            renderer: WszRenderer::new(skin, scale),
            mini: false,
            pressed: None,
            right_pressed: None,
            position_slider: Slider::position(),
            volume_slider: Slider::volume(),
            balance_slider: Slider::balance(),
            wheel: Default::default(),
            clock: Clock::default(),
            play_state: PlayState::Stopped,
            format: None,
            visualizer: Visualizer::default(),
            title_scroller: TitleScroller::new(),
            notice: None,
            volume: None,
            balance: None,
            visualizer_mode: VisualizerMode::Spectrum,
            main_menu: MainMenu::default(),
            menu_context: None,
            // Start focused — fresh launch should show the active titlebar
            // until the user clicks into a docked sub-window.
            soft_focused: true,
            custom_chrome,
        }
    }

    /// Borrow the active skin so the coordinator can pass it to the cursor
    /// overlay (and any other consumer that needs it without owning a
    /// separate copy).
    pub fn skin(&self) -> &WszSkin {
        self.renderer.get_skin()
    }

    pub fn show(
        &mut self,
        ctx: &Context,
        audio_engine: Option<&AudioEngine>,
    ) -> Vec<MainWindowAction> {
        // It stands still during a pause.
        if let Some(engine) = audio_engine
            && self.visualizer_mode != VisualizerMode::Off
            && matches!(self.play_state, PlayState::Playing | PlayState::Buffering)
        {
            self.visualizer.update(&engine.visuals());
        }

        let size = self.size() * self.renderer.get_scale();
        egui::Area::new(egui::Id::new("wsz_main_window"))
            .fixed_pos(Pos2::ZERO)
            .order(egui::Order::Middle)
            .show(ctx, |ui| {
                ui.set_min_size(size);
                ui.set_max_size(size);
                let offset = ui.max_rect().min;
                let mut actions = Vec::new();
                self.handle_input(ui, offset, &mut actions);
                self.paint(ui, offset, audio_engine.is_none());
                actions.extend(self.show_menu(ctx));
                self.render_tips(ui, offset);
                actions
            })
            .inner
    }

    /// In skin pixels.
    pub fn size(&self) -> Vec2 {
        Vec2::new(275.0, if self.mini { 14.0 } else { 116.0 })
    }

    pub fn is_mini(&self) -> bool {
        self.mini
    }

    pub fn set_mini(&mut self, mini: bool) {
        self.mini = mini;
        self.pressed = None;
        let at = self.position_slider.value();
        self.position_slider = if mini {
            Slider::mini_position()
        } else {
            Slider::position()
        };
        self.position_slider.follow(at);
    }

    /// What the title display shows.
    pub fn set_title(&mut self, title: String) {
        self.title_scroller.set_text(title);
    }

    /// Soft-focus setter pushed in by the coordinator, see `soft_focused`.
    pub fn set_soft_focused(&mut self, focused: bool) {
        self.soft_focused = focused;
    }

    /// Current visualiser mode, exposed so the app can persist it on save
    /// and survive between sessions.
    pub fn visualizer_mode(&self) -> VisualizerMode {
        self.visualizer_mode
    }

    /// Force the visualiser mode at boot from the persisted config.
    pub fn set_visualizer_mode(&mut self, mode: VisualizerMode) {
        self.visualizer_mode = mode;
    }

    /// Whether the time display counts down to the end of the track. Kept in
    /// the configuration.
    pub fn show_remaining(&self) -> bool {
        self.clock.show_remaining
    }

    pub fn set_show_remaining(&mut self, remaining: bool) {
        self.clock.show_remaining = remaining;
    }

    /// What is switched on, for this frame. Which kind of repeat it is
    /// doesn't show on the button: a change is announced in the title
    /// display.
    pub fn set_menu_context(&mut self, now: MenuContext) {
        self.visualizer.options = now.visualizer_options;
        if let Some(before) = &self.menu_context {
            if before.repeat != now.repeat {
                let what = match now.repeat {
                    RepeatMode::Off => "off",
                    RepeatMode::All => "the playlist",
                    RepeatMode::One => "this track",
                };
                self.title_scroller.show_message(format!("Repeat: {what}"));
            }
            if before.shuffle != now.shuffle {
                let what = if now.shuffle { "on" } else { "off" };
                self.title_scroller.show_message(format!("Shuffle: {what}"));
            }
        }
        self.menu_context = Some(now);
    }

    /// What was picked in the open menu.
    fn show_menu(&mut self, ctx: &Context) -> Option<MainWindowAction> {
        let kind = self.main_menu.is_open()?;
        let items = menu_items(kind, self.menu_context.as_ref()?);
        self.main_menu
            .render(ctx, self.renderer.get_scale(), &items)
    }

    pub fn update(&mut self, events: &[AudioEvent]) {
        for event in events {
            match event {
                AudioEvent::Playing => self.play_state = PlayState::Playing,
                AudioEvent::Buffering => self.play_state = PlayState::Buffering,
                AudioEvent::Paused | AudioEvent::Error { fatal: true, .. } => {
                    self.play_state = PlayState::Paused;
                }
                AudioEvent::Stopped => {
                    self.play_state = PlayState::Stopped;
                    self.format = None;
                    self.visualizer.clear();
                }
                AudioEvent::Position { position, duration } => {
                    let current = position.as_secs_f32();
                    let total = duration.map_or(0.0, |d| d.as_secs_f32());
                    (self.clock.current, self.clock.total) = (current, total);
                    self.position_slider
                        .follow(if total > 0.0 { current / total } else { 0.0 });
                }
                AudioEvent::VolumeUpdated(volume, muted) => {
                    self.volume_slider.follow(*volume / oneamp_core::MAX_VOLUME);
                    let now = (*volume, *muted);
                    if self.volume.replace(now).is_some_and(|before| before != now) {
                        let percent = format!("{:.0}%", volume * 100.0);
                        let (message, notice) = if *muted {
                            ("Mute".to_string(), "Mute".to_string())
                        } else {
                            (format!("Volume: {percent}"), percent)
                        };
                        self.title_scroller.show_message(message);
                        self.notice = Some((notice, Instant::now() + NOTICE));
                    }
                }
                AudioEvent::BalanceUpdated(balance) => {
                    self.balance_slider.follow((*balance + 1.0) / 2.0);
                    let before = self.balance.replace(*balance);
                    if before.is_some_and(|before| before != *balance) {
                        let percent = (balance.abs() * 100.0).round();
                        self.title_scroller.show_message(match percent {
                            0.0 => "Balance: center".to_string(),
                            _ if *balance < 0.0 => format!("Balance: {percent}% left"),
                            _ => format!("Balance: {percent}% right"),
                        });
                    }
                }
                AudioEvent::TrackLoaded { track, .. } => {
                    self.format = Some(Format {
                        kbps: track.bitrate.map_or(0, |bits| bits / 1000),
                        hertz: track.sample_rate.unwrap_or(0),
                        channels: track.channels.unwrap_or(0),
                    });
                }
                _ => {}
            }
        }
    }
}
