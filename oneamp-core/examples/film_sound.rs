//! Hear what a film becomes: raw samples in, raw samples out.
//!
//! ```text
//! ffmpeg -i film.mkv -f f32le -ac 6 -ar 48000 - \\
//!   | cargo run -rp oneamp-core --no-default-features --example film_sound -- night 6 \\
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
        multichannel: match args.get(2) {
            Some(_) => MultichannelMode::Passthrough,
            None => MultichannelMode::FoldToStereo,
        },
        ..DspParams::default()
    };
    let config = ProcessorConfig::new(48_000, channels).expect("one to sixteen channels");
    let mut processor = Processor::new(config, &params).expect("48 kHz is supported");

    let (mut input, mut output) = (std::io::stdin().lock(), std::io::stdout().lock());
    let mut bytes = vec![0; 4 * usize::from(channels) * 1_024];
    loop {
        let mut held = 0;
        while held < bytes.len() {
            match input.read(&mut bytes[held..])? {
                0 => break,
                n => held += n,
            }
        }
        if held == 0 {
            return output.flush();
        }
        let mut block: Vec<f32> = bytes[..held]
            .as_chunks()
            .0
            .iter()
            .map(|b| f32::from_le_bytes(*b))
            .collect();
        let n = processor.process(&mut block);
        for s in &block[..n] {
            output.write_all(&s.to_le_bytes())?;
        }
    }
}
