//! Every format in the containers it comes in: the fixtures are encodings of
//! the same sound, whose formula is known. Each has to come out whole and in its
//! place, from any point one goes to, and damage may only cost what is damaged.
//!
//! They were made with `ffmpeg -f lavfi -i aevalsrc=…` from the formula of
//! [`sweep`], 0.6 s of it.

use oneamp_core::media::FormatHint;
use oneamp_core::symphonia_player::{Block, MediaSource, SymphoniaPlayer};
use std::f64::consts::TAU;
use std::io::{Cursor, Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

struct Fixture {
    name: &'static str,
    codec: &'static str,
    rate: u32,
    frames: usize,
    /// How late the sound comes: nothing in these files says that an encoder
    /// added something before it.
    late: usize,
}

const fn fixture(
    name: &'static str,
    codec: &'static str,
    rate: u32,
    frames: usize,
    late: usize,
) -> Fixture {
    Fixture {
        name,
        codec,
        rate,
        frames,
        late,
    }
}

const FIXTURES: &[Fixture] = &[
    fixture("aac.m4a", "AAC", 44_100, 26_460, 0),
    fixture("aac.caf", "AAC", 44_100, 26_460, 0),
    // Neither format can say what to leave out.
    fixture("adts.aac", "AAC", 44_100, 27_648, 1_024),
    fixture("frag.mp4", "AAC", 44_100, 27_484, 1_024),
    fixture("cbr.mp3", "MP3", 44_100, 26_460, 0),
    // Without a LAME tag.
    fixture("vbr.mp3", "MP3", 44_100, 27_648, 1_105),
    fixture("l2.mp2", "MP2", 44_100, 26_496, 481),
    fixture("vorbis.ogg", "VORBIS", 44_100, 26_460, 0),
    // Its writer left the last samples out.
    fixture("vorbis.webm", "VORBIS", 44_100, 26_332, 0),
    fixture("opus.opus", "OPUS", 48_000, 28_800, 0),
    fixture("opus.webm", "OPUS", 48_000, 28_800, 0),
    fixture("opus.mp4", "OPUS", 48_000, 28_800, 0),
    fixture("flac.flac", "FLAC", 8_000, 4_800, 0),
    fixture("flac.ogg", "FLAC", 8_000, 4_800, 0),
    fixture("flac.mka", "FLAC", 8_000, 4_800, 0),
    fixture("alac.m4a", "ALAC", 8_000, 4_800, 0),
    fixture("alac.caf", "ALAC", 8_000, 4_800, 0),
    fixture("pcm.aiff", "PCM_S16BE", 8_000, 4_800, 0),
    fixture("pcm.mka", "PCM_S16LE", 8_000, 4_800, 0),
    // It only holds whole blocks.
    fixture("adpcm.wav", "ADPCM_IMA_WAV", 8_000, 6_123, 0),
];

impl Fixture {
    /// Those at 8 kHz are mono.
    fn channels(&self) -> usize {
        if self.rate == 8_000 { 1 } else { 2 }
    }

    fn is_lossless(&self) -> bool {
        self.codec.starts_with("PCM") || ["FLAC", "ALAC"].contains(&self.codec)
    }

    /// Frames a seek may be off: Matroska only knows milliseconds.
    fn slack(&self) -> usize {
        let is_matroska = self.name.ends_with(".webm") || self.name.ends_with(".mka");
        if is_matroska && !self.is_lossless() {
            self.rate as usize / 1_000
        } else {
            0
        }
    }
}

fn path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/sweep")
        .join(name)
}

fn bytes(name: &str) -> Vec<u8> {
    std::fs::read(path(name)).unwrap()
}

fn hint(name: &str) -> FormatHint {
    FormatHint {
        extension: name.rsplit('.').next().map(str::to_string),
        mime_type: None,
    }
}

/// As from a server: only read where that is needed.
fn open(data: Vec<u8>, name: &str) -> SymphoniaPlayer {
    SymphoniaPlayer::open(Box::new(Cursor::new(data)), &hint(name)).unwrap()
}

/// What the fixtures hold: a rising tone on the left, a falling one on the
/// right.
fn sweep(rate: u32, channel: usize, frame: usize) -> f64 {
    let t = frame as f64 / f64::from(rate);
    let turns = match (rate, channel) {
        (8_000, _) => 200.0 * t + 2_000.0 * t * t,
        (_, 0) => 200.0 * t + 4_000.0 * t * t,
        (_, _) => 5_000.0 * t - 4_000.0 * t * t,
    };
    0.4 * (TAU * turns).sin()
}

/// The samples of all that is left, which must be blocks that follow one
/// another from `start` on.
fn rest_of(player: &mut SymphoniaPlayer, start: u64) -> Vec<f32> {
    let mut at = start;
    let mut samples = Vec::new();
    while let Some(block) = player.decode_next().unwrap() {
        assert_eq!(block.start_frame, at, "a block out of its place");
        at += block.frames() as u64;
        samples.extend(block.samples);
    }
    samples
}

fn db(ratio: f64) -> f64 {
    20.0 * ratio.max(1e-12).log10()
}

/// The largest difference between two sounds, in dBFS.
fn largest_difference(a: &[f32], b: &[f32]) -> f64 {
    let largest = a.iter().zip(b).map(|(a, b)| (a - b).abs());
    db(f64::from(largest.fold(0.0, f32::max)))
}

#[test]
fn each_format_comes_out_whole_and_in_its_place() {
    for fixture in FIXTURES {
        let name = fixture.name;
        let mut player = SymphoniaPlayer::load(&path(name)).unwrap();
        assert_eq!(player.codec(), fixture.codec, "{name}");
        assert_eq!(player.sample_rate(), fixture.rate, "{name}");
        let channels = fixture.channels();
        assert_eq!(usize::from(player.channels()), channels, "{name}");

        let samples = rest_of(&mut player, 0);
        assert_eq!(player.decode_errors, 0, "{name}");
        assert_eq!(samples.len() / channels, fixture.frames, "{name}");
        // Encoders do as they like where the sound starts and stops.
        let edge = fixture.rate as usize / 20;
        let last = (fixture.frames - fixture.late).min(fixture.rate as usize * 6 / 10);
        for channel in 0..channels {
            let (mut sound, mut error) = (0.0, 0.0);
            for frame in edge..last - edge {
                let expected = sweep(fixture.rate, channel, frame);
                let got = samples[(frame + fixture.late) * channels + channel];
                sound += expected * expected;
                error += (f64::from(got) - expected).powi(2);
            }
            // One frame early or late, it would be 8 dB.
            let least = if fixture.is_lossless() { 85.0 } else { 14.0 };
            let under = -db((error / sound).sqrt());
            assert!(under > least, "{name}: the error is {under:.1} dB under it");
        }
    }
}

#[test]
fn going_somewhere_gives_what_playing_up_to_there_does() {
    for fixture in FIXTURES {
        let (name, channels) = (fixture.name, fixture.channels());
        let whole = rest_of(&mut SymphoniaPlayer::load(&path(name)).unwrap(), 0);
        for mut player in [
            SymphoniaPlayer::load(&path(name)).unwrap(),
            open(bytes(name), name),
        ] {
            // Also back from the end, and to where the last seek went.
            let last = fixture.frames - 1;
            let steps = [
                0,
                1,
                last / 2,
                last / 2,
                700,
                last,
                100,
                last * 3 / 4,
                last - 900,
                0,
            ];
            for target in steps {
                let to = Duration::from_secs_f64(target as f64 / f64::from(fixture.rate));
                let reached = player.seek(to).unwrap();
                assert!(reached.abs_diff(to) < Duration::from_micros(1), "{name}");
                let got = rest_of(&mut player, target as u64);
                let expected = &whole[target * channels..];
                // What is left at the very end can be cut on the coarse clock.
                let slack = fixture.slack();
                let missing = expected.len().abs_diff(got.len()) / channels;
                assert!(missing <= slack, "{name} from {target}: {missing} missing");
                let shifted = |by: usize| {
                    let (by, got, expected) = (by * channels, &got[..], expected);
                    let late = largest_difference(&got[by.min(got.len())..], expected);
                    late.min(largest_difference(got, &expected[by.min(expected.len())..]))
                };
                let off = (0..=slack).map(shifted).fold(f64::INFINITY, f64::min);
                // Opus never quite forgets what it played before.
                let most = if fixture.codec == "OPUS" {
                    -90.0
                } else {
                    -200.0
                };
                assert!(off < most, "{name} from {target}: {off:.0} dBFS off");
            }
        }
    }
}

/// Loudness of a tone in one of the channels.
fn tone(samples: &[f32], channels: usize, channel: usize, hz: f64) -> f64 {
    let (mut sin, mut cos) = (0.0, 0.0);
    for (i, frame) in samples.chunks_exact(channels).enumerate() {
        let (s, c) = (TAU * hz * i as f64 / 48_000.0).sin_cos();
        sin += s * f64::from(frame[channel]);
        cos += c * f64::from(frame[channel]);
    }
    f64::hypot(sin, cos)
}

/// Each channel holds a tone of its own: 300 Hz times its number in the order
/// WAVE has them, 60 Hz for the subwoofer.
#[test]
fn the_channels_come_in_the_order_of_wave() {
    for (name, channels, layout) in [("surround.opus", 6, "5.1"), ("wide.m4a", 8, "7.1")] {
        let mut player = SymphoniaPlayer::load(&path(name)).unwrap();
        assert_eq!(player.layout().label(), layout, "{name}");
        let samples = rest_of(&mut player, 0);
        let hz = |i: usize| if i == 3 { 60.0 } else { 300.0 * (i + 1) as f64 };
        for channel in 0..channels {
            let loudest = (0..channels).max_by(|a, b| {
                let [a, b] = [a, b].map(|i| tone(&samples, channels, channel, hz(*i)));
                a.total_cmp(&b)
            });
            assert_eq!(loudest, Some(channel), "{name}");
        }
    }
}

/// The boxes of an MP4 file, one level deep.
fn boxes(mut data: &[u8]) -> Vec<(&[u8], &[u8])> {
    let mut found = Vec::new();
    while let Some((size, _)) = data.split_first_chunk::<4>() {
        let (this, rest) = data.split_at(u32::from_be_bytes(*size) as usize);
        found.push((&this[4..8], &this[8..]));
        data = rest;
    }
    found
}

fn mp4_box(kind: &[u8], content: &[&[u8]]) -> Vec<u8> {
    let content = content.concat();
    let size = (content.len() as u32 + 8).to_be_bytes();
    [&size[..], kind, &content].concat()
}

/// iTunes says in a tag of its own what others say in an edit list.
#[test]
fn an_itunes_tag_tells_what_the_encoder_added() {
    let original = bytes("aac.m4a");
    let file = |tag: Option<&str>| {
        let mut file = Vec::new();
        for (kind, content) in boxes(&original) {
            if kind != b"moov" {
                file.extend(mp4_box(kind, &[content]));
                continue;
            }
            let mut moov = Vec::new();
            for (kind, content) in boxes(content) {
                match kind {
                    b"udta" => {}
                    b"trak" => {
                        let mut trak = content.to_vec();
                        let edits = trak.windows(4).position(|w| w == b"edts").unwrap();
                        trak[edits..edits + 4].copy_from_slice(b"free");
                        moov.extend(mp4_box(kind, &[&trak]));
                    }
                    _ => moov.extend(mp4_box(kind, &[content])),
                }
            }
            if let Some(tag) = tag {
                let flags = [0; 4];
                let item = mp4_box(
                    b"----",
                    &[
                        &mp4_box(b"mean", &[&flags, b"com.apple.iTunes"]),
                        &mp4_box(b"name", &[&flags, b"iTunSMPB"]),
                        &mp4_box(b"data", &[&[0, 0, 0, 1], &flags, tag.as_bytes()]),
                    ],
                );
                let items = mp4_box(b"ilst", &[&item]);
                moov.extend(mp4_box(b"udta", &[&mp4_box(b"meta", &[&flags, &items])]));
            }
            // It is the last box: nothing after it moves.
            file.extend(mp4_box(b"moov", &[&moov]));
        }
        file
    };
    let whole = rest_of(&mut open(original.clone(), "a.m4a"), 0);
    // 1024 before, 164 after, 26460 in between.
    let tag = " 00000000 00000400 000000A4 000000000000675C 00000000 00000000";
    let tagged = rest_of(&mut open(file(Some(tag)), "a.m4a"), 0);
    assert_eq!(tagged.len(), whole.len());
    assert!(largest_difference(&tagged, &whole) < -200.0);
    let untagged = rest_of(&mut open(file(None), "a.m4a"), 0);
    assert_eq!(untagged.len(), 2 * (1_024 + 26_460));
    assert!(largest_difference(&untagged[2 * 1_024..], &whole) < -200.0);
}

#[test]
fn files_joined_end_to_end_play_one_after_the_other() {
    let play = |data: Vec<u8>, name: &str| {
        let mut player = open(data, name);
        let mut blocks: Vec<Block> = Vec::new();
        while let Some(block) = player.decode_next().unwrap() {
            blocks.push(block);
        }
        assert_eq!(player.decode_errors, 0, "{name}");
        blocks
    };
    let frames = |blocks: &[Block]| blocks.iter().map(Block::frames).sum::<usize>();

    // Each trimmed by its own tag, or not at all.
    let one = rest_of(&mut open(bytes("cbr.mp3"), "a.mp3"), 0);
    let joined = [bytes("cbr.mp3"), bytes("cbr.mp3"), bytes("vbr.mp3")].concat();
    let samples = rest_of(&mut open(joined, "a.mp3"), 0);
    assert_eq!(samples.len(), 2 * (26_460 + 26_460 + 27_648));
    assert!(largest_difference(&samples, &[&one[..], &one].concat()) < -200.0);

    // From 44.1 to 48 kHz: 4 becomes 3 in the header of each frame.
    let mut faster = bytes("adts.aac");
    let mut at = 0;
    while at < faster.len() {
        let header: [u8; 4] = faster[at + 2..at + 6].try_into().unwrap();
        faster[at + 2] = (header[0] & !0x3c) | (3 << 2);
        at += (u32::from_be_bytes(header) as usize >> 5) & 0x1fff;
    }
    let blocks = play([bytes("adts.aac"), faster].concat(), "a.aac");
    let (first, second) = blocks.split_at(blocks.partition_point(|b| b.rate == 44_100));
    assert_eq!((frames(first), frames(second)), (27_648, 27_648));
    assert!(second.iter().all(|block| block.rate == 48_000));
    assert_eq!(second[0].start_frame, (27_648 * 48_000 + 22_050) / 44_100);

    // The links of an Ogg stream may be anything.
    let blocks = play([bytes("vorbis.ogg"), bytes("flac.ogg")].concat(), "a.ogg");
    let (first, second) = blocks.split_at(blocks.partition_point(|b| b.rate == 44_100));
    assert_eq!((frames(first), frames(second)), (26_460, 4_800));
    assert_eq!((second[0].rate, second[0].start_frame), (8_000, 4_800));
}

/// A packet that doesn't decode is silent, and what follows stays in its place.
#[test]
fn a_damaged_packet_costs_no_more_than_itself() {
    let mut data = bytes("aac.m4a");
    let whole = rest_of(&mut open(data.clone(), "a.m4a"), 0);
    let music = data.windows(4).position(|w| w == b"mdat").unwrap() + 4;
    let middle = music + (data.len() - music) / 3;
    data[middle..middle + 40].fill(0xff);
    let mut player = open(data, "a.m4a");
    let damaged = rest_of(&mut player, 0);
    assert!(player.decode_errors > 0);
    assert_eq!(damaged.len(), whole.len());
    // One packet, or two if the damage lies on both.
    let differ = damaged.iter().zip(&whole).filter(|(a, b)| a != b).count();
    assert!((1..=2 * 4 * 1_024).contains(&differ), "{differ} samples");
    assert_eq!(damaged.last(), whole.last());
}

/// A generator of numbers that are the same in each run.
struct Numbers(u64);

impl Numbers {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    fn damage(&mut self, data: &mut Vec<u8>) {
        for _ in 0..=self.below(4) {
            // The headers are where most of the numbers are.
            let room = if self.below(2) == 0 { 600 } else { data.len() };
            let at = self.below(room.min(data.len()));
            let end = (at + 1 + self.below(24)).min(data.len());
            match self.below(6) {
                0 => data[at] ^= 1 << self.below(8),
                1 => data[at] = [0, 0x7f, 0x80, 0xff][self.below(4)],
                2 => data[at..end].fill([0, 0xff][self.below(2)]),
                3 => data[at..end].fill_with(|| self.next() as u8),
                4 => drop(data.drain(at..end)),
                _ => data.truncate((at + 100).min(data.len())),
            }
        }
    }
}

#[test]
fn no_damage_stops_the_player() {
    let mut numbers = Numbers(0x1234_5678_9abc_def1);
    let copy = std::env::temp_dir().join(format!("oneamp-damaged-{}", std::process::id()));
    for fixture in FIXTURES {
        let original = bytes(fixture.name);
        let file = copy.with_extension(fixture.name.rsplit('.').next().unwrap());
        for round in 0..40 {
            let mut data = original.clone();
            numbers.damage(&mut data);
            let started = Instant::now();
            let opened = if round % 2 == 0 {
                std::fs::write(&file, &data).unwrap();
                SymphoniaPlayer::load(&file)
            } else {
                SymphoniaPlayer::open(Box::new(Cursor::new(data)), &hint(fixture.name))
            };
            let Ok(mut player) = opened else {
                continue;
            };
            for _ in 0..3 {
                // Headers can speak of years: some of it will do.
                for _ in 0..60 {
                    let Ok(Some(block)) = player.decode_next() else {
                        break;
                    };
                    assert!(block.samples.iter().all(|sample| sample.is_finite()));
                }
                let _ = player.seek(Duration::from_millis(numbers.below(700) as u64));
            }
            assert!(
                started.elapsed() < Duration::from_secs(20),
                "{}",
                fixture.name
            );
        }
        let _ = std::fs::remove_file(file);
    }
}

/// Counts what is read of it.
struct Counted {
    data: Cursor<Arc<[u8]>>,
    read: Arc<AtomicU64>,
}

impl Read for Counted {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let read = self.data.read(buf)?;
        self.read.fetch_add(read as u64, Ordering::Relaxed);
        Ok(read)
    }
}

impl Seek for Counted {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        self.data.seek(to)
    }
}

impl MediaSource for Counted {
    fn is_seekable(&self) -> bool {
        true
    }

    fn byte_len(&self) -> Option<u64> {
        Some(self.data.get_ref().len() as u64)
    }
}

/// A Matroska element.
fn element(id: u32, content: &[u8]) -> Vec<u8> {
    let id = id.to_be_bytes();
    let id = &id[id.iter().take_while(|byte| **byte == 0).count()..];
    let size = (content.len() as u64 | 1 << 56).to_be_bytes();
    [id, &size, content].concat()
}

fn number(id: u32, value: u64) -> Vec<u8> {
    element(id, &value.to_be_bytes())
}

/// How the frames of a block are laced together.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Lacing {
    None,
    Xiph,
    Same,
    Ebml,
}

const SECONDS: u32 = 120;

/// Two minutes of Matroska at 8 kHz whose samples are the number of their
/// frame, so that they tell where they come from. Clusters of a second, blocks
/// of 100 ms.
fn counting(lacing: Lacing, index: bool) -> Vec<u8> {
    let block = |cluster: u32, i: u32| {
        let first = cluster * 8_000 + i * 800;
        let pcm = |frames: std::ops::Range<u32>| -> Vec<u8> {
            let frame = |n: u32| (first + n).to_le_bytes();
            frames.flat_map(frame).collect()
        };
        let time = (i as u16 * 100).to_be_bytes();
        let head = |flags: u8| [&[0x81][..], &time, &[flags]].concat();
        // Three frames where there is lacing, of 200, 200 and 400 samples.
        let frames = pcm(0..800);
        let laced = match lacing {
            Lacing::None => [head(0x80), frames].concat(),
            Lacing::Xiph => {
                let sizes = [2, 255, 255, 255, 35, 255, 255, 255, 35];
                [head(0x82), sizes.to_vec(), frames].concat()
            }
            Lacing::Same => {
                // Of 200 samples each.
                [head(0x84), vec![3], frames].concat()
            }
            // 800 bytes, and no more than that.
            Lacing::Ebml => [head(0x86), vec![2, 0x43, 0x20, 0xbf], frames].concat(),
        };
        element(0xa3, &laced)
    };
    let audio = [
        element(0xb5, &8_000f64.to_be_bytes()),
        number(0x9f, 2),
        number(0x6264, 16),
    ];
    let track = [
        number(0xd7, 1),
        number(0x73c5, 1),
        number(0x83, 2),
        element(0x86, b"A_PCM/INT/LIT"),
        element(0xe1, &audio.concat()),
    ];
    let info = [
        number(0x2a_d7b1, 1_000_000),
        element(0x4489, &(f64::from(SECONDS) * 1_000.0).to_be_bytes()),
        element(0x4d80, b"test"),
        element(0x5741, b"test"),
    ];
    let head = [
        element(0x1549_a966, &info.concat()),
        element(0x1654_ae6b, &element(0xae, &track.concat())),
    ]
    .concat();
    let clusters: Vec<Vec<u8>> = (0..SECONDS)
        .map(|n| {
            let blocks = (0..10).flat_map(|i| block(n, i));
            let time = number(0xe7, u64::from(n) * 1_000);
            element(
                0x1f43_b675,
                &time.into_iter().chain(blocks).collect::<Vec<_>>(),
            )
        })
        .collect();
    // Where the index is comes first, and doesn't change the length of this.
    let seek_head = |at: u64| {
        let seek = [
            element(0x53ab, &[0x1c, 0x53, 0xbb, 0x6b]),
            number(0x53ac, at),
        ];
        element(0x114d_9b74, &element(0x4dbb, &seek.concat()))
    };
    let mut at = (seek_head(0).len() + head.len()) as u64;
    let mut cues = Vec::new();
    for (n, cluster) in clusters.iter().enumerate() {
        let place = [number(0xf7, 1), number(0xf1, at)].concat();
        let point = [number(0xb3, n as u64 * 1_000), element(0xb7, &place)];
        cues.extend(element(0xbb, &point.concat()));
        at += cluster.len() as u64;
    }
    let segment = if index {
        let cues = element(0x1c53_bb6b, &cues);
        [seek_head(at), head, clusters.concat(), cues].concat()
    } else {
        [head, clusters.concat()].concat()
    };
    let kind = [number(0x4286, 1), element(0x4282, b"matroska")].concat();
    [element(0x1a45_dfa3, &kind), element(0x1853_8067, &segment)].concat()
}

/// The frame a sample of [`counting`] comes from.
fn counted(block: &Block) -> u64 {
    let part = |sample: f32| (sample * 32_768.0) as i16 as u16;
    let [low, high] = [block.samples[0], block.samples[1]].map(part);
    u64::from(low) | u64::from(high) << 16
}

#[test]
fn matroska_blocks_come_from_where_they_say() {
    for lacing in [Lacing::None, Lacing::Xiph, Lacing::Same, Lacing::Ebml] {
        let mut player = open(counting(lacing, false), "a.mka");
        assert_eq!(player.total_frames(), Some(u64::from(SECONDS) * 8_000));
        let mut at = 0;
        while let Some(block) = player.decode_next().unwrap() {
            assert_eq!((block.start_frame, counted(&block)), (at, at), "{lacing:?}");
            at += block.frames() as u64;
        }
        assert_eq!(at, u64::from(SECONDS) * 8_000, "{lacing:?}");
        for target in [500_000u64, 123_456, 959_999, 7, 803_200] {
            let to = Duration::from_secs_f64(target as f64 / 8_000.0);
            player.seek(to).unwrap();
            let block = player.decode_next().unwrap().unwrap();
            assert_eq!((block.start_frame, counted(&block)), (target, target));
        }
    }
}

/// Going somewhere in a long recording on a server reads what is there, not all
/// that comes before.
#[test]
fn little_is_read_of_a_remote_file() {
    let frames = bytes("adts.aac");
    let adts = frames.repeat(3_000_000 / frames.len());
    for (what, name, data, opening, going) in [
        (
            "without an index",
            "a.mka",
            counting(Lacing::None, false),
            200,
            700,
        ),
        (
            "with an index",
            "a.mka",
            counting(Lacing::None, true),
            200,
            200,
        ),
        ("no container", "a.aac", adts, 200, 200),
    ] {
        let size = data.len() as u64;
        let read = Arc::new(AtomicU64::new(0));
        let source = Counted {
            data: Cursor::new(data.into()),
            read: read.clone(),
        };
        let mut player = SymphoniaPlayer::open(Box::new(source), &hint(name)).unwrap();
        let opened = read.swap(0, Ordering::Relaxed) / 1_000;
        assert!(
            opened < opening,
            "{what}: opening read {opened} of {} kB",
            size / 1_000
        );
        let length = player.duration().unwrap();
        for part in [0.7, 0.2, 0.9, 0.5] {
            player.seek(length.mul_f64(part)).unwrap();
            player.decode_next().unwrap().unwrap();
            let kb = read.swap(0, Ordering::Relaxed) / 1_000;
            assert!(
                kb < going,
                "{what}: a seek read {kb} of {} kB",
                size / 1_000
            );
        }
    }
}
