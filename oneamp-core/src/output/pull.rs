//! An output the host drives: it pulls frames on its own audio thread
//! (Android `AudioTrack`/AAudio callback, an offline render, a test).
//!
//! ```no_run
//! use oneamp_core::output::pull::{PullConfig, pull_output};
//! use oneamp_core::{AudioEngine, EngineConfig};
//!
//! let (backend, handle) = pull_output(PullConfig::default());
//! let engine = AudioEngine::with_backend(Box::new(backend), EngineConfig::default()).unwrap();
//! // On the host's audio thread:
//! let mut buf = vec![0.0f32; 2 * 256];
//! let frames = handle.render(&mut buf); // real-time safe
//! # let _ = (engine, frames);
//! ```

use super::ring::{RingReader, ring};
use super::{
    Device, FaultSlot, OutputBackend, OutputFault, OutputInfo, OutputRequest, OutputStream,
    RingOutput, report,
};
use crate::error::PlayerError;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// How a pull output presents itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PullConfig {
    /// The host's device runs at a fixed rate/channel count: the output
    /// converts to it. `None` takes whatever the engine requests (the
    /// host reconfigures its device on [`PullHandle::format`] changes).
    pub device_format: Option<(u32, u16)>,
}

#[derive(Default)]
struct Bridge {
    /// Locked by the engine only to install or remove a reader: `render`
    /// finds it busy when there is nothing to play anyway.
    slot: Mutex<Option<RingReader>>,
    /// Rate and channel count (low 16 bits) of the reader, 0 without one.
    format: AtomicU64,
    fault: FaultSlot,
    latency_ns: AtomicU64,
}

/// Create a backend and the host's handle to it.
pub fn pull_output(config: PullConfig) -> (PullBackend, PullHandle) {
    let bridge = Arc::new(Bridge::default());
    (
        PullBackend {
            bridge: bridge.clone(),
            config,
        },
        PullHandle { bridge },
    )
}

pub struct PullBackend {
    bridge: Arc<Bridge>,
    config: PullConfig,
}

/// The host's end. Cheap to clone; `render` is real-time safe.
#[derive(Clone)]
pub struct PullHandle {
    bridge: Arc<Bridge>,
}

impl PullHandle {
    /// Fill `out` with interleaved frames in [`format`](Self::format).
    /// Never blocks: while the engine swaps outputs (or before one is
    /// open) it writes silence. Returns the frames carrying audio.
    pub fn render(&self, out: &mut [f32]) -> usize {
        if let Ok(mut slot) = self.bridge.slot.try_lock()
            && let Some(reader) = slot.as_mut()
        {
            let latency = self.bridge.latency_ns.load(Ordering::Relaxed);
            reader.set_latency(Duration::from_nanos(latency));
            return reader.render(out);
        }
        out.fill(0.0);
        0
    }

    /// Take only the frames already queued (no silence, no underrun
    /// accounting): offline rendering and tests. Returns frames written.
    pub fn read_available(&self, out: &mut [f32]) -> usize {
        match self.bridge.slot.try_lock() {
            Ok(mut slot) => slot.as_mut().map_or(0, |r| r.read_available(out)),
            Err(_) => 0,
        }
    }

    /// Current (rate, channels), `None` while no output is open.
    pub fn format(&self) -> Option<(u32, u16)> {
        let format = self.bridge.format.load(Ordering::Acquire);
        (format != 0).then_some(((format >> 16) as u32, format as u16))
    }

    /// The host's measured output latency (e.g. `AudioTrack` timestamp
    /// math): how long after `render` a block begins to be heard. Used for
    /// the audible position and for the end of a track.
    pub fn set_latency(&self, latency: Duration) {
        self.bridge
            .latency_ns
            .store(latency.as_nanos() as u64, Ordering::Relaxed);
    }

    /// Report a route change or device loss; the engine reopens and
    /// resumes from the audible position.
    pub fn report_fault(&self, fault: OutputFault) {
        report(&self.bridge.fault, fault);
    }
}

impl OutputBackend for PullBackend {
    fn open(&mut self, req: &OutputRequest) -> Result<Box<dyn OutputStream>, PlayerError> {
        let (rate, channels) = self
            .config
            .device_format
            .unwrap_or((req.sample_rate, req.channels));
        let (writer, reader) = ring(req.sample_rate, req.channels, rate, channels)?;
        let info = OutputInfo {
            backend: "pull".into(),
            device: "host".into(),
            input_rate: req.sample_rate,
            input_channels: req.channels,
            device_rate: rate,
            device_channels: channels,
            sample_format: "F32".into(),
            resampled: writer.resampling(),
            channel_mapping: writer.channel_mapping(),
            dither: false,
            device_bits: None,
            shared_mode: true,
            mixer_rate: None,
        };
        *self
            .bridge
            .slot
            .lock()
            .map_err(|_| PlayerError::internal("pull output poisoned"))? = Some(reader);
        let format = u64::from(rate) << 16 | u64::from(channels);
        self.bridge.format.store(format, Ordering::Release);
        Ok(Box::new(RingOutput {
            writer,
            info,
            fault: self.bridge.fault.clone(),
            last_error: None,
            device: SlotGuard(self.bridge.clone()),
        }))
    }

    fn name(&self) -> &str {
        "pull"
    }
}

/// Keeps the host's end of the ring in its slot.
struct SlotGuard(Arc<Bridge>);

impl Device for SlotGuard {}

impl Drop for SlotGuard {
    fn drop(&mut self) {
        self.0.format.store(0, Ordering::Release);
        if let Ok(mut slot) = self.0.slot.lock() {
            *slot = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_host_reading_the_state_never_costs_a_block() {
        let (mut backend, handle) = pull_output(PullConfig::default());
        let request = OutputRequest {
            sample_rate: 48_000,
            channels: 1,
            device: None,
        };
        let mut output = backend.open(&request).unwrap();
        output.write(&vec![0.5; 48_000]);
        let done = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|s| {
            for _ in 0..3 {
                // At least once: it may start after the last block.
                s.spawn(|| {
                    loop {
                        assert_eq!(handle.format(), Some((48_000, 1)));
                        handle.set_latency(Duration::from_secs(20));
                        if done.load(Ordering::Relaxed) {
                            break;
                        }
                    }
                });
            }
            let mut block = [0.0; 8];
            let silent = (0..6_000).filter(|_| handle.render(&mut block) == 0);
            let silent = silent.count();
            done.store(true, Ordering::Relaxed);
            assert_eq!(silent, 0, "blocks lost");
        });
        handle.render(&mut [0.0; 8]);
        assert!(output.latency() > Duration::from_secs(19));
        drop(output);
        assert_eq!(handle.format(), None);
    }
}
