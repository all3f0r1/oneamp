//! The audio devices of the machine the player runs on.

use super::{Output, OutputBackend, OutputRequest, cpal};
use crate::error::PlayerError;

/// The desktop output. On Linux it plays through the sound server when
/// one runs, and straight on ALSA otherwise; elsewhere it uses the
/// system's own interface.
#[derive(Default)]
pub struct SystemBackend {
    #[cfg(target_os = "linux")]
    server: super::pulse::SoundServer,
}

impl SystemBackend {
    fn open_device(&mut self, req: &OutputRequest) -> Result<Output, PlayerError> {
        #[cfg(target_os = "linux")]
        if req.device.is_none()
            && let Some(output) = self.server.open(req)
        {
            return output;
        }
        cpal::open(req)
    }
}

impl OutputBackend for SystemBackend {
    fn open(&mut self, req: &OutputRequest) -> Result<Output, PlayerError> {
        let output = self.open_device(req)?;
        let info = &output.info;
        eprintln!(
            "AudioOutput: {} — source {} Hz/{}ch → {} {} Hz/{}ch {}{}",
            info.device,
            info.input_rate,
            info.input_channels,
            info.backend,
            info.device_rate,
            info.device_channels,
            info.sample_format,
            if info.resampled { " (resampled)" } else { "" },
        );
        Ok(output)
    }

    fn name(&self) -> &str {
        "system"
    }
}
