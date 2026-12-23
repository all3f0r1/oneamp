//! The full engine on local files, with a memory output and no UI.

mod common;

use common::*;
use oneamp_core::dsp::MultichannelMode;
use oneamp_core::output::pull::PullBackend;
use oneamp_core::output::{Output, OutputBackend, OutputFault, OutputRequest};
use oneamp_core::symphonia_player::MediaSource;
use oneamp_core::{
    AudioCommand, AudioEvent, AudioSettings, CancelToken, EngineConfig, EqBands, EqCurve,
    ErrorCategory, MediaDescriptor, MediaId, MediaLocation, OutputPolicy, PlayerError, PlayerState,
    RepeatMode, SourceFactory, Visuals,
};
use std::io::{Cursor, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

const T: Duration = Duration::from_secs(10);

fn loaded(rig: &mut Rig) -> oneamp_core::PlaybackInstance {
    match rig.wait_for(T, |e| matches!(e, AudioEvent::TrackLoaded { .. })) {
        AudioEvent::TrackLoaded { instance, .. } => instance,
        _ => unreachable!(),
    }
}

#[test]
fn plays_a_file_bit_exact_and_finishes() {
    let (path, src) = wav_file("exact.wav", 1, 48000, 2, 24000);
    let mut rig = Rig::new(EngineConfig::default(), Pace::Free);
    rig.send(AudioCommand::Load {
        media: MediaDescriptor::file(&path),
        paused: false,
    });
    rig.finished(T);
    let out = rig.take();
    assert_eq!(out[..src.len()], src[..]);
    // Nothing but the drain padding after the media.
    assert!(out[src.len()..].iter().all(|&s| s == 0.0));
    let snap = rig.engine.snapshot();
    assert_eq!(snap.state, PlayerState::Ended);
}

/// A file of `tests/fixtures/sweep`.
fn sweep(name: &str) -> Vec<u8> {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sweep");
    std::fs::read(fixtures.join(name)).unwrap()
}

#[test]
fn mono_plays_on_both_sides_and_joins_stereo_gaplessly() {
    let (mono, src) = wav_file("mono.wav", 1, 48000, 1, 24000);
    let (stereo, after) = wav_file("stereo.wav", 2, 48000, 2, 24000);
    let mut rig = Rig::new(EngineConfig::default(), Pace::Free);
    rig.send(AudioCommand::Load {
        media: MediaDescriptor::file(&mono),
        paused: false,
    });
    rig.send(AudioCommand::SetNext(Some(MediaDescriptor::file(&stereo))));
    rig.finished(T);
    let mut expect: Vec<f32> = src.iter().flat_map(|s| [*s; 2]).collect();
    expect.extend(after);
    assert_eq!(rig.take()[..expect.len()], expect[..]);
}

/// As the links of an Ogg stream may: a radio station's, for one.
#[test]
fn a_media_that_changes_its_format_goes_on_in_that_of_the_output() {
    // 0.6 s each: stereo at 44.1 kHz and mono at 8 kHz.
    let links = [sweep("vorbis.ogg"), sweep("flac.ogg")];
    // The tone on the left rises from 200 Hz to 5 kHz in the first, to 2.6 kHz
    // in the second: how often it goes up through zero. At 8 kHz there is
    // nothing above 4.
    for (name, order, rate, expected) in [
        ("down.ogg", [0, 1], 44_100, [1_560, 840]),
        ("up.ogg", [1, 0], 8_000, [840, 1_060]),
    ] {
        let path = temp_file(name, &order.map(|i| links[i].as_slice()).concat());
        let mut rig = Rig::new(EngineConfig::default(), Pace::Free);
        rig.send(AudioCommand::Load {
            media: MediaDescriptor::file(&path),
            paused: false,
        });
        rig.finished(T);
        let out = rig.take();
        let half = 2 * rate as usize * 6 / 10;
        let last = out.iter().rposition(|s| *s != 0.0).unwrap();
        assert!(last.abs_diff(2 * half) < 40, "{name}: {last} samples");
        for i in 0..2 {
            let part = &out[i * half..(i + 1) * half];
            let left: Vec<f32> = part.iter().step_by(2).copied().collect();
            let turns = left.windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0);
            let turns = turns.count();
            assert!(turns.abs_diff(expected[i]) < 20, "{name}: {turns} times");
            let mono = part.as_chunks::<2>().0.iter().all(|[l, r]| l == r);
            assert_eq!(mono, order[i] == 1, "{name}");
        }
    }
}

#[test]
fn starts_at_a_position_without_playing_the_beginning() {
    let (path, src) = wav_file("start.wav", 2, 48000, 2, 48000);
    let mut rig = Rig::new(EngineConfig::default(), Pace::Free);
    rig.send(AudioCommand::Load {
        media: MediaDescriptor::file(&path).starting_at(Duration::from_millis(500)),
        paused: false,
    });
    rig.finished(T);
    let out = rig.take();
    let expect = &src[24000 * 2..];
    assert_eq!(out[..expect.len()], expect[..]);
}

#[test]
fn load_paused_then_resume_and_seek_reaches_the_exact_frame() {
    let (path, src) = wav_file("seek.wav", 3, 44100, 2, 44100 * 2);
    let mut rig = Rig::new(EngineConfig::default(), Pace::RealTime(1.0));
    let load = rig.send(AudioCommand::Load {
        media: MediaDescriptor::file(&path),
        paused: true,
    });
    rig.wait_for(
        T,
        |e| matches!(e, AudioEvent::CommandCompleted { id, result: Ok(()), .. } if *id == load),
    );
    assert_eq!(rig.engine.snapshot().state, PlayerState::Ready);
    std::thread::sleep(Duration::from_millis(100));
    assert!(rig.take().iter().all(|&s| s == 0.0), "Ready must be silent");

    rig.send(AudioCommand::Resume);
    rig.wait_state(T, PlayerState::Playing);
    std::thread::sleep(Duration::from_millis(100));
    let seek = rig.send(AudioCommand::Seek(Duration::from_millis(1500)));
    let ev = rig.wait_for(T, |e| matches!(e, AudioEvent::Seeked { .. }));
    let AudioEvent::Seeked { position, .. } = ev else {
        unreachable!()
    };
    assert_eq!(position, Duration::from_millis(1500));
    assert!(rig.events.iter().any(
        |e| matches!(e, AudioEvent::CommandCompleted { id, result: Ok(()), .. } if *id == seek)
    ));
    rig.finished(T);
    let out = audible(&rig.take());
    // The run after the seek is the source from 1.5 s on, to the frame:
    // its first 20 ms fade in, the rest is exact.
    let tail = &src[(44100 * 3 / 2) * 2..];
    let faded = 882 * 2;
    let at = find(&out, &tail[faded..faded + 2000]).expect("post-seek audio present");
    let end = at + tail.len() - faded;
    assert_eq!(&out[at..end], &tail[faded..]);
    // The media ends on a loud frame: it is let go, not cut.
    assert!(out.len() - end <= faded, "{} samples more", out.len() - end);
    for (n, s) in out[end..].iter().enumerate() {
        assert!(s.abs() <= tail[tail.len() - 2 + n % 2].abs());
    }
    for (got, want) in out[at - faded..at].iter().zip(tail) {
        assert!(got.abs() <= want.abs() && got.signum() == want.signum());
    }
}

#[test]
fn a_seek_says_at_once_where_it_goes() {
    let (path, _) = wav_file("where.wav", 40, 48000, 2, 48000 * 3);
    let mut rig = Rig::new(EngineConfig::default(), Pace::RealTime(1.0));
    let at = |ms: u64| {
        move |e: &AudioEvent| match e {
            AudioEvent::Position { position, duration } => {
                assert_eq!(*duration, Some(Duration::from_secs(3)));
                *position == Duration::from_millis(ms)
            }
            _ => false,
        }
    };
    rig.send(AudioCommand::Load {
        media: MediaDescriptor::file(&path).starting_at(Duration::from_millis(500)),
        paused: true,
    });
    rig.wait_for(T, at(500));
    // Not playing: nothing else would say it. One that arrives at once is
    // told of once.
    rig.send(AudioCommand::Seek(Duration::from_secs(2)));
    let (mut told, mut arrived) = (false, false);
    rig.wait_for(T, |e| {
        told |= at(2000)(e);
        arrived |= matches!(e, AudioEvent::Seeked { .. });
        told && arrived
    });
    assert_eq!(rig.engine.snapshot().position, Duration::from_secs(2));
}

#[test]
fn the_display_shows_what_is_heard() {
    let path = late_tone_file("late.wav", 48000, 1.0, 1.6);
    let mut rig = Rig::new(EngineConfig::default(), Pace::RealTime(1.0));
    assert_eq!(*rig.engine.visuals(), Visuals::silence());
    rig.send(AudioCommand::Load {
        media: MediaDescriptor::file(&path),
        paused: false,
    });
    loaded(&mut rig);
    // The tone is decoded half a second and more before it is heard.
    let (mut before, mut after) = (0, 0);
    loop {
        let from = rig.engine.snapshot().position.as_secs_f32();
        let seen = rig.engine.visuals();
        let to = rig.engine.snapshot().position.as_secs_f32();
        if to < 0.9 {
            assert_eq!(seen.peak, [0.0; 2], "at {to}");
            before += 1;
        } else if (1.1..1.4).contains(&from) && to < 1.45 {
            assert!((0.49..0.51).contains(&seen.peak[0]), "at {from}: {seen:?}");
            after += 1;
        } else if from > 1.45 {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(before > 20 && after > 10, "{before}, {after}");
    // It holds still during a pause, and goes with the sound.
    rig.send(AudioCommand::Pause);
    rig.wait_state(T, PlayerState::Paused);
    let held = rig.engine.visuals();
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(rig.engine.visuals(), held);
    assert_ne!(*held, Visuals::silence());
    rig.send(AudioCommand::Stop);
    rig.wait_for(T, |e| matches!(e, AudioEvent::Stopped));
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(*rig.engine.visuals(), Visuals::silence());
}

/// The end of a media is still being heard when its successor is already
/// being decoded.
fn hearing_the_end_of_a(name: &str) -> (Rig, Vec<f32>, Vec<f32>, oneamp_core::PlaybackInstance) {
    let (a, sa) = wav_file(&format!("{name}-a.wav"), 41, 48000, 2, 96000);
    let (b, sb) = wav_file(&format!("{name}-b.wav"), 42, 48000, 2, 48000);
    let mut rig = Rig::new(EngineConfig::default(), Pace::RealTime(1.0));
    rig.send(AudioCommand::Load {
        media: MediaDescriptor::file(&a),
        paused: false,
    });
    rig.send(AudioCommand::SetNext(Some(MediaDescriptor::file(&b))));
    let first = loaded(&mut rig);
    rig.wait_for(
        T,
        |e| matches!(e, AudioEvent::Position { position, .. } if position.as_millis() >= 1700),
    );
    assert_eq!(rig.engine.snapshot().instance, Some(first));
    (rig, sa, sb, first)
}

#[test]
fn a_seek_at_the_end_of_a_media_stays_in_it() {
    let (mut rig, sa, sb, first) = hearing_the_end_of_a("end-seek");
    rig.send(AudioCommand::Seek(Duration::from_secs(1)));
    let AudioEvent::Seeked { instance, position } =
        rig.wait_for(T, |e| matches!(e, AudioEvent::Seeked { .. }))
    else {
        unreachable!()
    };
    assert_eq!((instance, position), (first, Duration::from_secs(1)));
    let second = loaded(&mut rig);
    assert_ne!(first, second);
    rig.finished(T);
    let out = audible(&rig.take());
    // Heard again from there, past the fade that starts it, then joined
    // to its successor as before.
    let again = &sa[(48000 + 960) * 2..];
    let later = &out[1700 * 48 * 2..];
    let at = find(later, &again[..2000]).expect("the end of the first media");
    let later = &later[at..];
    assert_eq!(later[..again.len()], again[..]);
    assert_eq!(later[again.len()..][..sb.len()], sb[..]);
}

#[test]
fn a_new_output_at_the_end_of_a_media_goes_on_with_it() {
    let (mut rig, sa, sb, first) = hearing_the_end_of_a("end-output");
    rig.send(AudioCommand::SetOutputDevice(Some("another".into())));
    let AudioEvent::Seeked { instance, position } =
        rig.wait_for(T, |e| matches!(e, AudioEvent::Seeked { .. }))
    else {
        unreachable!()
    };
    assert_eq!(instance, first);
    assert!((1700..2000).contains(&position.as_millis()), "{position:?}");
    assert_ne!(first, loaded(&mut rig));
    rig.finished(T);
    let out = audible(&rig.take());
    let end = &sa[sa.len() - 2000..];
    let at = find(&out, end).expect("the end of the first media");
    assert_eq!(out[at + end.len()..][..sb.len()], sb[..]);
}

#[test]
fn seeking_to_the_last_seconds_and_past_the_end_works() {
    let (path, src) = wav_file("tail.wav", 4, 48000, 2, 48000 * 3);
    let mut rig = Rig::new(EngineConfig::default(), Pace::Free);
    rig.send(AudioCommand::Load {
        media: MediaDescriptor::file(&path),
        paused: true,
    });
    rig.wait_state(T, PlayerState::Ready);
    // 0.5 s before the end: the old engine clamped this to end - 2 s.
    rig.send(AudioCommand::Seek(Duration::from_millis(2500)));
    rig.wait_for(T, |e| matches!(e, AudioEvent::Seeked { .. }));
    rig.send(AudioCommand::Resume);
    rig.finished(T);
    let out = rig.take();
    let tail = &src[48000 * 5..];
    assert_eq!(out[..tail.len()], tail[..]);

    // Past the end: reaches the end, finishes normally.
    rig.send(AudioCommand::Load {
        media: MediaDescriptor::file(&path),
        paused: false,
    });
    rig.wait_state(T, PlayerState::Playing);
    rig.send(AudioCommand::Seek(Duration::from_secs(60)));
    rig.finished(T);
}

#[test]
fn gapless_join_has_no_loss_or_duplication() {
    let (a, sa) = wav_file("ga.wav", 5, 44100, 2, 30000);
    let (b, sb) = wav_file("gb.wav", 6, 44100, 2, 25000);
    let mut rig = Rig::new(EngineConfig::default(), Pace::Free);
    rig.send(AudioCommand::Load {
        media: MediaDescriptor::file(&a),
        paused: false,
    });
    rig.send(AudioCommand::SetNext(Some(MediaDescriptor::file(&b))));
    let first = loaded(&mut rig);
    let second = loaded(&mut rig);
    assert_ne!(first, second);
    rig.finished(T);
    let out = rig.take();
    let mut expect = sa.clone();
    expect.extend(&sb);
    assert_eq!(out[..expect.len()], expect[..]);
    assert_eq!(
        rig.events
            .iter()
            .filter(|e| matches!(e, AudioEvent::Finished))
            .count(),
        1
    );
}

#[test]
fn fixed_output_joins_different_rates_gaplessly() {
    let (a, sa) = wav_file("fa.wav", 7, 44100, 2, 44100);
    let (b, _) = wav_file("fb.wav", 8, 48000, 1, 24000);
    let cfg = EngineConfig {
        output_policy: OutputPolicy::Fixed {
            sample_rate: 48000,
            channels: 2,
        },
        ..Default::default()
    };
    let mut rig = Rig::new(cfg, Pace::Free);
    rig.send(AudioCommand::Load {
        media: MediaDescriptor::file(&a),
        paused: false,
    });
    rig.send(AudioCommand::SetNext(Some(MediaDescriptor::file(&b))));
    rig.finished(T);
    let out = rig.take();
    let snap_reopens = rig
        .events
        .iter()
        .filter(|e| matches!(e, AudioEvent::OutputChanged(_)))
        .count();
    assert_eq!(snap_reopens, 1, "one output for both rates");
    // 1 s at 44.1 k → exactly 48 000 frames, then 24 000 mono frames
    // duplicated to stereo: no gap, no overlap.
    let audio = &out[..(48000 + 24000) * 2];
    let b_start = 48000 * 2;
    assert_eq!(audio[b_start], audio[b_start + 1], "mono duplicated");
    assert!(audio[..b_start].iter().any(|&s| s != 0.0));
    let _ = sa;
    // The second media is the untouched mono source on both channels.
    let (_, sb) = common::wav(8, 48000, 1, 24000);
    let got_b: Vec<f32> = audio[b_start..].chunks(2).map(|f| f[0]).collect();
    assert_eq!(got_b, sb);
}

#[test]
fn native_policy_reopens_for_a_new_format_without_the_host() {
    let (a, sa) = wav_file("na.wav", 9, 44100, 2, 8000);
    let (b, sb) = wav_file("nb.wav", 10, 48000, 2, 8000);
    let mut rig = Rig::new(EngineConfig::default(), Pace::Free);
    rig.send(AudioCommand::Load {
        media: MediaDescriptor::file(&a),
        paused: false,
    });
    rig.send(AudioCommand::SetNext(Some(MediaDescriptor::file(&b))));
    rig.finished(T);
    let out = rig.take();
    assert!(find(&out, &sa[..400]).is_some());
    let at = find(&out, &sb[..400]).expect("second media played");
    assert_eq!(&out[at..at + sb.len()], &sb[..]);
    assert_eq!(
        rig.events
            .iter()
            .filter(|e| matches!(e, AudioEvent::OutputChanged(_)))
            .count(),
        2
    );
}

#[test]
fn crossfade_overlaps_by_its_length_and_keeps_each_media_gain() {
    let (a, sa) = wav_file("xa.wav", 11, 48000, 2, 48000);
    let (b, sb) = wav_file("xb.wav", 12, 48000, 2, 48000);
    let mut rig = Rig::new(EngineConfig::default(), Pace::Free);
    rig.send(AudioCommand::SetCrossfade(true, 0.5));
    rig.send(AudioCommand::SetReplayGainMode(
        oneamp_core::ReplayGainMode::Track,
    ));
    // A carries a -6.02 dB track gain from the host, B none.
    let half = oneamp_core::MediaGain {
        track_gain_db: Some(-6.0206),
        ..Default::default()
    };
    rig.send(AudioCommand::Load {
        media: MediaDescriptor::file(&a).with_gain(half),
        paused: false,
    });
    rig.send(AudioCommand::SetNext(Some(MediaDescriptor::file(&b))));
    rig.finished(T);
    let out = rig.take();
    // Non-silent span: 1 s + 1 s − 0.5 s overlap, to the frame.
    let last = out.iter().rposition(|&s| s != 0.0).unwrap() / 2;
    let first = out.iter().position(|&s| s != 0.0).unwrap() / 2;
    assert_eq!(last - first + 1, 72_000);
    // Before the fade: A at its own gain.
    for i in (0..20_000).step_by(997) {
        assert!((out[i] - sa[i] * 0.5).abs() < 1e-4, "A at {i}");
    }
    // After the fade: B untouched (its gain is unity, not A's).
    let b_solo = 24_000 * 2;
    let got = &out[48_000 * 2..72_000 * 2];
    assert_eq!(got, &sb[b_solo..]);
}

#[test]
fn repeat_one_replays_gaplessly_and_stops_when_turned_off() {
    let (a, sa) = wav_file("r1.wav", 13, 48000, 2, 12000);
    let mut rig = Rig::new(EngineConfig::default(), Pace::Free);
    rig.send(AudioCommand::SetRepeatMode(RepeatMode::One));
    rig.send(AudioCommand::Load {
        media: MediaDescriptor::file(&a),
        paused: false,
    });
    let i1 = loaded(&mut rig);
    let i2 = loaded(&mut rig);
    assert_ne!(i1, i2, "each pass is its own instance");
    rig.send(AudioCommand::SetRepeatMode(RepeatMode::Off));
    rig.finished(T);
    let out = rig.take();
    let n = sa.len();
    assert_eq!(&out[..n], &sa[..]);
    assert_eq!(&out[n..2 * n], &sa[..], "second pass joins with no gap");
}

#[test]
fn replacing_the_next_media_cancels_the_old_preparation() {
    // Long enough that the replacement arrives before A's end is
    // written to the output (the transition is committed then).
    let (a, sa) = wav_file("qa.wav", 14, 48000, 2, 96000);
    let (b, sb) = wav_file("qb.wav", 15, 48000, 2, 6000);
    let (c, sc) = wav_file("qc.wav", 16, 48000, 2, 6000);
    let cfg = EngineConfig {
        preload_lead: Duration::from_secs(60),
        ..Default::default()
    };
    let mut rig = Rig::new(cfg, Pace::RealTime(2.0));
    rig.send(AudioCommand::Load {
        media: MediaDescriptor::file(&a),
        paused: false,
    });
    rig.send(AudioCommand::SetNext(Some(MediaDescriptor::file(&b))));
    rig.wait_for(T, |e| matches!(e, AudioEvent::NextPrepared { .. }));
    rig.send(AudioCommand::SetNext(Some(MediaDescriptor::file(&c))));
    rig.finished(T);
    let out = audible(&rig.take());
    assert!(find(&out, &sa[..200]).is_some());
    assert!(
        find(&out, &sb[..200]).is_none(),
        "replaced media must not play"
    );
    let at = find(&out, &sc[..200]).expect("replacement played");
    assert_eq!(&out[at..at + sc.len()], &sc[..]);
}

#[test]
fn abandoned_loads_never_leak_into_the_next_one() {
    let (a, _) = wav_file("la.wav", 17, 48000, 2, 48000);
    let (b, sb) = wav_file("lb.wav", 18, 48000, 2, 9600);
    let mut rig = Rig::new(EngineConfig::default(), Pace::Free);
    let mut ids = Vec::new();
    for i in 0..40 {
        ids.push(rig.send(match i % 4 {
            0 => AudioCommand::Load {
                media: MediaDescriptor::file(&a),
                paused: false,
            },
            1 => AudioCommand::Seek(Duration::from_millis(300)),
            2 => AudioCommand::Pause,
            _ => AudioCommand::Stop,
        }));
    }
    let last = rig.send(AudioCommand::Load {
        media: MediaDescriptor::file(&b),
        paused: false,
    });
    rig.finished(T);
    // Exactly one TrackLoaded after the final load, for its instance.
    let done = rig
        .events
        .iter()
        .position(|e| matches!(e, AudioEvent::CommandCompleted { id, .. } if *id == last))
        .expect("last load completed");
    let instance = match &rig.events[done] {
        AudioEvent::CommandCompleted { instance, .. } => instance.unwrap(),
        _ => unreachable!(),
    };
    let loads_after: Vec<_> = rig.events[done.saturating_sub(1)..]
        .iter()
        .filter_map(|e| match e {
            AudioEvent::TrackLoaded { instance, .. } => Some(*instance),
            _ => None,
        })
        .collect();
    assert_eq!(loads_after, vec![instance]);
    // Each command got at most one completion.
    for id in ids {
        let n = rig
            .events
            .iter()
            .filter(|e| matches!(e, AudioEvent::CommandCompleted { id: i, .. } if *i == id))
            .count();
        assert!(n <= 1);
    }
    let out = rig.take();
    let at = find(&out, &sb[..200]).expect("final media played");
    assert_eq!(&out[at..at + sb.len()], &sb[..]);
}

#[test]
fn a_slow_event_consumer_keeps_memory_bounded() {
    let (a, _) = wav_file("slow.wav", 19, 48000, 2, 48000);
    let cfg = EngineConfig {
        event_capacity: 16,
        ..Default::default()
    };
    let rig = Rig::new(cfg, Pace::RealTime(4.0));
    for _ in 0..30 {
        rig.send(AudioCommand::SetVolume(0.5));
        rig.send(AudioCommand::SetRepeatMode(RepeatMode::Off));
    }
    rig.send(AudioCommand::Load {
        media: MediaDescriptor::file(&a),
        paused: false,
    });
    std::thread::sleep(Duration::from_millis(400));
    // Nobody read anything: still bounded, losses counted.
    let snap = rig.engine.snapshot();
    assert!(snap.diagnostics.events_dropped > 0);
    let mut n = 0;
    let mut reported = false;
    while let Some(e) = rig.engine.try_recv_event() {
        reported |= matches!(e, AudioEvent::EventsDropped(_));
        n += 1;
    }
    assert!(n <= 17, "{n} events queued");
    assert!(reported);
}

#[test]
fn surround_is_folded_for_a_stereo_chain_or_passed_through() {
    let (p, _) = wav_file("six.wav", 20, 48000, 6, 4800);
    let mut rig = Rig::new(EngineConfig::default(), Pace::Free);
    rig.send(AudioCommand::Load {
        media: MediaDescriptor::file(&p),
        paused: false,
    });
    rig.wait_state(T, PlayerState::Playing);
    let snap = rig.engine.snapshot();
    assert_eq!(snap.output.as_ref().unwrap().input_channels, 2);
    assert_eq!(snap.processing.chain.fold_down_from.as_deref(), Some("5.1"));
    rig.finished(T);

    let settings = AudioSettings {
        multichannel: MultichannelMode::Passthrough,
        ..Default::default()
    };
    rig.send(AudioCommand::ApplySettings(Box::new(settings)));
    rig.send(AudioCommand::Load {
        media: MediaDescriptor::file(&p),
        paused: false,
    });
    rig.wait_state(T, PlayerState::Playing);
    let snap = rig.engine.snapshot();
    assert_eq!(snap.output.as_ref().unwrap().input_channels, 6);
    assert_eq!(snap.processing.chain.fold_down_from, None);
}

#[test]
fn audible_position_tracks_what_the_device_consumed() {
    let (p, _) = wav_file("pos.wav", 21, 48000, 2, 48000 * 3);
    let mut rig = Rig::new(EngineConfig::default(), Pace::RealTime(1.0));
    rig.handle.set_latency(Duration::ZERO);
    rig.send(AudioCommand::Load {
        media: MediaDescriptor::file(&p),
        paused: false,
    });
    rig.wait_state(T, PlayerState::Playing);
    std::thread::sleep(Duration::from_millis(800));
    let consumed = audible(&rig.collected.lock().unwrap()).len() as f64 / 2.0 / 48000.0;
    let snap = rig.engine.snapshot();
    let pos = snap.position.as_secs_f64();
    // The device has consumed `consumed` s; the decoder is ~0.5 s+ ahead.
    // Snapshot granularity 50 ms.
    assert!(
        (pos - consumed).abs() < 0.08,
        "position {pos} vs consumed {consumed}"
    );
    assert!(snap.decoded_position.as_secs_f64() > pos + 0.2);
}

#[test]
fn route_change_reopens_and_resumes_from_the_audible_frame() {
    let (p, src) = wav_file("route.wav", 22, 48000, 2, 48000 * 2);
    let mut rig = Rig::new(EngineConfig::default(), Pace::RealTime(2.0));
    rig.handle.set_latency(Duration::ZERO);
    rig.send(AudioCommand::Load {
        media: MediaDescriptor::file(&p),
        paused: false,
    });
    rig.wait_state(T, PlayerState::Playing);
    std::thread::sleep(Duration::from_millis(300));
    rig.handle
        .report_fault(oneamp_core::output::OutputFault::RouteChanged);
    rig.finished(T);
    let reopened = rig
        .events
        .iter()
        .filter(|e| matches!(e, AudioEvent::OutputChanged(_)))
        .count();
    assert_eq!(reopened, 2);
    // Every source frame was heard; at most the few frames in flight at
    // the switch may repeat.
    let out = audible(&rig.take());
    let probe_end = &src[src.len() - 2000..];
    assert!(find(&out, probe_end).is_some(), "played to the end");
    let nonzero = out.iter().filter(|&&s| s != 0.0).count();
    assert!(nonzero >= src.iter().filter(|&&s| s != 0.0).count());
}

#[test]
fn selecting_a_device_applies_to_what_is_playing() {
    let p = tone_file("device.wav", 48000, 3.0);
    let mut rig = Rig::new(EngineConfig::default(), Pace::RealTime(1.0));
    rig.send(AudioCommand::Load {
        media: MediaDescriptor::file(&p),
        paused: false,
    });
    rig.wait_state(T, PlayerState::Playing);
    std::thread::sleep(Duration::from_millis(200));
    let opened = |rig: &mut Rig| {
        std::thread::sleep(Duration::from_millis(200));
        while let Some(e) = rig.engine.try_recv_event() {
            rig.events.push(e);
        }
        let is_open = |e: &&AudioEvent| matches!(e, AudioEvent::OutputChanged(_));
        rig.events.iter().filter(is_open).count()
    };
    assert_eq!(opened(&mut rig), 1);
    rig.send(AudioCommand::SetOutputDevice(Some("other".into())));
    assert_eq!(opened(&mut rig), 2, "reopened on the selected device");
    rig.send(AudioCommand::SetOutputDevice(Some("other".into())));
    assert_eq!(opened(&mut rig), 2, "already there");
    let snap = rig.engine.snapshot();
    assert_eq!(snap.state, PlayerState::Playing);
    let at = snap.position.as_secs_f64();
    assert!((0.6..1.2).contains(&at), "goes on from {at}");
}

#[test]
fn a_route_change_during_the_last_second_still_finishes() {
    let p = tone_file("last-second.wav", 48000, 0.8);
    let mut rig = Rig::new(EngineConfig::default(), Pace::RealTime(1.0));
    rig.send(AudioCommand::Load {
        media: MediaDescriptor::file(&p),
        paused: false,
    });
    rig.wait_state(T, PlayerState::Playing);
    // Everything is decoded and queued by now; the output is draining.
    std::thread::sleep(Duration::from_millis(500));
    rig.send(AudioCommand::OutputRouteChanged);
    rig.finished(Duration::from_secs(3));
}

#[test]
fn no_transport_command_clicks() {
    let a = tone_file("click-a.wav", 48000, 3.0);
    // Another rate: the output itself has to be replaced.
    let b = tone_file("click-b.wav", 44100, 3.0);
    let mut rig = Rig::new(EngineConfig::default(), Pace::RealTime(1.0));
    let load = |path: &std::path::Path| AudioCommand::Load {
        media: MediaDescriptor::file(path),
        paused: false,
    };
    let after = |rig: &mut Rig, name: &str, cmd: AudioCommand| {
        rig.wait_state(T, PlayerState::Playing);
        std::thread::sleep(Duration::from_millis(130));
        rig.send(cmd);
        std::thread::sleep(Duration::from_millis(130));
        let step = steepest_step(&rig.take());
        assert!(step < 0.01, "{name}: a step of {step}");
    };
    rig.send(load(&a));
    after(
        &mut rig,
        "seek",
        AudioCommand::Seek(Duration::from_millis(1005)),
    );
    after(&mut rig, "load, same format", load(&a));
    after(&mut rig, "load, other format", load(&b));
    after(&mut rig, "output route", AudioCommand::OutputRouteChanged);
    after(&mut rig, "pause", AudioCommand::Pause);
    rig.send(AudioCommand::Resume);
    after(&mut rig, "stop", AudioCommand::Stop);
    assert_eq!(rig.handle.format(), None, "stop releases the device");
}

/// Up to a second is decoded ahead: a setting applies to that too.
#[test]
fn a_setting_is_heard_at_once() {
    let path = tone_file("at-once.wav", 48000, 5.0);
    let mut rig = Rig::new(EngineConfig::default(), Pace::RealTime(1.0));
    rig.send(AudioCommand::Load {
        media: MediaDescriptor::file(&path),
        paused: false,
    });
    rig.wait_state(T, PlayerState::Playing);
    std::thread::sleep(Duration::from_millis(500));
    // The level of each side after a tenth of a second.
    let after = |cmd: AudioCommand| {
        rig.take();
        rig.send(cmd);
        std::thread::sleep(Duration::from_millis(100));
        let heard = rig.take();
        assert!(steepest_step(&heard) < 0.01);
        let end = &heard[heard.len() - 2 * 960..];
        let peak = |side: usize| {
            let side = end.iter().skip(side).step_by(2);
            side.fold(0.0f32, |m, s| m.max(s.abs()))
        };
        [peak(0), peak(1)]
    };
    let near = |[left, right]: [f32; 2], expected: [f32; 2]| {
        let off = (left - expected[0]).abs().max((right - expected[1]).abs());
        assert!(off < 0.01, "{left} {right}, not {expected:?}");
    };
    let quiet = EqCurve {
        preamp_db: -6.0206,
        ..EqCurve::default()
    };
    near(after(AudioCommand::SetEqualizerEnabled(true)), [0.5; 2]);
    near(after(AudioCommand::SetEqualizerCurve(quiet)), [0.25; 2]);
    near(after(AudioCommand::SetEqualizerEnabled(false)), [0.5; 2]);
    near(after(AudioCommand::SetBalance(1.0)), [0.0, 0.5]);
    near(after(AudioCommand::SetBalance(0.0)), [0.5; 2]);
    near(after(AudioCommand::SetVolume(0.5)), [0.25; 2]);
    near(after(AudioCommand::SetMute(true)), [0.0; 2]);
    near(after(AudioCommand::SetMute(false)), [0.25; 2]);
}

/// Takes a while to open a device again.
struct Reluctant {
    pull: PullBackend,
    refuses: Arc<AtomicBool>,
}

impl OutputBackend for Reluctant {
    fn open(&mut self, request: &OutputRequest) -> Result<Output, PlayerError> {
        if self.refuses.load(Ordering::Relaxed) {
            return Err(PlayerError::new(ErrorCategory::Output, "busy"));
        }
        self.pull.open(request)
    }

    fn name(&self) -> &str {
        "reluctant"
    }
}

#[test]
fn a_device_that_comes_back_gets_what_was_playing() {
    let (path, _) = wav_file("back.wav", 26, 48000, 6, 48000 * 3);
    let refuses = Arc::new(AtomicBool::new(false));
    let wrap = |pull| -> Box<dyn OutputBackend> {
        let refuses = refuses.clone();
        Box::new(Reluctant { pull, refuses })
    };
    let mut rig = Rig::with_backend(EngineConfig::default(), wrap, Pace::RealTime(2.0));
    rig.send(AudioCommand::Load {
        media: MediaDescriptor::file(&path),
        paused: false,
    });
    rig.wait_state(T, PlayerState::Playing);
    std::thread::sleep(Duration::from_millis(200));
    // This is for the next media: the one that plays was folded down.
    let settings = AudioSettings {
        multichannel: MultichannelMode::Passthrough,
        ..Default::default()
    };
    rig.send(AudioCommand::ApplySettings(Box::new(settings)));
    refuses.store(true, Ordering::Relaxed);
    let lost = OutputFault::DeviceLost("unplugged".into());
    rig.handle.report_fault(lost);
    rig.wait_for(T, |e| matches!(e, AudioEvent::Error { fatal: false, .. }));
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(rig.handle.format(), None);
    refuses.store(false, Ordering::Relaxed);
    rig.wait_for(
        T,
        |e| matches!(e, AudioEvent::OutputChanged(info) if info.input_channels == 2),
    );
    rig.finished(T);
}

#[test]
fn a_fade_out_ends_in_a_pause_and_leaves_the_volume_alone() {
    let a = tone_file("fade.wav", 48000, 5.0);
    let mut rig = Rig::new(EngineConfig::default(), Pace::RealTime(1.0));
    let peak = |out: &[f32]| out.iter().fold(0.0f32, |m, s| m.max(s.abs()));
    let listen = |rig: &mut Rig, ms: u64| {
        rig.take();
        std::thread::sleep(Duration::from_millis(ms));
        rig.take()
    };
    rig.send(AudioCommand::SetVolume(0.8));
    rig.send(AudioCommand::Load {
        media: MediaDescriptor::file(&a),
        paused: false,
    });
    rig.wait_state(T, PlayerState::Playing);
    listen(&mut rig, 100);
    let full = peak(&listen(&mut rig, 100));
    assert!((full - 0.4).abs() < 0.01, "{full}");

    // Called off half-way: back to the full level, without a click.
    rig.send(AudioCommand::FadeOut(Some(Duration::from_millis(400))));
    let mut heard = listen(&mut rig, 250);
    assert!(peak(&heard[heard.len() - 1000..]) < 0.25 * full);
    rig.send(AudioCommand::FadeOut(None));
    std::thread::sleep(Duration::from_millis(100));
    heard.extend(rig.take());
    assert!((peak(&heard[heard.len() - 1000..]) - full).abs() < 0.01);
    assert!(steepest_step(&heard) < 0.01);

    // Left to its end: silence, then a pause.
    rig.send(AudioCommand::FadeOut(Some(Duration::from_millis(300))));
    rig.wait_for(T, |e| matches!(e, AudioEvent::Paused));
    std::thread::sleep(Duration::from_millis(60));
    let heard = rig.take();
    assert!(steepest_step(&heard) < 0.01);
    assert!(peak(&heard[heard.len() - 1000..]) < 0.01);
    assert_eq!(rig.engine.snapshot().volume, 0.8);

    rig.send(AudioCommand::Resume);
    listen(&mut rig, 100);
    assert!((peak(&listen(&mut rig, 100)) - full).abs() < 0.01);
}

#[test]
fn an_auto_preset_starts_with_the_first_sample_of_its_media() {
    let (a, sa) = wav_file("first-a.wav", 27, 48000, 2, 24000);
    let (b, sb) = wav_file("first-b.wav", 28, 48000, 2, 24000);
    let mut rig = Rig::new(EngineConfig::default(), Pace::Free);
    let half = EqCurve {
        preamp_db: -6.0206,
        ..EqCurve::default()
    };
    rig.send(AudioCommand::SetEqualizerEnabled(true));
    rig.send(AudioCommand::SetEqAutoPreset(
        MediaId::from_path(&b),
        Some(half),
    ));
    rig.send(AudioCommand::SetEqAuto(true));
    rig.send(AudioCommand::Load {
        media: MediaDescriptor::file(&a),
        paused: false,
    });
    rig.send(AudioCommand::SetNext(Some(MediaDescriptor::file(&b))));
    rig.finished(T);
    let out = rig.take();
    let (first, second) = out.split_at(sa.len());
    assert_eq!(first, sa);
    // A glide of 10 ms from there on.
    let glide = 2 * 480;
    let ratio = |n: usize| second[n] / sb[n];
    assert!((ratio(20) - 0.99).abs() < 0.005, "{}", ratio(20));
    for n in (glide..sb.len()).step_by(997) {
        assert!((ratio(n) - 0.5).abs() < 1e-3, "{} at {n}", ratio(n));
    }
}

#[test]
fn a_rate_no_chain_works_at_is_played_at_a_multiple_of_it() {
    for (rate, played_at) in [(4_000, 8_000), (768_000, 384_000)] {
        let name = format!("rate-{rate}.wav");
        let (path, _) = wav_file(&name, 29, rate, 2, rate as usize / 4);
        let mut rig = Rig::new(EngineConfig::default(), Pace::Free);
        rig.send(AudioCommand::Load {
            media: MediaDescriptor::file(&path),
            paused: false,
        });
        rig.finished(T);
        let format = |e: &AudioEvent| match e {
            AudioEvent::OutputChanged(info) => Some((info.input_rate, info.input_channels)),
            _ => None,
        };
        assert_eq!(rig.events.iter().find_map(format), Some((played_at, 2)));
        assert_eq!(rig.take().len(), 2 * played_at as usize / 4);
    }
}

#[test]
fn eq_auto_follows_the_media_and_never_overwrites_the_global_curve() {
    let (a, _) = wav_file("eqa.wav", 24, 48000, 2, 24000);
    let (b, _) = wav_file("eqb.wav", 25, 48000, 2, 24000);
    let mut rig = Rig::new(EngineConfig::default(), Pace::RealTime(2.0));
    let global = EqCurve::new(EqBands::Iso, [1.0; 10]);
    let preset = EqCurve::new(EqBands::Winamp, [6.0; 10]);
    rig.send(AudioCommand::SetEqualizerCurve(global));
    rig.send(AudioCommand::SetEqAutoPreset(
        MediaId::from_path(&a),
        Some(preset),
    ));
    rig.send(AudioCommand::SetEqAuto(true));
    rig.send(AudioCommand::Load {
        media: MediaDescriptor::file(&a),
        paused: false,
    });
    rig.send(AudioCommand::SetNext(Some(MediaDescriptor::file(&b))));
    rig.wait_for(T, |e| matches!(e, AudioEvent::EqAutoApplied(Some(_))));
    let snap = rig.engine.snapshot();
    assert_eq!(snap.eq.active, preset);
    assert_eq!(snap.eq.global, global, "preset never becomes global");
    // The next media has no preset: back to the global curve.
    rig.wait_for(T, |e| matches!(e, AudioEvent::EqAutoApplied(None)));
    assert_eq!(rig.engine.snapshot().eq.active, global);
    rig.finished(T);

    // A hand edit while a preset plays makes the edited curve global.
    rig.send(AudioCommand::Load {
        media: MediaDescriptor::file(&a),
        paused: false,
    });
    rig.wait_for(T, |e| matches!(e, AudioEvent::EqAutoApplied(Some(_))));
    let edited = preset.with_band(0, 2.0);
    rig.send(AudioCommand::SetEqualizerCurve(edited));
    rig.wait_for(T, |e| matches!(e, AudioEvent::EqAutoApplied(None)));
    let snap = rig.engine.snapshot();
    assert_eq!(snap.eq.global, edited);
    assert_eq!(snap.eq.auto_for, None);
}

/// Media on a damaged disk: nothing can be read past `good` bytes, except
/// the last 1024, where opening it looks for tags.
#[derive(Debug, Clone)]
struct Damaged {
    data: Cursor<Vec<u8>>,
    good: u64,
}

impl Read for Damaged {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let at = self.data.position();
        if at + 1024 >= self.data.get_ref().len() as u64 {
            return self.data.read(buf);
        }
        let left = self.good.saturating_sub(at) as usize;
        if left == 0 {
            return Err(std::io::Error::other("input/output error"));
        }
        let n = left.min(buf.len());
        self.data.read(&mut buf[..n])
    }
}

impl Seek for Damaged {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        self.data.seek(pos)
    }
}

impl MediaSource for Damaged {
    fn is_seekable(&self) -> bool {
        true
    }
    fn byte_len(&self) -> Option<u64> {
        Some(self.data.get_ref().len() as u64)
    }
}

impl SourceFactory for Damaged {
    fn open(&self, _: &CancelToken) -> Result<Box<dyn MediaSource>, PlayerError> {
        Ok(Box::new(self.clone()))
    }
}

/// Wait for the error that stops the current media.
fn fatal(rig: &mut Rig) -> (MediaId, PlayerError) {
    let e = rig.wait_for(T, |e| matches!(e, AudioEvent::Error { fatal: true, .. }));
    match e {
        AudioEvent::Error {
            media_id, error, ..
        } => (media_id.expect("a media failed"), error),
        _ => unreachable!(),
    }
}

#[test]
fn what_was_decoded_before_a_failure_is_heard() {
    let (bytes, src) = wav(40, 48000, 2, 96000);
    let source = Damaged {
        data: Cursor::new(bytes),
        good: 44 + 48000 * 4,
    };
    let id = MediaId::new("damaged");
    let mut rig = Rig::new(EngineConfig::default(), Pace::Free);
    rig.send(AudioCommand::Load {
        media: MediaDescriptor::new(id.clone(), MediaLocation::Custom(Arc::new(source))),
        paused: false,
    });
    assert_eq!(fatal(&mut rig).0, id);
    assert_eq!(rig.engine.snapshot().state, PlayerState::Error);
    let out = audible(&rig.take());
    assert!(out.len() > 47000 * 2, "only {} frames heard", out.len() / 2);
    assert_eq!(out[..], src[..out.len()]);
}

#[test]
fn a_file_that_is_no_media_fails_for_good() {
    for (name, bytes) in [("empty.mp3", &b""[..]), ("text.flac", b"not a flac file")] {
        let path = temp_file(name, bytes);
        let mut rig = Rig::new(EngineConfig::default(), Pace::Free);
        rig.send(AudioCommand::Load {
            media: MediaDescriptor::file(&path),
            paused: false,
        });
        let (id, error) = fatal(&mut rig);
        assert_eq!(id, MediaId::from_path(&path));
        assert!(!error.recoverable, "{name}: {error}");
        assert_ne!(error.category, ErrorCategory::Network, "{name}: {error}");
    }
}

#[test]
fn a_next_media_that_failed_can_be_replaced_gaplessly() {
    let (a, sa) = wav_file("nf-a.wav", 41, 48000, 2, 48000);
    let (b, sb) = wav_file("nf-b.wav", 42, 48000, 2, 24000);
    let mut rig = Rig::new(EngineConfig::default(), Pace::RealTime(1.0));
    rig.send(AudioCommand::Load {
        media: MediaDescriptor::file(&a),
        paused: false,
    });
    let gone = MediaDescriptor::file("/definitely/not/here.wav");
    rig.send(AudioCommand::SetNext(Some(gone.clone())));
    let failed = rig.wait_for(T, |e| matches!(e, AudioEvent::NextFailed { .. }));
    let AudioEvent::NextFailed { media_id, error } = failed else {
        unreachable!()
    };
    assert_eq!(media_id, gone.id);
    assert_eq!(error.category, ErrorCategory::NotFound);
    rig.send(AudioCommand::SetNext(Some(MediaDescriptor::file(&b))));
    rig.finished(T);
    let out = audible(&rig.take());
    let played = [&sa[..], &sb[..]].concat();
    assert_eq!(out[..played.len()], played[..]);
}
