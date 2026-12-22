//! Replaceable audio outputs.
//!
//! The engine writes processed `f32` frames into an [`OutputStream`]
//! obtained from an [`OutputBackend`]. Shipped backends:
//!
//! * [`system`] (feature `system-output`) — the devices of the machine:
//!   through the PipeWire or PulseAudio server on Linux, through cpal
//!   elsewhere. Opened at the stream's native rate when the device
//!   accepts it.
//! * [`pull`] — the host pulls frames from a lock-free ring on its own
//!   audio thread (Android `AudioTrack`/AAudio, tests, offline capture).
//!
//! Every backend shares [`ring`]: an SPSC ring between the engine and a
//! real-time consumer that never blocks and never allocates. Writes
//! never drop audio: what does not fit stays pending in the writer and
//! the engine stops producing until it drains.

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
use std::time::Duration;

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
    /// TPDF dither is added when quantising to an integer format,
    /// except while the pipeline is untouched and at unity volume.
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

/// Where the audio written after a [`clear`](OutputStream::clear) begins.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Entry {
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
    fn open(&mut self, request: &OutputRequest) -> Result<Box<dyn OutputStream>, PlayerError>;
    fn name(&self) -> &str;
}

/// An open output. Lives on the engine thread.
pub trait OutputStream {
    fn info(&self) -> OutputInfo;
    /// Queue interleaved frames in the requested format. Returns how
    /// many samples were taken (whole frames); the rest is the caller's
    /// to offer again. Never blocks.
    fn write(&mut self, samples: &[f32]) -> usize;
    /// The ring is below its refill threshold and nothing is pending.
    fn wants_data(&mut self) -> bool;
    /// Input-format frames written but not yet handed to the device.
    fn buffered_frames(&self) -> u64;
    /// Time before the last frame handed to the device is heard, as far as
    /// the backend knows. Runs down to 0 as the device plays.
    fn latency(&self) -> Duration;
    /// Pause or resume, through a short fade.
    fn set_paused(&mut self, paused: bool);
    /// Paused or emptied, with its fade handed to the device.
    fn is_silent(&self) -> bool;
    /// Attenuation in the real-time callback, 0..=1.
    fn set_volume(&mut self, volume: f32);
    /// The queued samples are the untouched decoded PCM.
    fn set_exact(&mut self, exact: bool);
    /// Drop everything buffered: what is playing fades out, and what is
    /// written next follows, beginning at `next`.
    fn clear(&mut self, next: Entry);
    /// End of playback: flush internal buffers so everything written
    /// reaches the device; then [`is_drained`](Self::is_drained).
    fn finish(&mut self);
    /// Everything written has been heard.
    fn is_drained(&mut self) -> bool;
    fn diagnostics(&self) -> OutputDiagnostics;
    fn take_fault(&mut self) -> Option<OutputFault>;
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

/// The stream of every shipped backend: the engine's end of the ring, and
/// the device at the other one.
pub(crate) struct RingOutput<D> {
    pub writer: RingWriter,
    pub info: OutputInfo,
    pub fault: FaultSlot,
    pub last_error: Option<String>,
    pub device: D,
}

impl<D: Device> OutputStream for RingOutput<D> {
    fn info(&self) -> OutputInfo {
        self.info.clone()
    }
    fn write(&mut self, samples: &[f32]) -> usize {
        self.writer.write(samples)
    }
    fn wants_data(&mut self) -> bool {
        self.writer.wants_data()
    }
    fn buffered_frames(&self) -> u64 {
        self.writer.buffered_frames()
    }
    fn latency(&self) -> Duration {
        self.writer.latency()
    }
    fn set_paused(&mut self, paused: bool) {
        self.writer.set_paused(paused);
        if !paused {
            self.device.wake();
        }
    }
    fn set_volume(&mut self, volume: f32) {
        self.writer.set_volume(volume);
    }
    fn set_exact(&mut self, exact: bool) {
        self.writer.set_exact(exact);
    }
    fn is_silent(&self) -> bool {
        self.writer.is_silent()
    }
    fn clear(&mut self, next: Entry) {
        self.writer.clear(next);
    }
    fn finish(&mut self) {
        self.writer.finish();
    }
    fn is_drained(&mut self) -> bool {
        self.writer.is_drained()
    }
    fn diagnostics(&self) -> OutputDiagnostics {
        OutputDiagnostics {
            last_error: self.last_error.clone(),
            ..self.writer.diagnostics()
        }
    }
    fn take_fault(&mut self) -> Option<OutputFault> {
        let fault = self.fault.lock().ok()?.take()?;
        if let OutputFault::DeviceLost(e) | OutputFault::Failed(e) = &fault {
            self.last_error = Some(e.clone());
        }
        Some(fault)
    }
}
