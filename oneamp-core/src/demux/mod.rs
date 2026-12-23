//! The media formats and codecs the engine knows: symphonia's, with readers
//! and decoders of others in the places where they lose or lack something.

mod again;
mod elementary;
mod matroska;
mod mp4;

use std::sync::LazyLock;
use symphonia::core::codecs::audio::well_known::CODEC_ID_OPUS;
use symphonia::core::codecs::audio::{AudioCodecParameters, AudioDecoder};
use symphonia::core::codecs::registry::CodecRegistry;
use symphonia::core::errors::Result;
use symphonia::core::formats::probe::Probe;
use symphonia::core::units::Timestamp;
use symphonia::default::{codecs, formats, meta};

/// The time of a packet whose reader only knows that it follows the last one.
pub(crate) const FOLLOWS: Timestamp = Timestamp::MIN;

/// Finds the container of a stream and its tags. symphonia's own readers of
/// bare MPEG audio and ADTS are left out: they would take what
/// [`elementary`] refuses.
pub(crate) fn probe() -> &'static Probe {
    static PROBE: LazyLock<Probe> = LazyLock::new(|| {
        let mut probe = Probe::new();
        probe.register_format::<elementary::ElementaryReader<'_>>();
        probe.register_format::<mp4::Mp4Reader<'_>>();
        probe.register_format::<formats::AiffReader<'_>>();
        probe.register_format::<again::Again<formats::CafReader<'_>>>();
        probe.register_format::<again::Again<formats::FlacReader<'_>>>();
        probe.register_format::<matroska::MatroskaReader<'_>>();
        probe.register_format::<formats::OggReader<'_>>();
        probe.register_format::<again::Again<formats::WavReader<'_>>>();
        probe.register_metadata::<meta::ApeReader<'_>>();
        probe.register_metadata::<meta::Id3v1Reader<'_>>();
        probe.register_metadata::<meta::Id3v2Reader<'_>>();
        probe
    });
    &PROBE
}

/// A decoder for a track, that gives the channels in the order of their
/// positions.
pub(crate) fn decoder(params: &AudioCodecParameters) -> Result<Box<dyn AudioDecoder>> {
    let mut params = params.clone();
    if params.codec == CODEC_ID_OPUS {
        // The rate a file states is that of the recording: what was encoded is
        // the same at all of them.
        params.with_sample_rate(48_000);
        if let Some(head) = &mut params.extra_data {
            put_in_order(head);
        }
    }
    decoders().make_audio_decoder(&params, &Default::default())
}

/// Opus has its channels in the order of Vorbis: left, center, right… Its
/// header says which part of the stream each is made from, and can name them
/// in ours.
fn put_in_order(head: &mut [u8]) {
    const ORDERS: [&[usize]; 6] = [
        &[0, 2, 1],
        &[0, 1, 2, 3],
        &[0, 2, 1, 3, 4],
        &[0, 2, 1, 5, 3, 4],
        &[0, 2, 1, 6, 5, 3, 4],
        &[0, 2, 1, 7, 5, 6, 3, 4],
    ];
    let Some((fixed, table)) = head.split_at_mut_checked(21) else {
        return;
    };
    let (count, family) = (usize::from(fixed[9]), fixed[18]);
    let order = count.checked_sub(3).and_then(|i| ORDERS.get(i));
    if let (1, Some(order), Some(table)) = (family, order, table.get_mut(..count)) {
        let sources = table.to_vec();
        for (channel, from) in table.iter_mut().zip(*order) {
            *channel = sources[*from];
        }
    }
}

/// The decoders: AAC (LC, HE and HE v2) and Opus are not symphonia's, which
/// plays half the band of HE-AAC and has no Opus.
fn decoders() -> &'static CodecRegistry {
    static CODECS: LazyLock<CodecRegistry> = LazyLock::new(|| {
        let mut registry = CodecRegistry::new();
        registry.register_audio_decoder::<aac_decoder_symphonia::AacDecoder>();
        registry.register_audio_decoder::<codecs::AdpcmDecoder>();
        registry.register_audio_decoder::<codecs::AlacDecoder>();
        registry.register_audio_decoder::<codecs::FlacDecoder>();
        registry.register_audio_decoder::<codecs::MpaDecoder>();
        registry.register_audio_decoder::<codecs::PcmDecoder>();
        registry.register_audio_decoder::<codecs::VorbisDecoder>();
        registry.register_audio_decoder::<symphonia_opus::OpusDecoder>();
        registry
    });
    &CODECS
}
