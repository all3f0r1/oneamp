use super::*;

const RATE: u32 = 48_000;

fn stereo() -> (RingWriter, RingReader) {
    ring(RATE, 2, RATE, 2).unwrap()
}

/// One treatment for all there is, the samples being the media's own.
fn treat(w: &mut RingWriter, params: DspParams) {
    w.plan(&[Stretch {
        from: 0,
        params,
        exact: true,
    }]);
}

fn volume(volume: f32) -> DspParams {
    DspParams {
        volume,
        ..DspParams::default()
    }
}

/// A 100 Hz tone at -6 dBFS: its own steepest step is 0.0066, so any
/// larger jump between two frames is a click.
fn tone(from: usize, frames: usize) -> Vec<f32> {
    (from..from + frames)
        .flat_map(|n| {
            let s = 0.5 * (std::f32::consts::TAU * 100.0 * n as f32 / RATE as f32).cos();
            [s, s]
        })
        .collect()
}

/// Every frame tells its place, from 1 on.
fn counter(frames: usize) -> Vec<f32> {
    let frame = |n| [n as f32 / 65_536.0; 2];
    (1..=frames).flat_map(frame).collect()
}

fn play(r: &mut RingReader, frames: usize) -> Vec<f32> {
    let mut out = vec![0.0; frames * 2];
    for block in out.chunks_mut(256 * 2) {
        r.render(block);
    }
    out
}

fn steepest_step(out: &[f32]) -> f32 {
    out.chunks(2)
        .zip(out.chunks(2).skip(1))
        .fold(0.0, |m, (a, b)| m.max((b[0] - a[0]).abs()))
}

fn is_silence(out: &[f32]) -> bool {
    out.iter().all(|&s| s == 0.0)
}

/// Where `sound` begins in `out`, in frames.
fn find(sound: &[f32], out: &[f32]) -> Option<usize> {
    let found = out.windows(4).position(|x| x == &sound[..4]);
    found.map(|at| at / 2)
}

#[test]
fn a_write_never_drops_anything() {
    let (mut w, mut r) = ring(8_000, 1, 8_000, 1).unwrap();
    // The ring holds 8000 samples: the rest waits.
    let sound: Vec<f32> = (1..=12_000).map(|n| n as f32 / 12_000.0).collect();
    w.write(&sound);
    assert_eq!(w.buffered_frames(), 12_000);
    assert!(!w.wants_data());
    w.finish();
    let mut out = vec![0.0; 14_000];
    for block in out.chunks_mut(2_000) {
        r.render(block);
        assert!(!w.is_drained());
    }
    assert_eq!(out[..12_000], sound);
    // The last sample is let go.
    assert!(is_silence(&out[12_160..]));
    assert_eq!(w.diagnostics().underruns, 0);
    assert_eq!(w.diagnostics().overflow_waits, 1);
}

#[test]
fn every_channel_is_heard_on_any_device() {
    let play = |channels: u16, device: u16, frame: &[f32]| {
        let (mut w, mut r) = ring(RATE, channels, RATE, device).unwrap();
        w.write(&frame.repeat(480));
        w.finish();
        let mut out = vec![0.0; 480 * usize::from(device)];
        assert_eq!(r.render(&mut out), 480);
        out[out.len() - usize::from(device)..].to_vec()
    };
    assert_eq!(play(1, 2, &[0.5]), [0.5, 0.5]);
    assert_eq!(play(2, 1, &[0.5, 0.0]), [0.25]);
    assert_eq!(play(2, 4, &[0.5, 0.25]), [0.5, 0.25, 0.0, 0.0]);
    for ch in (0..6).filter(|ch| *ch != 3) {
        // All but the LFE, which a fold-down leaves out.
        let mut frame = [0.0; 6];
        frame[ch] = 0.5;
        let heard: f32 = play(6, 2, &frame).iter().sum();
        assert!(heard > 0.05, "channel {ch}: {heard}");
    }
    assert_eq!(channel_mapping(2, 2), None);
    assert_eq!(channel_mapping(1, 2).as_deref(), Some("mono→2 copies"));
}

#[test]
fn nothing_written_after_a_clear_is_lost() {
    let (mut w, mut r) = stereo();
    w.write(&tone(0, 14_400));
    play(&mut r, 2_400);
    w.clear(Entry::TrackStart);
    // Written before the device asks for its next block.
    let new = counter(4_800);
    w.write(&new);
    w.finish();
    let out = play(&mut r, 9_600);
    let at = 2 * find(&new, &out).expect("first new frame");
    assert_eq!(out[at..at + new.len()], new);
}

#[test]
fn a_change_is_heard_in_the_next_block() {
    let (mut w, mut r) = stereo();
    treat(&mut w, volume(0.1));
    w.write(&[0.5; 2 * 24_000]);
    // Nothing to glide from.
    assert!(play(&mut r, 1_024).iter().all(|&s| s == 0.05));
    treat(&mut w, volume(0.2));
    let out = play(&mut r, 1_024);
    let ahead = 2 * 95;
    assert!(out[..ahead].iter().all(|&s| s == 0.05), "the look-ahead");
    let glide = &out[ahead..ahead + 2 * 480];
    assert!(glide.is_sorted());
    let after = &out[ahead + 2 * 480..];
    assert!(after.iter().all(|&s| (s - 0.1).abs() < 1e-7));
    // A change during a pause is there when it ends.
    w.set_paused(true);
    play(&mut r, 1_024);
    treat(&mut w, volume(0.0));
    w.set_paused(false);
    assert!(is_silence(&play(&mut r, 4_800)[ahead..]));
}

#[test]
fn a_change_planned_for_a_frame_starts_at_that_frame() {
    let from_frame = |rate: u32, at: usize| {
        let (mut w, mut r) = ring(rate, 2, RATE, 2).unwrap();
        // Ahead of the audio, and again with some of it played.
        let plan = |first: u64| {
            let stretch = |from, volume| Stretch {
                from,
                params: DspParams {
                    volume,
                    ..DspParams::default()
                },
                exact: true,
            };
            [stretch(first, 0.5), stretch(at as u64, 0.25)]
        };
        w.plan(&plan(0));
        w.write(&vec![0.5; 2 * rate as usize / 2]);
        let mut out = play(&mut r, 1_024);
        w.plan(&plan(480));
        out.extend(play(&mut r, 9_000));
        // Past the ripple of the resampler's start.
        let changed = |s: &f32| *s < 0.2499;
        let first = out[2 * 500..].iter().position(changed).unwrap();
        500 + first / 2
    };
    assert_eq!(from_frame(RATE, 5_000), 5_000);
    // The same instant at the rate of the device.
    let resampled = from_frame(44_100, 4_410);
    assert!((4_800..=4_802).contains(&resampled), "{resampled}");
}

#[test]
fn what_is_untouched_is_known() {
    let (mut w, mut r) = stereo();
    treat(&mut w, volume(1.0));
    let sound = counter(48_000);
    w.write(&sound);
    assert_eq!(play(&mut r, 1_024), sound[..2 * 1_024]);
    let whole = Treatment {
        limited: false,
        bypassed: true,
        exact: true,
    };
    assert_eq!((w.treatment(), r.last_exact), (whole, true));
    treat(&mut w, volume(0.9));
    play(&mut r, 1_024);
    assert_eq!((w.treatment(), r.last_exact), (Treatment::default(), false));
    // Back, once the glide is over and out of the look-ahead.
    treat(&mut w, volume(1.0));
    play(&mut r, 512);
    assert!(!r.last_exact);
    play(&mut r, 512);
    let from = 3_072;
    assert_eq!(play(&mut r, 512), sound[2 * from..2 * (from + 512)]);
    assert_eq!((w.treatment(), r.last_exact), (whole, true));
    // Mixed or resampled on the way here.
    w.plan(&[Stretch {
        from: 0,
        params: volume(1.0),
        exact: false,
    }]);
    play(&mut r, 512);
    assert!(w.treatment().bypassed);
    assert!(!w.treatment().exact && !r.last_exact);
    // Muted: nothing a dither could help.
    treat(&mut w, volume(0.0));
    play(&mut r, 1_024);
    assert!(!w.treatment().exact && r.last_exact);
}

#[test]
fn silence_needs_no_dither() {
    let (mut w, mut r) = stereo();
    play(&mut r, 256);
    assert!(r.last_exact, "nothing written yet");
    w.write(&tone(0, 4_800));
    w.set_paused(true);
    play(&mut r, 4_800);
    assert!(r.last_exact, "paused");
}

#[test]
fn pausing_and_resuming_do_not_click() {
    let (mut w, mut r) = stereo();
    w.write(&tone(0, 24_000));
    let mut out = play(&mut r, 4_800);
    w.set_paused(true);
    out.extend(play(&mut r, 4_800));
    assert!(is_silence(&out[out.len() - 512..]));
    w.set_paused(false);
    out.extend(play(&mut r, 4_800));
    let step = steepest_step(&out);
    assert!(step < 0.01, "a step of {step}");
}

#[test]
fn a_seek_fades_out_then_in() {
    let (mut w, mut r) = stereo();
    w.write(&tone(0, 24_000));
    let mut out = play(&mut r, 4_800);
    w.clear(Entry::MidTrack);
    // Lands on the opposite crest: the worst jump there is.
    w.write(&tone(240, 24_000));
    out.extend(play(&mut r, 9_600));
    let step = steepest_step(&out);
    assert!(step < 0.01, "a step of {step}");
    // Back at full level once the fades are over.
    let end = &out[out.len() - 960..];
    assert!(end.iter().any(|&s| s > 0.499));
}

#[test]
fn running_dry_does_not_click_either() {
    let (mut w, mut r) = stereo();
    // Dries up on a crest, goes on, and is cleared once dry again. What
    // the look-ahead holds waits for what follows it.
    w.write(&tone(0, 14_496));
    let mut out = play(&mut r, 19_200);
    w.write(&tone(14_496, 24_000));
    out.extend(play(&mut r, 28_800));
    w.clear(Entry::MidTrack);
    w.write(&tone(0, 14_496));
    out.extend(play(&mut r, 14_401));
    w.clear(Entry::MidTrack);
    out.extend(play(&mut r, 4_800));
    let step = steepest_step(&out);
    assert!(step < 0.01, "a step of {step}");
    assert_eq!(w.diagnostics().underruns, 2);
}

#[test]
fn what_is_let_go_leaves_the_next_sound_alone() {
    let (mut w, mut r) = stereo();
    let mut ends_at = |level: f32, next: f32| {
        w.clear(Entry::TrackStart);
        w.write(&vec![level; 2 * 1_024]);
        w.finish();
        play(&mut r, 1_024);
        w.clear(Entry::TrackStart);
        w.write(&vec![next; 2 * 2_048]);
        w.finish();
        play(&mut r, 2_048)
    };
    ends_at(0.0, 0.0);
    let over_silence = ends_at(0.5, 0.0);
    assert!(over_silence.iter().rev().is_sorted());
    assert!(steepest_step(&over_silence) < 1e-3);
    assert!(over_silence[0] > 0.49 && over_silence[2 * 960] == 0.0);
    ends_at(0.0, 0.0);
    let over_sound = ends_at(0.5, 0.25);
    for (alone, with) in over_silence.iter().zip(over_sound) {
        assert!((with - alone - 0.25).abs() < 1e-6, "{alone} {with}");
    }
}

#[test]
fn nothing_starts_on_a_few_milliseconds_of_audio() {
    let (mut w, mut r) = stereo();
    let track = counter(48_000);
    // The rest of a packet a seek landed in.
    w.write(&track[..2 * 97]);
    assert!(is_silence(&play(&mut r, 480)));
    w.write(&track[2 * 97..2 * 14_400]);
    assert_eq!(play(&mut r, 4_800), track[..2 * 4_800]);
    assert_eq!(w.diagnostics().underruns, 0);
    // A dropout takes more to end.
    play(&mut r, 14_400);
    assert_eq!(w.diagnostics().underruns, 1);
    w.write(&track[..2 * 9_600]);
    assert!(is_silence(&play(&mut r, 4_800)));
    w.write(&track[2 * 9_600..2 * 24_000]);
    assert!(!is_silence(&play(&mut r, 4_800)));
}

#[test]
fn a_media_shorter_than_the_look_ahead_is_heard_whole() {
    let (mut w, mut r) = stereo();
    let track = counter(97);
    for frames in [97, 40, 1] {
        w.clear(Entry::TrackStart);
        w.write(&track[..2 * frames]);
        w.finish();
        let out = play(&mut r, 1_200);
        assert_eq!(out[..2 * frames], track[..2 * frames]);
        assert_eq!(w.buffered_frames(), 0);
    }
    assert_eq!(w.diagnostics().underruns, 0);
}

#[test]
fn a_track_starts_untouched_even_over_the_end_of_another() {
    let (mut w, mut r) = stereo();
    treat(&mut w, volume(1.0));
    let track = counter(2_400);
    // Loaded paused, then resumed.
    w.set_paused(true);
    w.write(&track);
    w.finish();
    play(&mut r, 512);
    w.set_paused(false);
    assert_eq!(play(&mut r, 2_400), track);
    assert!(r.last_exact);
    // Replacing one that plays.
    w.write(&tone(0, 9_600));
    play(&mut r, 2_400);
    w.clear(Entry::TrackStart);
    w.write(&track);
    w.finish();
    let out = play(&mut r, 4_800);
    let at = find(&track, &out).unwrap();
    assert_eq!(out[2 * at..2 * at + track.len()], track);
    assert!(at <= 960, "after the fade, no later: {at}");
}

#[test]
fn silence_is_reported_once_the_fade_is_over() {
    let (mut w, mut r) = stereo();
    assert!(w.is_silent(), "nothing played yet");
    w.write(&tone(0, 24_000));
    play(&mut r, 480);
    assert!(!w.is_silent());
    w.set_paused(true);
    play(&mut r, 480);
    assert!(!w.is_silent(), "still fading");
    play(&mut r, 960);
    assert!(w.is_silent());
}

#[test]
fn resampled_audio_starts_at_once_and_keeps_its_length() {
    let (mut w, mut r) = ring(44_100, 2, RATE, 2).unwrap();
    let input: Vec<f32> = (0..22_050)
        .flat_map(|n| {
            let s = 0.5 * (std::f32::consts::TAU * 100.0 * n as f32 / 44_100.0).cos();
            [s, s]
        })
        .collect();
    w.write(&input);
    w.finish();
    let mut out = vec![0.0; 48_000 * 2];
    let frames = r.read_available(&mut out);
    assert_eq!(frames, 24_000);
    let expected = tone(0, 24_000);
    for n in 500..23_500 {
        let e = (out[2 * n] - expected[2 * n]).abs();
        assert!(e < 1e-3, "off by {e} at {n}");
    }

    // Entering on a crest does not click through the resampler either.
    w.clear(Entry::MidTrack);
    w.write(&input);
    let step = steepest_step(&play(&mut r, 9_600));
    assert!(step < 0.0085, "a step of {step}");
}

/// A full-scale square wave: legal for the media, but band-limiting it rings
/// past full scale.
fn full_scale_square(rate: u32, freq: u32, frames: usize) -> Vec<f32> {
    let half = (rate / freq / 2) as usize;
    let level = |n: usize| {
        if (n / half).is_multiple_of(2) {
            1.0
        } else {
            -1.0
        }
    };
    (0..frames).flat_map(|n| [level(n); 2]).collect()
}

#[test]
fn resampling_overshoot_is_limited_not_clipped() {
    let input = full_scale_square(44_100, 1_000, 22_050);

    // The premise: the bare resampler does overshoot.
    let mut bare = Resample::new(44_100, 48_000, 2).unwrap();
    let mut raw = bare.process(&input).to_vec();
    raw.extend(bare.flush());
    let raw_peak = raw.iter().fold(0.0_f32, |m, s| m.max(s.abs()));
    assert!(raw_peak > 1.02, "expected an overshoot, peak {raw_peak}");

    let (mut w, mut r) = ring(44_100, 2, RATE, 2).unwrap();
    w.write(&input);
    w.finish();
    let mut peak = 0.0_f32;
    let mut frames = 0;
    let mut out = vec![0.0; 4096];
    loop {
        let n = r.read_available(&mut out);
        if n == 0 && w.is_drained() {
            break;
        }
        peak = out[..n * 2].iter().fold(peak, |m, s| m.max(s.abs()));
        frames += n;
    }
    assert!(peak <= 1.0, "guarded peak {peak}");
    assert!(w.treatment().limited);
    // Nothing lost: what the limiter still held came out at the end.
    assert_eq!(frames, 24_000);
}

#[test]
fn the_end_counts_as_played_once_it_was_heard() {
    let (mut w, mut r) = stereo();
    w.write(&tone(0, 4_800));
    w.finish();
    let device = Duration::from_millis(250);
    let start = Instant::now();
    r.set_latency(device);
    play(&mut r, 4_800);
    assert!(!w.is_drained());
    // The silence that follows does not put the end off.
    for _ in 0..10 {
        play(&mut r, 480);
    }
    while !w.is_drained() {
        std::thread::sleep(Duration::from_millis(5));
    }
    let waited = start.elapsed();
    let expected = device + Duration::from_millis(100) + DRAIN_MARGIN;
    assert!(waited >= expected, "{waited:?}");
    assert!(waited < expected + Duration::from_millis(100), "{waited:?}");
}

#[test]
fn latency_runs_down_between_two_blocks() {
    let (mut w, mut r) = stereo();
    w.write(&tone(0, 24_000));
    assert_eq!(w.latency(), Duration::ZERO);
    r.set_latency(Duration::from_secs(60));
    play(&mut r, 4_800);
    let first = w.latency();
    let expected = Duration::from_millis(60_100);
    assert!(first <= expected && first > expected - Duration::from_secs(1));
    std::thread::sleep(Duration::from_millis(10));
    assert!(w.latency() + Duration::from_millis(10) <= first);
    // Without news, the next block follows this one.
    play(&mut r, 4_800);
    assert!(w.latency() > first);
}
