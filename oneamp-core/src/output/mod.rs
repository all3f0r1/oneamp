//! Where the sound goes.
//!
//! An [`OutputBackend`] opens an [`Output`] for a format. The shipped ones:
//!
//! * [`system`] (feature `system-output`) — the devices of the machine:
//!   through the PipeWire or PulseAudio server on Linux, through cpal
//!   elsewhere. Opened at the stream's native rate when the device
//!   accepts it.
//! * [`pull`] — the host pulls frames from a lock-free ring on its own
//!   audio thread (Android `AudioTrack`/AAudio, tests, offline capture).
//!   It is also the way to a device that none of them knows.
//!
//! All of them empty the same ring, which the engine fills with decoded audio
//! up to a second ahead. The processing chain runs on the emptying side: what
//! changes in it is heard with the next block of the device. That side never
//! waits and never allocates. Writes never drop audio: what does not fit stays
//! pending in the writer and the engine stops producing until it drains.

#[cfg(feature = "system-output")]
pub mod cpal;
pub mod pull;
#[cfg(all(feature = "system-output", target_os = "linux"))]
mod pulse;
pub(crate) mod ring;
#[cfg(feature = "system-output")]
pub mod system;

use crate::error::PlayerError;
use ring::RingWriter;
use std::sync::{Arc, Mutex};

/// What the engine asks an output to open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputRequest {
    pub sample_rate: u32,
    pub channels: u16,
    /// Backend-specific device name; `None` = default device.
    pub device: Option<String>,
}

/// What an output actually does with the samples — reported so nothing
/// claims a bit-perfect path the backend does not provide.
#[derive(Debug, Clone, PartialEq, Default, serde::Serialize, serde::Deserialize)]
pub struct OutputInfo {
    pub backend: String,
    pub device: String,
    /// Format the engine writes.
    pub input_rate: u32,
    pub input_channels: u16,
    /// Format the device runs at.
    pub device_rate: u32,
    pub device_channels: u16,
    /// Device sample format ("F32", "I16", …), or "F32" for pull hosts.
    pub sample_format: String,
    /// The output resamples (device refused the rate).
    pub resampled: bool,
    /// How channels are placed when counts differ ("mono→all", …).
    pub channel_mapping: Option<String>,
    /// TPDF dither is added when quantising to an integer format, except
    /// to the media's own samples and to silence.
    pub dither: bool,
    /// Integer bit depth of the device format, `None` for float.
    pub device_bits: Option<u32>,
    /// The device is shared: an OS mixer downstream may still resample,
    /// mix or apply its own volume. True for every shipped backend.
    pub shared_mode: bool,
    /// Rate that mixer runs at, when known. It resamples if this is not
    /// `device_rate`.
    pub mixer_rate: Option<u32>,
}

/// Counters for diagnosing glitches.
#[derive(Debug, Clone, PartialEq, Default, serde::Serialize, serde::Deserialize)]
pub struct OutputDiagnostics {
    /// Times the audio stopped because the ring ran dry while playing.
    pub underruns: u64,
    /// Writes that had to wait because the ring was full (audio kept,
    /// not dropped).
    pub overflow_waits: u64,
    /// Errors the backend reported.
    pub errors: u64,
    pub last_error: Option<String>,
}

/// Where the audio that follows a jump begins.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Entry {
    /// At the first sample of a media: played as it is.
    TrackStart,
    /// Somewhere inside it (seek, resumed position, live stream, replaced
    /// output): faded in, since it starts on an arbitrary level.
    MidTrack,
}

/// Something the engine has to react to.
#[derive(Debug, Clone, PartialEq)]
pub enum OutputFault {
    /// The device disappeared or the stream must be rebuilt: reopen.
    DeviceLost(String),
    /// The route changed (headphones unplugged, Bluetooth connected).
    /// The host decides whether a reopen is needed; the engine reopens
    /// on its default device and keeps the position.
    RouteChanged,
    /// Any other backend failure.
    Failed(String),
}

pub trait OutputBackend: Send {
    fn open(&mut self, request: &OutputRequest) -> Result<Output, PlayerError>;
    fn name(&self) -> &str;
}

/// Where the consumer side reports a fault for the engine to collect.
pub(crate) type FaultSlot = Arc<Mutex<Option<OutputFault>>>;

pub(crate) fn report(slot: &FaultSlot, fault: OutputFault) {
    if let Ok(mut slot) = slot.lock() {
        *slot = Some(fault);
    }
}

/// What empties the ring for as long as it is kept.
pub(crate) trait Device {
    /// Playback resumes after a pause.
    fn wake(&self) {}
}

/// An open output: the engine's end of the ring, and the device at the other
/// one. Dropping it closes the device. Lives on the engine thread.
pub struct Output {
    pub(crate) ring: RingWriter,
    pub(crate) info: OutputInfo,
    fault: FaultSlot,
    last_error: Option<String>,
    device: Box<dyn Device>,
}

impl Output {
    pub(crate) fn new(
        ring: RingWriter,
        info: OutputInfo,
        fault: FaultSlot,
        device: impl Device + 'static,
    ) -> Self {
        Self {
            ring,
            info,
            fault,
            last_error: None,
            device: Box::new(device),
        }
    }

    /// Pause or resume, through a short fade.
    pub(crate) fn set_paused(&mut self, paused: bool) {
        self.ring.set_paused(paused);
        if !paused {
            self.device.wake();
        }
    }

    pub(crate) fn diagnostics(&self) -> OutputDiagnostics {
        OutputDiagnostics {
            last_error: self.last_error.clone(),
            ..self.ring.diagnostics()
        }
    }

    pub(crate) fn take_fault(&mut self) -> Option<OutputFault> {
        let fault = self.fault.lock().ok()?.take()?;
        if let OutputFault::DeviceLost(e) | OutputFault::Failed(e) = &fault {
            self.last_error = Some(e.clone());
        }
        Some(fault)
    }
}
