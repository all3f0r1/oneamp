//! Centralized application state for OneAmp
//!
//! This module serves as the single source of truth for all UI state.
//! All mutations go through methods on AppState, ensuring consistency.

use oneamp_core::{RepeatMode, TrackInfo};

/// Playback state
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaybackState {
    Stopped,
    Playing,
    Paused,
}

/// Volume state with mute and balance
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VolumeState {
    pub level: f32,   // 0.0 to 1.0
    pub muted: bool,  // Mute toggle
    pub balance: f32, // -1.0 (left) to 1.0 (right), 0.0 = center
}

impl Default for VolumeState {
    fn default() -> Self {
        Self {
            level: 1.0,
            muted: false,
            balance: 0.0,
        }
    }
}

/// Equalizer state
#[derive(Debug, Clone, Default)]
pub struct EqualizerState {
    pub enabled: bool,
    /// Where the sliders are.
    pub curve: oneamp_core::EqCurve,
}

/// Centralized application state
#[derive(Debug, Clone)]
pub struct AppState {
    /// Playback state
    pub playback: PlaybackState,

    /// Current track information
    pub current_track: Option<TrackInfo>,

    /// Playback position (current seconds, total duration)
    pub position: (f32, f32),

    /// Volume and mute state
    pub volume: VolumeState,

    /// Equalizer state
    pub equalizer: EqualizerState,

    /// Repeat mode
    pub repeat_mode: RepeatMode,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            playback: PlaybackState::Stopped,
            current_track: None,
            position: (0.0, 0.0),
            volume: VolumeState::default(),
            equalizer: EqualizerState::default(),
            repeat_mode: RepeatMode::Off,
        }
    }
}

impl AppState {
    /// Update state from audio event
    pub fn handle_audio_event(&mut self, event: oneamp_core::AudioEvent) {
        match event {
            oneamp_core::AudioEvent::TrackLoaded { track, .. } => {
                self.current_track = Some(track);
            }
            oneamp_core::AudioEvent::Playing => {
                self.playback = PlaybackState::Playing;
            }
            // After an error, Play tries again from the same place.
            oneamp_core::AudioEvent::Paused
            | oneamp_core::AudioEvent::Error { fatal: true, .. } => {
                self.playback = PlaybackState::Paused;
            }
            oneamp_core::AudioEvent::Stopped => {
                self.playback = PlaybackState::Stopped;
                self.position = (0.0, 0.0);
            }
            oneamp_core::AudioEvent::Position { position, duration } => {
                self.position = (
                    position.as_secs_f32(),
                    duration.map_or(0.0, |d| d.as_secs_f32()),
                );
            }
            oneamp_core::AudioEvent::VolumeUpdated(vol, muted) => {
                self.volume.level = vol;
                self.volume.muted = muted;
            }
            oneamp_core::AudioEvent::BalanceUpdated(balance) => {
                self.volume.balance = balance;
            }
            oneamp_core::AudioEvent::EqualizerUpdated { enabled, curve } => {
                self.equalizer = EqualizerState { enabled, curve };
            }
            oneamp_core::AudioEvent::RepeatModeUpdated(mode) => {
                self.repeat_mode = mode;
            }
            _ => {}
        }
    }

    /// Stop playback (sets state, audio command is sent separately)
    pub fn stop(&mut self) {
        self.playback = PlaybackState::Stopped;
        self.position.0 = 0.0;
    }

    /// Set repeat mode (state mirror; audio command is sent separately)
    pub fn set_repeat_mode(&mut self, mode: RepeatMode) {
        self.repeat_mode = mode;
    }
}

#[cfg(test)]
#[allow(clippy::field_reassign_with_default)]
mod tests {
    use super::*;

    #[test]
    fn test_default_state() {
        let state = AppState::default();
        assert_eq!(state.playback, PlaybackState::Stopped);
        assert_eq!(state.volume.level, 1.0);
        assert!(!state.volume.muted);
    }

    #[test]
    fn test_handle_audio_event_volume() {
        let mut state = AppState::default();
        state.handle_audio_event(oneamp_core::AudioEvent::VolumeUpdated(0.5, false));
        assert_eq!(state.volume.level, 0.5);
        assert!(!state.volume.muted);
    }

    #[test]
    fn test_handle_audio_event_balance() {
        let mut state = AppState::default();
        state.handle_audio_event(oneamp_core::AudioEvent::BalanceUpdated(-0.4));
        assert!((state.volume.balance + 0.4).abs() < 1e-6);
    }
}
