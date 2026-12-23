//! What is in the menus of the main window: the main one, opened with the
//! logo of the title bar, `O` or the right button, and the one of the
//! visualizer.

use super::menu::MenuItem;
use crate::wsz_ui::main_window::{MainWindowAction, VisualizerMode};
use std::path::PathBuf;

/// Which menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuKind {
    Main,
    Visualizer,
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
    pub mini: bool,
    pub eq_visible: bool,
    pub playlist_visible: bool,
    pub detached_windows: bool,
    pub visualizer_mode: VisualizerMode,
    pub visualizer_options: super::visualizer::VisualizerOptions,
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
    use super::visualizer::{FalloffSpeed as Fs, OscilloscopeStyle as Os};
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
        recent_items.push(MenuItem::label("(empty)"));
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
        MenuItem::toggle("Mini mode", A::ToggleMini, ctx.mini).with_separator(),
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
