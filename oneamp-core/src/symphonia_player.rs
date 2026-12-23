use crate::demux;
use crate::dsp::channels::ChannelLayout;
use crate::error::{ErrorCategory, PlayerError};
use crate::media::FormatHint;
use std::collections::VecDeque;
use std::ops::{Range, RangeInclusive};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::Duration;
use symphonia::core::audio::Channels;
use symphonia::core::codecs::audio::well_known::profiles::{
    CODEC_PROFILE_AAC_HE, CODEC_PROFILE_AAC_HE_V2,
};
use symphonia::core::codecs::audio::well_known::{
    CODEC_ID_AAC, CODEC_ID_MP3, CODEC_ID_OPUS, CODEC_ID_VORBIS,
};
use symphonia::core::codecs::audio::{AudioCodecId, AudioCodecParameters, AudioDecoder};
use symphonia::core::errors::{Error as SymphoniaError, SeekErrorKind};
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::well_known::FORMAT_ID_MKV;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo, Track, TrackType};
/// Byte source for [`crate::SourceFactory`] implementations (symphonia's
/// trait: `Read + Seek + Send + Sync`, plus seekability and length).
pub use symphonia::core::io::MediaSource;
use symphonia::core::io::{MediaSourceStream, MediaSourceStreamOptions};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::packet::Packet;
use symphonia::core::units::{Duration as Ticks, TimeBase, Timestamp};

/// Lost packets are replaced by as much silence, up to this much: a longer
/// hole is a clock that jumps.
const MAX_HOLE_SECS: i64 = 5;

/// Packets in a row that may be refused before the media counts as broken.
const MAX_REFUSED: u32 = 200;

/// The rates of sound: others come from damage, and a second at some of them
/// would take all of the memory.
const RATES: RangeInclusive<u32> = 1_000..=768_000;

/// One decoded block: interleaved `f32`, with the media frame its first
/// sample sits at and the format it was decoded in (which a chained Ogg or
/// files joined together change mid-media).
#[derive(Debug, Clone, PartialEq)]
pub struct Block {
    /// Frame index on the source's own timeline (0 = first sample the
    /// source delivers), at `rate`.
    pub start_frame: u64,
    pub rate: u32,
    pub layout: ChannelLayout,
    pub samples: Vec<f32>,
}

impl Block {
    pub fn frames(&self) -> usize {
        self.samples.len() / usize::from(self.layout.channels()).max(1)
    }
}

/// Where decoded packets go on the media's time line, in frames at `rate`.
/// The readers' clocks differ: some start with the samples an encoder added,
/// some only tick every millisecond, and that of a chained stream starts
/// again with each link.
#[derive(Debug, Clone, PartialEq)]
struct Timeline {
    clock: TimeBase,
    /// The media's zero on the reader's clock.
    origin: i64,
    /// Where that zero is on the time line, after other links of a chain.
    base: i64,
    rate: u32,
    /// Where the next packet goes, and what the clock should say there
    /// (`None`: whatever it says).
    next: Option<(i64, Option<i64>)>,
    /// The end of what was given out; unknown after a seek.
    heard: Option<i64>,
    /// Nothing before this is given out: a seek's target.
    from: i64,
    /// The clock is finer than what it counts: Matroska rounds to a
    /// millisecond.
    rough: bool,
}

/// What the reader says of a packet, in ticks.
#[derive(Debug, Clone, Copy)]
struct Span {
    /// `None`: right after the last one.
    pts: Option<i64>,
    /// Not to be heard, at the start.
    skip: i64,
    /// What is, after that; 0 when it isn't said.
    keep: i64,
    /// Not to be heard, at the end.
    cut: i64,
}

impl Span {
    /// Takes the cuts out of the packet: they are done in the time of the
    /// track, where decoders take them for samples.
    fn take(packet: &mut Packet) -> Self {
        let ticks = |n: Ticks| i64::try_from(n.get()).unwrap_or(i64::MAX);
        let span = Self {
            pts: Some(packet.pts)
                .filter(|pts| *pts != demux::FOLLOWS)
                .map(|pts| pts.get()),
            skip: ticks(packet.trim_start),
            keep: ticks(packet.dur),
            cut: ticks(packet.trim_end),
        };
        (packet.trim_start, packet.trim_end) = (Ticks::ZERO, Ticks::ZERO);
        span
    }
}

/// What to give out of a decoded packet.
#[derive(Debug, PartialEq, Eq)]
struct Placed {
    /// Frames lost before it.
    hole: usize,
    start: u64,
    keep: Range<usize>,
}

impl Timeline {
    fn new(track: &Track, rate: u32) -> Self {
        let clock = track
            .time_base
            .or_else(|| TimeBase::try_from_recip(rate))
            .unwrap_or_default();
        Self {
            clock,
            origin: track.start_ts.get().max(0) + counted_pre_skip(track) as i64,
            base: 0,
            rate,
            next: params_of(track).and_then(first_place),
            heard: Some(0),
            from: 0,
            rough: false,
        }
    }

    fn frames(&self, ticks: i64) -> i64 {
        // Years: what a damaged clock says can still be added up.
        const FAR: i128 = 1 << 48;
        let (numer, denom) = (self.clock.numer.get(), i128::from(self.clock.denom.get()));
        let n = i128::from(ticks) * i128::from(numer) * i128::from(self.rate);
        (n + denom / 2).div_euclid(denom).clamp(-FAR, FAR) as i64
    }

    fn ticks(&self, frames: i64) -> i64 {
        let (numer, denom) = (self.clock.numer.get(), self.clock.denom.get());
        let unit = i128::from(numer) * i128::from(self.rate.max(1));
        (i128::from(frames) * i128::from(denom)).div_euclid(unit) as i64
    }

    fn set_rate(&mut self, rate: u32) {
        let (old, new) = (i128::from(self.rate.max(1)), i128::from(rate));
        let scale = |frames: i64| ((i128::from(frames) * new + old / 2).div_euclid(old)) as i64;
        self.base = scale(self.base);
        self.next = self.next.map(|(at, clock)| (scale(at), clock.map(scale)));
        self.heard = self.heard.map(scale);
        self.from = scale(self.from);
        self.rate = rate;
    }

    /// The reader describes a new stream, whose clock may start again.
    fn follow(&mut self, track: &Track) {
        let new = Self::new(track, self.rate);
        (self.clock, self.origin, self.next) = (new.clock, new.origin, new.next);
    }

    fn seek(&mut self, target: i64) {
        self.next = None;
        self.heard = None;
        self.from = target;
    }

    /// How far the clock may be off without a packet having been lost.
    fn slack(&self, decoded: i64) -> i64 {
        if self.rough || self.frames(2) > 2 {
            // Coarser than the samples: what gets lost is a packet or more.
            (decoded * 3 / 4).max(2 * self.frames(1))
        } else {
            1
        }
    }

    /// `None`: nothing of the packet is to be heard.
    fn place(&mut self, packet: Span, decoded: usize) -> Option<Placed> {
        let decoded = decoded as i64;
        let Span {
            pts,
            skip,
            keep,
            cut,
        } = packet;
        let on_clock = pts.map(|pts| self.frames(pts - self.origin));
        let slack = self.slack(decoded) as u64;
        let at = match (self.next, on_clock) {
            (Some((at, Some(clock))), Some(now)) if now.abs_diff(clock) > slack => at + now - clock,
            (Some((at, _)), _) => at,
            (None, now) => now.unwrap_or(self.from - self.base),
        };
        let clock = on_clock.or(self.next.and_then(|(_, clock)| clock));
        self.next = Some((at + decoded, clock.map(|clock| clock + decoded)));
        let mut first = self.frames(skip).max(-at).clamp(0, decoded);
        // The last packet of ALAC decodes to less than all others do, and the
        // cut is counted from what they do.
        let last = match (keep, cut) {
            (_, 0) => decoded,
            (0, cut) => decoded - self.frames(cut),
            (keep, _) => decoded.min(self.frames(skip) + self.frames(keep)),
        };
        if last <= first {
            return None;
        }
        let mut start = self.base + at + first;
        match self.heard {
            // Some count the first packet of Vorbis, which has no samples of
            // its own, or start where a longer recording was cut.
            Some(0) if start > 0 => {
                self.origin += self.ticks(start + self.frames(1) / 2);
                self.next = Some((
                    at + decoded - start,
                    clock.map(|clock| clock + decoded - start),
                ));
                start = 0;
            }
            // A clock that went back: the music goes on all the same.
            Some(heard) if start < heard => {
                self.base += heard - start;
                start = heard;
            }
            _ => {}
        }
        let end = start + last - first;
        if end <= self.from {
            return None;
        }
        first += (self.from - start).max(0);
        start = start.max(self.from);
        let hole = self.heard.map_or(0, |heard| start - heard);
        self.heard = Some(end);
        Some(Placed {
            hole: if hole <= MAX_HOLE_SECS * i64::from(self.rate) {
                hole as usize
            } else {
                0
            },
            start: start as u64,
            keep: first as usize..last as usize,
        })
    }
}

fn params_of(track: &Track) -> Option<&AudioCodecParameters> {
    track.codec_params.as_ref()?.audio()
}

/// Samples an Opus decoder gives before the music starts.
fn opus_pre_skip(params: &AudioCodecParameters) -> Option<u16> {
    let head = params.extra_data.as_deref().unwrap_or_default();
    let field = head.get(10..12).and_then(|field| field.first_chunk());
    (params.codec == CODEC_ID_OPUS && head.starts_with(b"OpusHead"))
        .then(|| u16::from_le_bytes(*field.unwrap_or(&[0; 2])))
}

/// The pre-skip where the clock counts it: Ogg does, the others don't.
fn counted_pre_skip(track: &Track) -> u32 {
    let pre_skip = params_of(track).and_then(opus_pre_skip);
    pre_skip.and(track.delay).unwrap_or(0)
}

/// Where the first packet goes: before zero by what encoders add. Only Opus
/// says how much that is; the others' is what the usual encoders do, for a
/// clock that comes close to it.
fn first_place(params: &AudioCodecParameters) -> Option<(i64, Option<i64>)> {
    let usual = |frames: i64| Some((-frames, Some(-frames)));
    match params.codec {
        CODEC_ID_OPUS => opus_pre_skip(params).map(|n| (-i64::from(n), None)),
        CODEC_ID_AAC => usual(1024),
        CODEC_ID_MP3 => usual(576 + 529),
        _ => None,
    }
}

/// How long before a place a decoder has to start to be right there: what it
/// gives depends on the packets before.
fn lead_in(codec: AudioCodecId) -> Duration {
    match codec {
        // RFC 7845 (4.6) says 80 ms, where the loudness of a band can still be
        // a decibel off: each frame only halves the difference.
        CODEC_ID_OPUS => Duration::from_millis(400),
        // The longest block.
        CODEC_ID_VORBIS => Duration::from_millis(190),
        CODEC_ID_AAC => Duration::from_millis(100),
        // The bit reservoir.
        CODEC_ID_MP3 => Duration::from_millis(250),
        _ => Duration::ZERO,
    }
}

/// Symphonia demuxer + decoder. Pure decoding: the chain and the output
/// live in the engine, so two players (current + incoming) never share
/// filter state.
///
/// Gapless: the samples an encoder added at both ends are cut, as told by
/// the LAME tag (MP3), the edit list or the iTunes tag (MP4), the granule
/// positions (Ogg) and the pre-skip (Opus). Lossless formats have exact
/// frame counts.
///
/// Packets that don't decode leave silence of the same length, so that what
/// follows stays in its place.
pub struct SymphoniaPlayer {
    reader: Box<dyn FormatReader>,
    decoder: Box<dyn AudioDecoder>,
    track_id: u32,
    /// Where the clock of the track starts.
    first_ts: i64,
    lead_in: Duration,
    line: Timeline,
    /// The format of the media: that of its first block.
    sample_rate: u32,
    layout: ChannelLayout,
    source_bits: Option<u32>,
    codec: String,
    total_frames: Option<u64>,
    seekable: bool,
    ready: VecDeque<Block>,
    /// The last frame given out.
    last_frame: Vec<f32>,
    over: bool,
    /// Packets dropped because they would not decode.
    pub decode_errors: u64,
}

fn layout_of(channels: &Channels) -> Option<ChannelLayout> {
    match channels {
        Channels::Positioned(p) => ChannelLayout::from_mask(p.bits()),
        other => ChannelLayout::default_for(other.count() as u16),
    }
}

/// The data just ends. Our network sources never raise this for a cut
/// transfer (they raise a categorised error).
fn is_plain_eof(e: &std::io::Error) -> bool {
    e.kind() == std::io::ErrorKind::UnexpectedEof && e.get_ref().is_none()
}

fn decode_error(context: &str, e: SymphoniaError) -> PlayerError {
    match e {
        SymphoniaError::IoError(io) if is_plain_eof(&io) => {
            PlayerError::new(ErrorCategory::Decode, format!("{context}: truncated media"))
        }
        SymphoniaError::IoError(io) => PlayerError::from_io(&io),
        SymphoniaError::Unsupported(what) => {
            PlayerError::unsupported(format!("{context}: unsupported {what}"))
        }
        other => PlayerError::new(ErrorCategory::Decode, format!("{context}: {other}")),
    }
}

/// Readers and decoders can panic on damaged media: that costs the media, not
/// the thread, nor the player.
fn contained<T>(f: impl FnOnce() -> Result<T, PlayerError>) -> Result<T, PlayerError> {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|_| {
        Err(PlayerError::new(
            ErrorCategory::Decode,
            "the decoder gave up on this media",
        ))
    })
}

/// The audio track of the media and a decoder for it.
fn decoder_for(reader: &dyn FormatReader) -> Result<(Track, Box<dyn AudioDecoder>), PlayerError> {
    let track = reader
        .default_track(TrackType::Audio)
        .ok_or_else(|| PlayerError::unsupported("no audio track"))?;
    let params =
        params_of(track).ok_or_else(|| PlayerError::unsupported("no audio codec parameters"))?;
    let decoder = demux::decoder(params).map_err(|e| decode_error("decoder", e))?;
    Ok((track.clone(), decoder))
}

/// Half a cosine from 1 to 0, `i` of `len` steps in.
fn falling(i: usize, len: usize) -> f32 {
    let x = (i + 1) as f32 / (len + 1) as f32;
    0.5 + 0.5 * (std::f32::consts::PI * x).cos()
}

impl SymphoniaPlayer {
    /// Load a local file.
    pub fn load(path: &std::path::Path) -> Result<Self, PlayerError> {
        let file = std::fs::File::open(path)
            .map_err(|e| PlayerError::from_io(&e).with_recoverable(false))?;
        let hint = FormatHint {
            extension: path
                .extension()
                .and_then(|e| e.to_str())
                .map(str::to_string),
            mime_type: None,
        };
        Self::open_source(Box::new(file), &hint, true)
    }

    /// Probe any `MediaSource` (HTTP, host-supplied). Reading it is taken to
    /// cost a transfer.
    pub fn open(source: Box<dyn MediaSource>, hint: &FormatHint) -> Result<Self, PlayerError> {
        Self::open_source(source, hint, false)
    }

    /// `cheap`: all of the source may be read to know its length or to find a
    /// place in it.
    pub(crate) fn open_source(
        source: Box<dyn MediaSource>,
        hint: &FormatHint,
        cheap: bool,
    ) -> Result<Self, PlayerError> {
        let seekable = source.is_seekable();
        let mss = MediaSourceStream::new(source, MediaSourceStreamOptions::default());
        let mut probe_hint = Hint::new();
        if let Some(ext) = hint.extension() {
            probe_hint.with_extension(&ext);
        }
        if let Some(mime) = &hint.mime_type {
            probe_hint.mime_type(mime);
        }
        contained(|| {
            let reader = demux::probe()
                .probe(
                    &probe_hint,
                    mss,
                    FormatOptions::default().prebuild_seek_index(cheap),
                    MetadataOptions::default(),
                )
                .map_err(|e| match e {
                    SymphoniaError::IoError(_) => decode_error("probe", e),
                    _ => PlayerError::unsupported("unrecognised media format"),
                })?;
            Self::from_reader(reader, seekable)
        })
    }

    fn from_reader(reader: Box<dyn FormatReader>, seekable: bool) -> Result<Self, PlayerError> {
        let (track, decoder) = decoder_for(reader.as_ref())?;
        let params = params_of(&track).expect("checked by decoder_for");
        let sample_rate = params.sample_rate.filter(|&r| r > 0).unwrap_or(44100);
        let layout = params
            .channels
            .as_ref()
            .and_then(layout_of)
            .or_else(|| ChannelLayout::default_for(2))
            .expect("stereo layout");
        // Demuxers set `bits_per_sample` only for integer PCM-style
        // codecs; FLAC leaves `sample_format` unset, so don't require it.
        // Above 24 bits the f32 pipeline can't carry every value.
        let is_float = matches!(
            params.sample_format,
            Some(
                symphonia::core::audio::sample::SampleFormat::F32
                    | symphonia::core::audio::sample::SampleFormat::F64
            )
        );
        let source_bits = params.bits_per_sample.filter(|&b| !is_float && b <= 24);
        let mut line = Timeline::new(&track, sample_rate);
        line.rough = reader.format_info().format == FORMAT_ID_MKV;
        let mut player = Self {
            track_id: track.id,
            first_ts: track.start_ts.get(),
            lead_in: lead_in(params.codec),
            line,
            sample_rate,
            layout,
            source_bits,
            codec: decoder.codec_info().short_name.to_uppercase(),
            total_frames: None,
            seekable,
            ready: VecDeque::new(),
            last_frame: Vec::new(),
            over: false,
            decode_errors: 0,
            reader,
            decoder,
        };
        // Only decoding tells what a decoder gives: HE-AAC has twice the
        // rate its container states, and stereo where that says mono.
        while player.ready.is_empty() && !player.over {
            player.step()?;
        }
        match player.ready.front() {
            Some(first) => (player.sample_rate, player.layout) = (first.rate, first.layout),
            None if player.decode_errors > 0 => {
                return Err(PlayerError::new(
                    ErrorCategory::Decode,
                    "none of it could be decoded",
                ));
            }
            None => {}
        }
        let profile = player.decoder.codec_params().profile;
        if let Some(CODEC_PROFILE_AAC_HE | CODEC_PROFILE_AAC_HE_V2) = profile {
            player.codec = "HE-AAC".into();
            // What the upper half of the band is made from is only sent every
            // half second or so.
            player.lead_in = Duration::from_millis(1100);
        }
        player.total_frames = player.length_of(&track);
        Ok(player)
    }

    fn length_of(&self, track: &Track) -> Option<u64> {
        let frames = if let Some(length) = track.duration.or(track.num_frames.map(Ticks::new)) {
            let ticks = length.get().checked_sub(counted_pre_skip(track).into())?;
            self.line.frames(i64::try_from(ticks).ok()?)
        } else {
            // Matroska: that of the whole file, on a clock of its own.
            let media = self.reader.media_info();
            let line = Timeline {
                clock: media.time_base?,
                ..self.line.clone()
            };
            line.frames(i64::try_from(media.duration?.get()).ok()?)
        };
        u64::try_from(frames).ok().filter(|frames| *frames > 0)
    }

    /// Metadata revisions read while probing (tags).
    pub(crate) fn format_reader_mut(&mut self) -> &mut dyn FormatReader {
        self.reader.as_mut()
    }

    /// Go to a place in the media: the next block starts there to the sample,
    /// decoded as if everything before it had been. (A stream of varying
    /// bitrate that has no index and isn't local is entered at about that
    /// place.) Returns the time reached, the end of the media when `to` lies
    /// past it.
    pub fn seek(&mut self, to: Duration) -> Result<Duration, PlayerError> {
        if !self.seekable {
            return Err(PlayerError::unsupported("this source cannot seek"));
        }
        let rate = f64::from(self.line.rate);
        let frames = |time: Duration| (time.as_secs_f64() * rate).round() as i64;
        let time = |frames: i64| Duration::from_secs_f64(frames.max(0) as f64 / rate);
        // The links of a chain before this one can't be reached.
        let target = frames(to).max(self.line.base);
        let end = self.duration().map(frames);
        self.ready.clear();
        self.last_frame.clear();
        self.over = end.is_some_and(|end| target >= end);
        if self.over {
            // There is nothing left to play.
            return Ok(time(end.unwrap_or(target)));
        }
        let from = target - self.line.base - frames(self.lead_in);
        let ts =
            (self.line.origin + self.line.ticks(from)).max(self.first_ts.min(self.line.origin));
        let to = SeekTo::Timestamp {
            ts: Timestamp::new(ts),
            track_id: self.track_id,
        };
        contained(|| {
            match self.reader.seek(SeekMode::Accurate, to) {
                Ok(_) | Err(SymphoniaError::ResetRequired) => {
                    self.decoder.reset();
                    self.line.seek(target);
                }
                Err(SymphoniaError::SeekError(SeekErrorKind::OutOfRange)) => self.over = true,
                Err(e) => return Err(decode_error("seek", e)),
            }
            Ok(time(target))
        })
    }

    /// Decode the next block. `Ok(None)` = normal end of stream; packets
    /// that don't decode become silence (counted in
    /// [`decode_errors`](Self::decode_errors)); transport errors come
    /// back as the [`PlayerError`] the source raised.
    pub fn decode_next(&mut self) -> Result<Option<Block>, PlayerError> {
        while self.ready.is_empty() && !self.over {
            contained(|| self.step())?;
        }
        Ok(self.ready.pop_front())
    }

    /// Read and decode packets until something is ready or the media is over.
    fn step(&mut self) -> Result<(), PlayerError> {
        let mut refused = 0;
        loop {
            let error = match self.reader.next_packet() {
                Ok(Some(packet)) if packet.track_id != self.track_id => continue,
                Ok(Some(packet)) => match self.decode(packet) {
                    Ok(true) => return Ok(()),
                    Ok(false) => continue,
                    Err(e) => e,
                },
                Ok(None) => {
                    self.over = true;
                    return Ok(());
                }
                // Symphonia reports the end of most containers this way.
                Err(SymphoniaError::IoError(e)) if is_plain_eof(&e) => {
                    self.over = true;
                    return Ok(());
                }
                Err(SymphoniaError::ResetRequired) => {
                    let (track, decoder) = decoder_for(self.reader.as_ref())?;
                    self.track_id = track.id;
                    self.first_ts = track.start_ts.get();
                    self.line.follow(&track);
                    self.decoder = decoder;
                    continue;
                }
                Err(e @ SymphoniaError::DecodeError(_)) => decode_error("read", e),
                Err(e) => return Err(decode_error("read", e)),
            };
            self.decode_errors += 1;
            refused += 1;
            if refused == MAX_REFUSED {
                return Err(error);
            }
        }
    }

    /// Whether the packet gave something to hear.
    fn decode(&mut self, mut packet: Packet) -> Result<bool, PlayerError> {
        let span = Span::take(&mut packet);
        // Whatever a decoder says, only this packet is lost.
        let decoded = match self.decoder.decode(&packet) {
            Ok(decoded) => decoded,
            Err(e) => return Err(decode_error("decode", e)),
        };
        let rate = decoded.spec().rate();
        let channels = decoded.spec().channels();
        let frames = decoded.frames();
        if frames == 0 {
            return Ok(false);
        }
        if !RATES.contains(&rate) {
            return Err(PlayerError::unsupported(format!("{rate} Hz")));
        }
        let mut layout = layout_of(channels)
            .ok_or_else(|| PlayerError::unsupported("this number of channels"))?;
        let mut samples: Vec<f32> = Vec::with_capacity(decoded.samples_interleaved());
        decoded.copy_to_vec_interleaved(&mut samples);
        if self.decoder.codec_params().codec == CODEC_ID_AAC && layout.has_center_pair() {
            // The 7.1 of AAC has five speakers in front and none at the sides.
            // Encoders write the usual one as if it were that: its front pair
            // comes first, near the center, and its sides after it.
            for frame in samples.as_chunks_mut::<8>().0 {
                frame.swap(0, 6);
                frame.swap(1, 7);
            }
            layout = ChannelLayout::default_for(8).expect("7.1");
        }
        if rate != self.line.rate {
            self.line.set_rate(rate);
        }
        let Some(placed) = self.line.place(span, frames) else {
            return Ok(false);
        };
        let ch = usize::from(layout.channels()).max(1);
        samples.truncate(placed.keep.end * ch);
        samples.drain(..placed.keep.start * ch);
        // Damaged packets give these, and files of floats can hold them:
        // filters would never get rid of one.
        for sample in &mut samples {
            if !sample.is_finite() {
                *sample = 0.0;
            }
        }
        if placed.hole > 0 {
            let start = placed.start - placed.hole as u64;
            self.fill(start, placed.hole, rate, layout);
            let ramp = (rate as usize / 200).min(samples.len() / ch);
            for (i, frame) in samples.chunks_exact_mut(ch).take(ramp).enumerate() {
                let gain = 1.0 - falling(i, ramp);
                frame.iter_mut().for_each(|s| *s *= gain);
            }
        }
        self.last_frame = samples[samples.len() - ch..].to_vec();
        self.ready.push_back(Block {
            start_frame: placed.start,
            rate,
            layout,
            samples,
        });
        Ok(true)
    }

    /// Silence in place of lost packets, which the last sample fades into.
    fn fill(&mut self, start_frame: u64, frames: usize, rate: u32, layout: ChannelLayout) {
        let ch = usize::from(layout.channels()).max(1);
        let mut samples = vec![0.0; frames * ch];
        if self.last_frame.len() == ch {
            let ramp = (rate as usize / 200).min(frames);
            for (i, frame) in samples.chunks_exact_mut(ch).take(ramp).enumerate() {
                for (sample, last) in frame.iter_mut().zip(&self.last_frame) {
                    *sample = last * falling(i, ramp);
                }
            }
        }
        self.ready.push_back(Block {
            start_frame,
            rate,
            layout,
            samples,
        });
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn channels(&self) -> u16 {
        self.layout.channels()
    }

    pub fn layout(&self) -> ChannelLayout {
        self.layout
    }

    /// Integer bit depth of a lossless source (≤ 24 bits), `None` for
    /// lossy codecs and wider PCM.
    pub fn source_bits(&self) -> Option<u32> {
        self.source_bits
    }

    pub fn codec(&self) -> &str {
        &self.codec
    }

    /// The length at [`sample_rate`](Self::sample_rate): what the media says,
    /// or an estimate. Decoding goes on to where the media really ends.
    pub fn total_frames(&self) -> Option<u64> {
        self.total_frames
    }

    pub fn duration(&self) -> Option<Duration> {
        self.total_frames
            .map(|f| Duration::from_secs_f64(f as f64 / f64::from(self.sample_rate)))
    }

    pub fn is_seekable(&self) -> bool {
        self.seekable
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone() -> SymphoniaPlayer {
        let bytes = include_bytes!("../tests/fixtures/tone16.flac").to_vec();
        SymphoniaPlayer::open(
            Box::new(std::io::Cursor::new(bytes)),
            &FormatHint {
                extension: Some("flac".into()),
                mime_type: None,
            },
        )
        .unwrap()
    }

    fn drain(p: &mut SymphoniaPlayer) -> Vec<f32> {
        let mut all = Vec::new();
        while let Some(b) = p.decode_next().unwrap() {
            all.extend(b.samples);
        }
        all
    }

    #[test]
    fn flac_is_recognised_as_exact_16_bit() {
        let mut p = tone();
        assert_eq!(p.source_bits(), Some(16));
        let all = drain(&mut p);
        for s in &all {
            let v = s * 32768.0;
            assert_eq!(v, v.round(), "off the 16-bit grid");
        }
        assert_eq!(all.len(), 2 * 2205);
    }

    #[test]
    fn accurate_seek_lands_on_the_exact_frame() {
        let reference = drain(&mut tone());
        for target in [0u64, 1, 777, 1500, 2204] {
            let mut p = tone();
            let to = Duration::from_secs_f64(target as f64 / 22050.0);
            assert_eq!(p.seek(to).unwrap(), to);
            let first = p.decode_next().unwrap().unwrap();
            assert_eq!(first.start_frame, target);
            let mut got = first.samples;
            got.extend(drain(&mut p));
            assert_eq!(got, reference[(target as usize) * 2..], "target {target}");
        }
    }

    /// A line whose clock ticks once per frame.
    fn line(rate: u32) -> Timeline {
        Timeline {
            clock: TimeBase::try_from_recip(rate).unwrap(),
            origin: 0,
            base: 0,
            rate,
            next: None,
            heard: Some(0),
            from: 0,
            rough: false,
        }
    }

    /// What is given out of a packet of 1000 frames: the silence before it,
    /// where it starts and how much of it.
    fn place(line: &mut Timeline, pts: i64) -> Option<(usize, u64, usize)> {
        let packet = Span {
            pts: Some(pts),
            skip: 0,
            keep: 0,
            cut: 0,
        };
        let placed = line.place(packet, 1000)?;
        Some((placed.hole, placed.start, placed.keep.len()))
    }

    #[test]
    fn a_lost_packet_leaves_a_hole_of_its_length() {
        let mut line = line(48_000);
        assert_eq!(place(&mut line, 0), Some((0, 0, 1000)));
        assert_eq!(place(&mut line, 2000), Some((1000, 2000, 1000)));
        // A clock that jumps by minutes lost nothing.
        let far = 48_000 * 60;
        assert_eq!(place(&mut line, far), Some((0, far as u64, 1000)));
    }

    #[test]
    fn a_clock_that_goes_back_does_not_take_the_music_with_it() {
        let mut line = line(48_000);
        assert_eq!(place(&mut line, 0), Some((0, 0, 1000)));
        assert_eq!(place(&mut line, 1000), Some((0, 1000, 1000)));
        assert_eq!(place(&mut line, 0), Some((0, 2000, 1000)));
        assert_eq!(place(&mut line, 1000), Some((0, 3000, 1000)));
    }

    /// In milliseconds, 1000 frames at 44.1 kHz take 22 or 23.
    #[test]
    fn a_rough_clock_neither_tears_nor_doubles_packets() {
        let mut line = Timeline {
            clock: TimeBase::try_from_recip(1000).unwrap(),
            rough: true,
            ..line(44_100)
        };
        for i in 0..5_000 {
            let start = i * 1000;
            let placed = place(&mut line, (start * 1000 + 22_050) / 44_100);
            assert_eq!(placed, Some((0, start as u64, 1000)));
        }
    }

    #[test]
    fn what_an_encoder_added_is_left_out() {
        let mut line = Timeline {
            next: Some((-1024, Some(-1024))),
            ..line(44_100)
        };
        assert_eq!(place(&mut line, -1024), None);
        assert_eq!(place(&mut line, -24), Some((0, 0, 976)));
        let last = Span {
            pts: Some(976),
            skip: 0,
            keep: 300,
            cut: 700,
        };
        let placed = line.place(last, 1000).unwrap();
        assert_eq!((placed.start, placed.keep), (976, 0..300));
    }

    #[test]
    fn a_seek_starts_at_its_target() {
        let mut line = line(48_000);
        line.seek(5_300);
        // On the way there, for the decoder to be right.
        assert_eq!(place(&mut line, 3_000), None);
        assert_eq!(place(&mut line, 4_000), None);
        assert_eq!(place(&mut line, 5_000), Some((0, 5_300, 700)));
        assert_eq!(place(&mut line, 6_000), Some((0, 6_000, 1000)));
    }

    #[test]
    fn the_time_stays_when_the_rate_changes() {
        let mut line = line(44_100);
        for i in 0..441 {
            place(&mut line, i * 1000);
        }
        line.set_rate(48_000);
        line.clock = TimeBase::try_from_recip(48_000).unwrap();
        // Ten seconds are ten seconds.
        assert_eq!(place(&mut line, 480_000), Some((0, 480_000, 1000)));
    }

    #[test]
    fn seek_past_the_end_ends_the_stream() {
        let mut p = tone();
        assert_eq!(
            p.seek(Duration::from_secs(1)).unwrap(),
            Duration::from_millis(100)
        );
        assert!(p.decode_next().unwrap().is_none());
    }
}
