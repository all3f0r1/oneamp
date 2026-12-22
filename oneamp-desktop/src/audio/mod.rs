//! Thin wrapper around [`AudioEngine`], which may be missing: there may be
//! nothing to play with.

use oneamp_core::{AudioCommand, AudioEngine, AudioEvent, PlaybackSnapshot};
use std::sync::Arc;

/// A playback control. Every surface that has them (main window, shade
/// bar, playlist, keyboard, tray, menu bar, media keys) emits these, and
/// `OneAmpApp::transport` carries them out, so they all mean the same.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    /// Winamp's `X`: start when stopped, resume when paused, back to the
    /// beginning when already playing.
    Play,
    /// Winamp's `C`: pause or resume; a stopped player stays silent.
    Pause,
    /// Space: pause or resume, or start when stopped.
    Toggle,
    /// A media key's Play. Unlike `Play` it never restarts the track.
    MediaPlay,
    /// A media key's Pause. Unlike `Pause` it never resumes.
    MediaPause,
    Stop,
    Next,
    Previous,
}

pub struct AudioController {
    engine: Option<AudioEngine>,
}

impl AudioController {
    pub fn new() -> Self {
        Self {
            engine: AudioEngine::new().ok(),
        }
    }

    pub fn engine(&self) -> Option<&AudioEngine> {
        self.engine.as_ref()
    }

    pub fn send_command(&self, cmd: AudioCommand) {
        if let Some(ref engine) = self.engine {
            let _ = engine.send_command(cmd);
        }
    }

    /// The engine's coherent state snapshot (`None` without an engine).
    pub fn snapshot(&self) -> Option<Arc<PlaybackSnapshot>> {
        self.engine.as_ref().map(AudioEngine::snapshot)
    }

    pub fn try_recv_event(&self) -> Option<AudioEvent> {
        if let Some(ref engine) = self.engine {
            engine.try_recv_event()
        } else {
            None
        }
    }
}

impl Default for AudioController {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_send_command() {
        let controller = AudioController::new();
        // Should not crash even if engine init failed
        controller.send_command(AudioCommand::Stop);
    }
}
