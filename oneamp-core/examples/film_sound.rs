//! Hear what a film becomes: raw samples in, raw samples out.
//!
//! ```text
//! ffmpeg -i film.mkv -f f32le -ac 6 -ar 48000 - \
//!   | cargo run -rp oneamp-core --no-default-features --example film_sound -- night 6 \
//!   | ffplay -f f32le -ch_layout stereo -sample_rate 48000 -
//! ```
//!
//! The mode is `original`, `voices` or `night`, then come the channels of the
//! source. A third argument, `wide`, keeps them all.

use std::io::{Read, Write};

use oneamp_core::dsp::film::FilmSound;
use oneamp_core::dsp::{DspParams, MultichannelMode, Processor, ProcessorConfig};

fn main() -> std::io::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let film = match args.first().map(String::as_str) {
        Some("voices") => FilmSound::ClearVoices,
        Some("night") => FilmSound::Night,
        _ => FilmSound::Original,
    };
    let channels: u16 = args.get(1).and_then(|n| n.parse().ok()).unwrap_or(2);
    let params = DspParams {
        film,
        multichannel: match args.get(2).map(String::as_str) {
            Some("wide") => MultichannelMode::Passthrough,
            _ => MultichannelMode::FoldToStereo,
        },
        ..DspParams::default()
    };
    let config = ProcessorConfig::new(48_000, channels).expect("one to sixteen channels");
    let mut processor = Processor::new(config, &params).expect("48 kHz is supported");

    let (mut input, mut output) = (std::io::stdin().lock(), std::io::stdout().lock());
    let mut write = |samples: &[f32]| {
        samples
            .iter()
            .try_for_each(|s| output.write_all(&s.to_le_bytes()))
    };
    let mut bytes = Vec::new();
    loop {
        bytes.clear();
        let block = 4 * u64::from(channels) * 1_024;
        if input.by_ref().take(block).read_to_end(&mut bytes)? == 0 {
            break;
        }
        let mut block: Vec<f32> = bytes
            .as_chunks()
            .0
            .iter()
            .map(|b| f32::from_le_bytes(*b))
            .collect();
        let n = processor.process(&mut block);
        write(&block[..n])?;
    }
    // What the limiter still holds.
    let mut end = vec![0.0; processor.latency_frames() * usize::from(channels)];
    let n = processor.flush(&mut end);
    write(&end[..n])?;
    output.flush()
}
