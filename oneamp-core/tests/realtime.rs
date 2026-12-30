//! What runs on the thread of the device leaves the allocator alone: it
//! may have to wait there for a thread that is not running.

mod common;

use common::*;
use oneamp_core::dsp::film::FilmSound;
use oneamp_core::dsp::{DspParams, MediaGain, Processor, ProcessorConfig};
use oneamp_core::output::pull::{PullConfig, pull_output};
use oneamp_core::{
    AudioCommand, AudioEngine, EngineConfig, EqBands, EqCurve, ListeningContext, MediaDescriptor,
    PlayerState,
};
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::time::{Duration, Instant};

thread_local! {
    /// Calls this thread made to the allocator.
    static CALLS: Cell<usize> = const { Cell::new(0) };
}

struct Counting;

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        CALLS.set(CALLS.get() + 1);
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        CALLS.set(CALLS.get() + 1);
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        CALLS.set(CALLS.get() + 1);
        unsafe { System.realloc(ptr, layout, size) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

fn calls(work: impl FnOnce()) -> usize {
    let before = CALLS.get();
    work();
    CALLS.get() - before
}

#[test]
fn the_count_works() {
    assert_eq!(calls(|| drop(std::hint::black_box(vec![0u8; 100]))), 2);
}

/// Every control somewhere else at each `step`.
fn params(step: usize) -> DspParams {
    let wave = |period: usize| (step % period) as f32 / period as f32;
    let mut eq_gains_db = [0.0; 10];
    if !step.is_multiple_of(5) {
        for (band, db) in eq_gains_db.iter_mut().enumerate() {
            *db = 24.0 * wave(band + 3) - 12.0;
        }
    }
    DspParams {
        eq_enabled: !step.is_multiple_of(7),
        eq_bands: [EqBands::Iso, EqBands::Winamp][step / 11 % 2],
        eq_gains_db,
        preamp_db: 12.0 * wave(9),
        volume: 1.5 * wave(4),
        balance: 2.0 * wave(5) - 1.0,
        mono: step.is_multiple_of(3),
        loudness: step.is_multiple_of(2),
        loudness_volume: wave(6),
        film: [
            FilmSound::Original,
            FilmSound::ClearVoices,
            FilmSound::Night,
        ][step % 3],
        ..DspParams::default()
    }
}

#[test]
fn a_processor_never_allocates() {
    for (rate, channels) in [(48_000, 2), (384_000, 2), (48_000, 1), (48_000, 6)] {
        let config = ProcessorConfig::new(rate, channels).unwrap();
        let mut processor = Processor::new(config, &DspParams::default()).unwrap();
        let mut block = vec![0.9; 4_096 * usize::from(channels)];
        let gain = MediaGain {
            track_gain_db: Some(-3.0),
            ..Default::default()
        };
        let made = calls(|| {
            for step in 0..100 {
                processor.set_params(&params(step));
                if step.is_multiple_of(20) {
                    processor.reset();
                    processor.set_media_gain(gain, ListeningContext::Unknown);
                }
                let frames = [1, 128, 4_096][step % 3];
                processor.process(&mut block[..frames * usize::from(channels)]);
            }
        });
        assert_eq!(made, 0, "{rate} Hz, {channels} channels");
    }
}

#[test]
fn an_output_never_allocates() {
    let (a, _) = wav_file("rt-a.wav", 1, 48_000, 2, 48_000 * 2);
    let (b, _) = wav_file("rt-b.wav", 2, 48_000, 1, 48_000 * 2);
    let (backend, handle) = pull_output(PullConfig::default());
    let engine = AudioEngine::with_backend(Box::new(backend), EngineConfig::default()).unwrap();
    let send = |cmd| engine.send(cmd).unwrap();
    send(AudioCommand::Load {
        media: MediaDescriptor::file(&a),
        paused: false,
    });
    send(AudioCommand::SetNext(Some(MediaDescriptor::file(&b))));
    let mut block = [0.0; 2 * 480];
    let (mut heard, mut made) = (0, 0);
    let deadline = Instant::now() + Duration::from_secs(20);
    for step in 0.. {
        match step % 40 {
            4 => {
                let gains = params(step / 10).eq_gains_db;
                send(AudioCommand::SetEqualizerCurve(EqCurve::new(
                    EqBands::Winamp,
                    gains,
                )));
            }
            8 => {
                send(AudioCommand::SetVolume(params(step / 10).volume));
            }
            12 => {
                send(AudioCommand::SetLoudnessEnabled(step % 80 == 12));
            }
            16 => {
                send(AudioCommand::Pause);
            }
            24 => {
                send(AudioCommand::Resume);
            }
            36 if step < 200 => {
                send(AudioCommand::Seek(Duration::from_millis(step as u64)));
            }
            _ => {}
        }
        made += calls(|| heard += handle.render(&mut block));
        if engine.snapshot().state == PlayerState::Ended {
            break;
        }
        assert!(Instant::now() < deadline, "{:?}", engine.snapshot());
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(heard > 48_000 * 4, "{heard} frames");
    assert_eq!(made, 0);
}
