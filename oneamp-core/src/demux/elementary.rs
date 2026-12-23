//! Streams of bare frames: MPEG audio (layers I to III) and ADTS AAC, with no
//! container to say where the frames are, how long the whole is, or which
//! samples the encoder added.
//!
//! What this reader holds to, and symphonia's own don't:
//!
//! * a length is information, never an end: whatever a header or an estimate
//!   says, playback goes on to the last frame;
//! * files joined end to end play through, each part trimmed by its own encoder
//!   tag, also when the sample rate or the channels change from one to the next;
//! * bytes that look like a frame are one when another follows, so that noise,
//!   tags in the middle and cut frames cost no more than themselves;
//! * a seek reads what lies around the target instead of all that comes
//!   before it, and starts early enough for the bit reservoir to be full.

use std::collections::VecDeque;
use std::io::{ErrorKind, Read, Seek, SeekFrom};
use symphonia::core::audio::layouts::{CHANNEL_LAYOUT_MONO, CHANNEL_LAYOUT_STEREO};
use symphonia::core::codecs::CodecParameters;
use symphonia::core::codecs::audio::AudioCodecParameters;
use symphonia::core::codecs::audio::well_known::{
    CODEC_ID_AAC, CODEC_ID_MP1, CODEC_ID_MP2, CODEC_ID_MP3,
};
use symphonia::core::errors::{Error, Result, SeekErrorKind, decode_error, seek_error};
use symphonia::core::formats::probe::{
    ProbeDataMatchSpec, ProbeFormatData, ProbeableFormat, Score, Scoreable,
};
use symphonia::core::formats::well_known::{
    FORMAT_ID_ADTS, FORMAT_ID_MP1, FORMAT_ID_MP2, FORMAT_ID_MP3,
};
use symphonia::core::formats::{
    FormatInfo, FormatOptions, FormatReader, MediaInfo, SeekMode, SeekTo, SeekedTo, Track,
    TrackFlags,
};
use symphonia::core::io::{FiniteStream, MediaSource, MediaSourceStream, ReadBytes, ScopedStream};
use symphonia::core::meta::{ChapterGroup, Metadata, MetadataLog};
use symphonia::core::packet::Packet;
use symphonia::core::units::{Duration, TimeBase, Timestamp};

/// Ticks per second of the reader's clock: a multiple of every sample rate
/// these formats have, so that one clock serves a stream whose rate changes.
const CLOCK: u32 = 28_224_000;

/// What a decoder adds before the first sample of layer III, on top of what
/// the encoder says it added.
const LAYER3_DECODER_DELAY: u64 = 529;

/// Frames between two entries of the seek index.
const INDEX_STEP: u32 = 64;

/// Frames a seek reads before the target: the bit reservoir reaches back eleven
/// at the most.
const LEAD_IN: u64 = 16;

/// Seeking by reading everything on the way is worth it up to this many
/// bytes when reading costs a transfer.
const READ_THROUGH: u64 = 256 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Codec {
    Layer1,
    Layer2,
    Layer3,
    Aac,
}

impl Codec {
    fn info(self) -> FormatInfo {
        let (format, short_name, long_name) = match self {
            Codec::Layer1 => (FORMAT_ID_MP1, "mp1", "MPEG Audio Layer 1 Native"),
            Codec::Layer2 => (FORMAT_ID_MP2, "mp2", "MPEG Audio Layer 2 Native"),
            Codec::Layer3 => (FORMAT_ID_MP3, "mp3", "MPEG Audio Layer 3 Native"),
            Codec::Aac => (FORMAT_ID_ADTS, "aac", "Audio Data Transport Stream (AAC)"),
        };
        FormatInfo {
            format,
            short_name,
            long_name,
        }
    }
}

/// What the header of a frame says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Frame {
    codec: Codec,
    rate: u32,
    /// 0 when the AAC data itself says.
    channels: u8,
    /// Samples per channel.
    samples: u32,
    /// Bytes, header included.
    size: usize,
    /// Bit/s; 0 for AAC, whose frames only have a size.
    bitrate: u32,
    /// Bytes of header and side information. The others of a layer III frame
    /// go to the bit reservoir.
    overhead: usize,
}

impl Frame {
    /// Bytes [`parse`](Self::parse) looks at.
    const HEADER: usize = 7;

    fn parse(bytes: &[u8]) -> Option<Self> {
        let &[0xff, second, third, fourth, ..] = bytes else {
            return None;
        };
        if second & 0xf6 == 0xf0 {
            return Self::parse_adts(bytes);
        }
        if second & 0xe0 != 0xe0 {
            return None;
        }
        const LAYER1: [u16; 14] = [
            32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448,
        ];
        const LAYER2: [u16; 14] = [
            32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384,
        ];
        const LAYER3: [u16; 14] = [
            32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
        ];
        const LOW_LAYER1: [u16; 14] = [
            32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256,
        ];
        const LOW: [u16; 14] = [8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];
        // MPEG-1, or the half and quarter rates of MPEG-2 and its extension.
        let (low, halvings) = match (second >> 3) & 3 {
            0b11 => (false, 0),
            0b10 => (true, 1),
            0b00 => (true, 2),
            _ => return None,
        };
        let (codec, kbps) = match ((second >> 1) & 3, low) {
            (0b11, false) => (Codec::Layer1, &LAYER1),
            (0b11, true) => (Codec::Layer1, &LOW_LAYER1),
            (0b10, false) => (Codec::Layer2, &LAYER2),
            (0b01, false) => (Codec::Layer3, &LAYER3),
            (0b10, true) => (Codec::Layer2, &LOW),
            (0b01, true) => (Codec::Layer3, &LOW),
            _ => return None,
        };
        // Index 0 is a bitrate of the encoder's own making, 15 is forbidden.
        let index = usize::from(third >> 4).checked_sub(1)?;
        let bitrate = u32::from(*kbps.get(index)?) * 1000;
        let rate = *[44100u32, 48000, 32000].get(usize::from((third >> 2) & 3))? >> halvings;
        let padding = u32::from((third >> 1) & 1);
        let mono = fourth >> 6 == 0b11;
        let crc = if second & 1 == 0 { 2 } else { 0 };
        let (samples, size, overhead) = match codec {
            Codec::Layer1 => (384, (12 * bitrate / rate + padding) * 4, 4),
            Codec::Layer2 => (1152, 144 * bitrate / rate + padding, 4),
            _ => {
                let side = match (low, mono) {
                    (false, false) => 32,
                    (true, true) => 9,
                    _ => 17,
                };
                let samples = if low { 576 } else { 1152 };
                let size = samples / 8 * bitrate / rate + padding;
                (samples, size, 4 + crc + side)
            }
        };
        Some(Self {
            codec,
            rate,
            channels: if mono { 1 } else { 2 },
            samples,
            size: size as usize,
            bitrate,
            overhead,
        })
    }

    fn parse_adts(bytes: &[u8]) -> Option<Self> {
        const RATES: [u32; 13] = [
            96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350,
        ];
        let b = bytes.get(..Self::HEADER)?;
        let rate = *RATES.get(usize::from((b[2] >> 2) & 15))?;
        let config = ((b[2] & 1) << 2) | (b[3] >> 6);
        let size =
            (usize::from(b[3] & 3) << 11) | (usize::from(b[4]) << 3) | usize::from(b[5] >> 5);
        let overhead = if b[1] & 1 == 0 { 9 } else { 7 };
        (size > overhead).then_some(Self {
            codec: Codec::Aac,
            rate,
            channels: if config == 7 { 8 } else { config },
            samples: 1024 * (u32::from(b[6] & 3) + 1),
            size,
            bitrate: 0,
            overhead,
        })
    }

    fn ticks(&self) -> u64 {
        u64::from(self.samples) * self.tick()
    }

    /// Ticks of one sample.
    fn tick(&self) -> u64 {
        u64::from(CLOCK / self.rate)
    }

    /// Whether this frame can come after `other` in one stream. The channels
    /// don't count: an information frame in mono starts many a stereo file.
    fn follows(&self, other: &Self) -> bool {
        self.codec == other.codec && self.rate == other.rate
    }

    fn same_format(&self, other: &Self) -> bool {
        self.follows(other) && self.channels == other.channels
    }

    fn track(&self) -> Track {
        let mut params = AudioCodecParameters::new();
        params
            .for_codec(match self.codec {
                Codec::Layer1 => CODEC_ID_MP1,
                Codec::Layer2 => CODEC_ID_MP2,
                Codec::Layer3 => CODEC_ID_MP3,
                Codec::Aac => CODEC_ID_AAC,
            })
            .with_sample_rate(self.rate);
        match self.channels {
            1 => params.with_channels(CHANNEL_LAYOUT_MONO),
            2 => params.with_channels(CHANNEL_LAYOUT_STEREO),
            // ADTS frames go to the decoder whole: it reads the layout there.
            _ => &mut params,
        };
        let mut track = Track::new(0);
        track
            .with_time_base(TimeBase::try_from_recip(CLOCK).expect("not zero"))
            .with_codec_params(CodecParameters::Audio(params))
            .with_flags(TrackFlags::DEFAULT);
        track
    }
}

fn be32(bytes: &[u8]) -> u32 {
    bytes.iter().fold(0, |n, b| (n << 8) | u32::from(*b))
}

/// Bytes of a tag that starts here, all of them to be skipped.
fn tag_len(bytes: &[u8]) -> Option<u64> {
    if let [b'I', b'D', b'3', major, minor, flags, size @ ..] = bytes
        && *major != 0xff
        && *minor != 0xff
        && let Some(size) = size.first_chunk::<4>()
        && size.iter().all(|b| b & 0x80 == 0)
    {
        let size = size.iter().fold(0, |n, b| (n << 7) | u64::from(*b));
        return Some(10 + size + if flags & 0x10 != 0 { 10 } else { 0 });
    }
    if bytes.starts_with(b"TAG") {
        return Some(128);
    }
    if bytes.starts_with(b"APETAGEX") && bytes.len() >= 32 {
        let le32 = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().expect("4 bytes"));
        // The footer has the same shape as the header.
        let header = le32(20) & (1 << 29) != 0;
        return Some(32 + if header { u64::from(le32(12)) } else { 0 });
    }
    None
}

/// What the first frame of many layer III files says in place of music.
#[derive(Debug, Default)]
struct Information {
    frames: Option<u64>,
    /// From this frame on, itself included.
    bytes: Option<u64>,
    /// All frames have the same bitrate.
    constant: bool,
    /// Samples the encoder added at the start and at the end.
    added: Option<(u32, u32)>,
    /// Fractions of the time and of the bytes that go together.
    toc: Vec<(f64, f64)>,
}

impl Information {
    fn read(frame: &Frame, data: &[u8]) -> Option<Self> {
        if frame.codec != Codec::Layer3 {
            return None;
        }
        // Many writers leave a checksum out of the count.
        [frame.overhead, frame.overhead.wrapping_sub(2)]
            .into_iter()
            .find_map(|at| Self::read_xing(data.get(at..)?))
            .or_else(|| Self::read_vbri(data.get(36..)?))
    }

    fn read_xing(data: &[u8]) -> Option<Self> {
        let constant = match data.get(..4)? {
            b"Xing" => false,
            b"Info" => true,
            _ => return None,
        };
        let flags = be32(data.get(4..8)?);
        let mut rest = data.get(8..)?;
        let mut field = |bit: u32, len: usize| -> Option<&[u8]> {
            if flags & bit == 0 {
                return None;
            }
            let (field, after) = rest.split_at_checked(len)?;
            rest = after;
            Some(field)
        };
        let positive = |field: &[u8]| Some(u64::from(be32(field))).filter(|n| *n > 0);
        let frames = field(1, 4).and_then(positive);
        let bytes = field(2, 4).and_then(positive);
        let toc = field(4, 100).map_or_else(Vec::new, |toc| {
            let points = toc.iter().map(|b| f64::from(*b) / 256.0).chain([1.0]);
            let points: Vec<_> = points
                .enumerate()
                .map(|(i, at)| (i as f64 / 100.0, at))
                .collect();
            let rises = points.windows(2).all(|w| w[0].1 <= w[1].1);
            if rises { points } else { Vec::new() }
        });
        field(8, 4);
        // The encoders that fill in the extension of LAME.
        let known = [&b"LAME"[..], b"Lavf", b"Lavc"];
        let added = rest
            .get(21..24)
            .filter(|_| known.iter().any(|name| rest.starts_with(name)))
            .map(|field| (be32(field) >> 12, be32(field) & 0xfff));
        Some(Self {
            frames,
            bytes,
            constant,
            added,
            toc,
        })
    }

    fn read_vbri(data: &[u8]) -> Option<Self> {
        if data.get(..4)? != b"VBRI" {
            return None;
        }
        let be16 = |at: usize| data.get(at..at + 2).map(|b| be32(b) as usize);
        let bytes = u64::from(be32(data.get(10..14)?));
        let frames = u64::from(be32(data.get(14..18)?));
        let (entries, scale, width, step) = (be16(18)?, be16(20)?, be16(22)?, be16(24)?);
        let mut toc = Vec::new();
        if frames > 0 && bytes > 0 && step > 0 && (1..=4).contains(&width) {
            let sizes = data.get(26..).unwrap_or_default().chunks_exact(width);
            let mut at = 0;
            toc.push((0.0, 0.0));
            for (i, size) in sizes.take(entries).enumerate() {
                at += u64::from(be32(size)) * scale as u64;
                let time = ((i + 1) * step) as f64 / frames as f64;
                let place = at as f64 / bytes as f64;
                if time >= 1.0 || place >= 1.0 {
                    break;
                }
                toc.push((time, place));
            }
            toc.push((1.0, 1.0));
        }
        Some(Self {
            frames: (frames > 0).then_some(frames),
            bytes: (bytes > 0).then_some(bytes),
            constant: false,
            added: None,
            toc,
        })
    }
}

/// A run of frames that one encoder made, in ticks.
#[derive(Debug, Clone, Copy, Default)]
struct Part {
    /// Where its first sample heard is on the clock.
    start: u64,
    /// Decoded so far.
    decoded: u64,
    /// Decoded, but not to be heard, at the start.
    delay: u64,
    /// Decoded when the encoder's own samples begin at the end.
    end: Option<u64>,
}

impl Part {
    /// The clock at the next sample decoded, below zero while the first ones
    /// are not to be heard.
    fn clock(&self) -> i64 {
        (self.start + self.decoded) as i64 - self.delay as i64
    }

    /// The clock at the last sample heard.
    fn heard(&self) -> u64 {
        let decoded = self.end.map_or(self.decoded, |end| end.min(self.decoded));
        self.start + decoded.saturating_sub(self.delay)
    }

    fn is_over(&self) -> bool {
        self.end.is_some_and(|end| self.decoded >= end)
    }

    /// Ticks of a frame of `len` not to be heard at its start and its end.
    fn trims(&self, len: u64) -> (u64, u64) {
        let start = self.delay.saturating_sub(self.decoded).min(len);
        let end = self
            .end
            .map_or(0, |end| (self.decoded + len).saturating_sub(end));
        (start, end.min(len - start))
    }

    /// What comes after this one.
    fn next(&self) -> Self {
        Self {
            start: self.heard(),
            ..Self::default()
        }
    }
}

/// A place in the stream where a frame may start.
#[derive(Debug, Clone, Copy, Default)]
struct Place {
    pos: u64,
    part: Part,
}

/// The bytes around the reading position.
struct Window<'s> {
    io: MediaSourceStream<'s>,
    buf: Vec<u8>,
    /// Where `buf` starts in the source.
    base: u64,
    at: usize,
}

impl Window<'_> {
    /// Read bytes that stay at hand for the way back.
    const KEPT: usize = 64 * 1024;

    fn pos(&self) -> u64 {
        self.base + self.at as u64
    }

    /// What follows: at least `len` bytes, unless the source ends before.
    fn peek(&mut self, len: usize) -> Result<&[u8]> {
        let have = self.buf.len() - self.at;
        if have < len {
            if self.at > 2 * Self::KEPT {
                let gone = self.at - Self::KEPT;
                self.buf.drain(..gone);
                self.base += gone as u64;
                self.at -= gone;
            }
            let end = self.buf.len();
            self.buf.resize(end + len - have, 0);
            let read = self.io.read(&mut self.buf[end..]);
            self.buf
                .truncate(end + read.as_ref().map_or(0, |read| *read));
            read?;
        }
        Ok(&self.buf[self.at..])
    }

    fn go_to(&mut self, pos: u64) -> Result<()> {
        let end = self.base + self.buf.len() as u64;
        if (self.base..=end).contains(&pos) {
            self.at = (pos - self.base) as usize;
        } else if self.io.is_seekable() {
            self.io.seek(SeekFrom::Start(pos))?;
            self.buf.clear();
            self.base = pos;
            self.at = 0;
        } else if pos > end {
            self.io.ignore_bytes(pos - end)?;
            self.buf.clear();
            self.base = pos;
            self.at = 0;
        } else {
            return seek_error(SeekErrorKind::ForwardOnly);
        }
        Ok(())
    }

    /// The end of the source counts as reached when a skip leads past it.
    fn skip(&mut self, len: u64) -> Result<()> {
        match self.go_to(self.pos() + len) {
            Err(Error::IoError(e)) if e.kind() == ErrorKind::UnexpectedEof => {
                self.buf.clear();
                self.at = 0;
                Ok(())
            }
            other => other,
        }
    }

    /// A frame `offset` bytes ahead that another one follows, or a tag, or
    /// the end of the stream if it is like those `before`.
    fn frame_at(&mut self, offset: usize, before: Option<Frame>) -> Result<Option<Frame>> {
        let head = self.peek(offset + Frame::HEADER)?;
        let Some(frame) = head.get(offset..).and_then(Frame::parse) else {
            return Ok(None);
        };
        let end = offset + frame.size;
        // Room for the longest start of a tag.
        let bytes = self.peek(end + 32)?;
        let goes_on = match bytes.get(end..) {
            None => false,
            Some(rest) if rest.len() < 4 => before.is_none_or(|before| frame.follows(&before)),
            Some(rest) => {
                tag_len(rest).is_some()
                    || Frame::parse(rest).is_some_and(|next| next.follows(&frame))
            }
        };
        Ok(goes_on.then_some(frame))
    }

    /// Whether the frame here is whole though nothing its like follows: its
    /// own bytes hold no other one.
    fn is_whole(&mut self, frame: &Frame) -> Result<bool> {
        if self.peek(frame.size)?.len() < frame.size {
            return Ok(false);
        }
        for offset in 1..frame.size {
            let at_sync = matches!(
                self.buf[self.at + offset..],
                [0xff, second, ..] if second & 0xe0 == 0xe0
            );
            if at_sync
                && self
                    .frame_at(offset, Some(*frame))?
                    .is_some_and(|inner| inner.follows(frame))
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Where the tags at the end of a source of `len` bytes begin.
    fn end_of_audio(&mut self, len: u64) -> Result<u64> {
        let mut end = len;
        for size in [128, 32] {
            let Some(at) = end.checked_sub(size) else {
                break;
            };
            self.go_to(at)?;
            let tag = self.peek(size as usize)?;
            if size == 128 && tag.starts_with(b"TAG") {
                end = at;
            } else if size == 32 && tag.starts_with(b"APETAGEX") {
                let le32 = |at: usize| {
                    let field = tag.get(at..at + 4).and_then(|field| field.first_chunk());
                    u32::from_le_bytes(*field.unwrap_or(&[0; 4]))
                };
                let header = if le32(20) & (1 << 31) != 0 { 32 } else { 0 };
                end = end.saturating_sub(u64::from(le32(12)) + header);
            }
        }
        Ok(end)
    }

    /// Move to the next frame. One like `before`, right here, only has to be
    /// whole; any other needs a second one after it.
    fn sync(&mut self, before: Option<Frame>) -> Result<Option<Frame>> {
        let mut expected = before;
        loop {
            let head = self.peek(32)?;
            if head.len() < 4 {
                return Ok(None);
            }
            if let Some(len) = tag_len(head) {
                self.skip(len)?;
                continue;
            }
            if let Some(frame) = self.frame_at(0, before)? {
                return Ok(Some(frame));
            }
            if let Some(before) = expected.take()
                && let Some(frame) = Frame::parse(self.peek(Frame::HEADER)?)
                && frame.follows(&before)
                && self.is_whole(&frame)?
            {
                return Ok(Some(frame));
            }
            // On to the next byte that may start a frame or a tag.
            self.at += 1;
            loop {
                let bytes = self.peek(512)?;
                let next = bytes.windows(2).position(|w| {
                    matches!(w, [0xff, second] if second & 0xe0 == 0xe0) || w == b"ID" || w == b"AP"
                });
                match next {
                    Some(offset) => {
                        self.at += offset;
                        break;
                    }
                    None if bytes.len() < 512 => {
                        self.at = self.buf.len();
                        return Ok(None);
                    }
                    None => self.at += 511,
                }
            }
        }
    }
}

/// Where the bytes of the first part lie in time, for seeks past what has
/// been read.
#[derive(Debug, Default)]
struct Chart {
    /// Ticks decoded and position, both rising.
    points: Vec<(u64, u64)>,
    /// Every frame takes as much time as its bytes: the chart is exact.
    constant: bool,
}

impl Chart {
    fn between(points: impl Iterator<Item = ((u64, u64), (u64, u64))>, x: u64) -> Option<u64> {
        for ((x0, y0), (x1, y1)) in points {
            if x <= x1 && x1 > x0 {
                let part = u128::from(x.max(x0) - x0) * u128::from(y1 - y0);
                return Some(y0 + (part / u128::from(x1 - x0)) as u64);
            }
        }
        None
    }

    fn pairs(&self) -> impl Iterator<Item = ((u64, u64), (u64, u64))> + '_ {
        self.points.windows(2).map(|w| (w[0], w[1]))
    }

    fn position(&self, decoded: u64) -> Option<u64> {
        Self::between(self.pairs(), decoded)
    }

    fn decoded(&self, pos: u64) -> Option<u64> {
        let flip = |(time, pos): (u64, u64)| (pos, time);
        Self::between(self.pairs().map(|(a, b)| (flip(a), flip(b))), pos)
    }
}

pub(super) struct ElementaryReader<'s> {
    window: Window<'s>,
    part: Part,
    /// The last frame read.
    last: Option<Frame>,
    /// Frames all the way from the start up to `frontier`.
    index: Vec<Place>,
    frontier: Place,
    since_entry: u32,
    chart: Chart,
    /// Reading everything on the way to a target costs next to nothing.
    cheap: bool,
    info: FormatInfo,
    media_info: MediaInfo,
    tracks: [Track; 1],
    /// The frame `tracks` describes.
    described: Frame,
    metadata: MetadataLog,
    chapters: Option<ChapterGroup>,
}

impl<'s> ElementaryReader<'s> {
    fn try_new(io: MediaSourceStream<'s>, opts: FormatOptions) -> Result<Self> {
        let mut window = Window {
            base: io.pos(),
            io,
            buf: Vec::new(),
            at: 0,
        };
        let Some(first) = window.sync(None)? else {
            return decode_error("elementary: no frame");
        };
        let start = Place {
            pos: window.pos(),
            part: Part::default(),
        };
        let mut reader = Self {
            window,
            part: start.part,
            last: None,
            index: Vec::new(),
            frontier: start,
            since_entry: 0,
            chart: Chart::default(),
            cheap: opts.prebuild_seek_index,
            info: first.codec.info(),
            media_info: MediaInfo::default(),
            tracks: [first.track()],
            described: first,
            metadata: opts.external_data.metadata.unwrap_or_default(),
            chapters: opts.external_data.chapters,
        };
        let (length, exact) = reader.measure(start)?;
        let Some(first) = reader.next_frame()? else {
            return decode_error("elementary: no audio frame");
        };
        reader.describe(&first);
        if let Some(ticks) = length {
            let track = &mut reader.tracks[0];
            track.with_duration(Duration::new(ticks));
            if exact {
                track.with_num_frames(ticks / first.tick());
            }
        }
        reader.media_info = MediaInfo::from_track(&reader.tracks[0]);
        Ok(reader)
    }

    fn describe(&mut self, frame: &Frame) {
        let length = (self.tracks[0].duration, self.tracks[0].num_frames);
        self.info = frame.codec.info();
        self.tracks = [frame.track()];
        (self.tracks[0].duration, self.tracks[0].num_frames) = length;
        self.described = *frame;
    }

    fn place(&self) -> Place {
        Place {
            pos: self.window.pos(),
            part: self.part,
        }
    }

    fn go_to(&mut self, place: Place) -> Result<()> {
        self.window.go_to(place.pos)?;
        self.part = place.part;
        Ok(())
    }

    /// The next frame of music, the reading position left at its first byte.
    /// Information frames on the way start a new part.
    fn next_frame(&mut self) -> Result<Option<Frame>> {
        loop {
            let known = self.window.pos() == self.frontier.pos;
            let Some(frame) = self.window.sync(self.last)? else {
                return Ok(None);
            };
            self.last = Some(frame);
            let data = self.window.peek(frame.size)?;
            if let Some(info) = Information::read(&frame, &data[..frame.size]) {
                let ticks = frame.ticks();
                self.part = self.part.next();
                let samples = |n: u32| u64::from(n) * frame.tick();
                let delay = LAYER3_DECODER_DELAY * frame.tick();
                if let Some((before, after)) = info.added {
                    self.part.delay = samples(before) + delay;
                    self.part.end = info
                        .frames
                        .map(|n| (n * ticks).saturating_sub(samples(after).saturating_sub(delay)));
                }
                self.window.skip(frame.size as u64)?;
            } else {
                if self.part.is_over() {
                    // More than the encoder of this part spoke of.
                    self.part = self.part.next();
                }
                if known {
                    self.frontier = self.place();
                }
                return Ok(Some(frame));
            }
            if known {
                self.frontier = self.place();
            }
        }
    }

    /// Go past the frame that starts here.
    fn advance(&mut self, frame: &Frame) -> Result<()> {
        let from = self.place();
        self.window.skip(frame.size as u64)?;
        self.part.decoded += frame.ticks();
        if from.pos == self.frontier.pos && self.window.io.is_seekable() {
            if self.since_entry == 0 {
                self.index.push(from);
            }
            self.since_entry = (self.since_entry + 1) % INDEX_STEP;
            self.frontier = self.place();
        }
        Ok(())
    }

    /// The length in ticks and whether it is exact, from a stream read from
    /// `start` on; back there afterwards. Also draws the chart.
    fn measure(&mut self, start: Place) -> Result<(Option<u64>, bool)> {
        let Some(len) = self.window.io.byte_len() else {
            // A stream that goes on: only a header could tell.
            return Ok((None, false));
        };
        let head = self.window.sync(None)?;
        let info = match head {
            Some(frame) => {
                let data = self.window.peek(frame.size)?;
                Information::read(&frame, &data[..frame.size])
            }
            None => None,
        };
        let Some(first) = self.next_frame()? else {
            return Ok((None, false));
        };
        let audio = self.place();
        let ticks = first.ticks();
        // The header counts itself in the bytes, not in the frames.
        let stated = info.as_ref().and_then(|info| info.frames);
        let bytes = info.as_ref().and_then(|info| info.bytes);
        let mut end = bytes
            .map_or(len, |bytes| (start.pos + bytes).min(len))
            .max(audio.pos);
        let constant = match &info {
            Some(info) => info.constant,
            None => first.bitrate > 0 && self.is_constant(&first, audio, len)?,
        };
        let size =
            f64::from(first.samples) * f64::from(first.bitrate) / 8.0 / f64::from(first.rate);
        if constant && stated.is_none() && self.cheap && self.window.io.is_seekable() {
            end = self.window.end_of_audio(len)?.max(audio.pos);
        }

        let mut exact = true;
        let mut frames = match stated {
            // Less is there than the header speaks of: a cut transfer.
            Some(n) if bytes.is_some_and(|bytes| start.pos + bytes > len + 4096) => {
                exact = false;
                let share = (len - audio.pos) as f64 / bytes.unwrap_or(1) as f64;
                (n as f64 * share) as u64
            }
            Some(n) => n,
            None if constant => ((end - audio.pos) as f64 / size).round() as u64,
            None => 0,
        };
        if frames == 0 && self.window.io.is_seekable() && self.cheap {
            // Read it all; that fills the index too.
            while let Some(frame) = self.next_frame()? {
                self.advance(&frame)?;
            }
            let ticks = self.part.heard();
            self.chart_of(&info, audio, ticks, end, false);
            self.last = None;
            self.go_to(start)?;
            return Ok((Some(ticks), true));
        }
        if frames == 0 {
            exact = false;
            self.go_to(audio)?;
            frames = ((end - audio.pos) as f64 / self.average_size(audio)?).round() as u64;
        }
        let charted = if constant {
            audio.pos + (frames as f64 * size).round() as u64
        } else {
            end
        };
        self.chart_of(&info, audio, frames * ticks, charted, constant);

        // What the header describes may only be the first of several files
        // joined together.
        self.go_to(audio)?;
        self.part.decoded = frames * ticks;
        let mut length = self.part.heard();
        let more = len - end;
        let worth_a_look = if self.cheap {
            more > 256
        } else {
            more > READ_THROUGH && more > len / 20
        };
        if worth_a_look && stated.is_some() && self.window.io.is_seekable() {
            self.window.go_to(end)?;
            let frontier = std::mem::take(&mut self.frontier);
            if self.cheap {
                while let Some(frame) = self.next_frame()? {
                    self.advance(&frame)?;
                }
                length = self.part.heard();
            } else if self.next_frame()?.is_some() {
                exact = false;
                length += (u128::from(more) * u128::from(frames * ticks)
                    / u128::from((end - audio.pos).max(1))) as u64;
            }
            self.frontier = frontier;
        }
        self.last = None;
        self.go_to(start)?;
        Ok((Some(length), exact))
    }

    fn chart_of(
        &mut self,
        info: &Option<Information>,
        audio: Place,
        ticks: u64,
        end: u64,
        constant: bool,
    ) {
        let span = end.saturating_sub(audio.pos);
        let toc = info.as_ref().filter(|i| !constant && i.toc.len() > 1);
        self.chart = Chart {
            points: match toc {
                Some(info) => info
                    .toc
                    .iter()
                    .map(|(time, place)| {
                        (
                            (ticks as f64 * time) as u64,
                            audio.pos + (span as f64 * place) as u64,
                        )
                    })
                    .collect(),
                None => vec![(0, audio.pos), (ticks, end)],
            },
            constant,
        };
    }

    /// Whether every frame looked at has the bitrate of `first`: those at the
    /// start and, where that is cheap, at some places further on.
    fn is_constant(&mut self, first: &Frame, audio: Place, len: u64) -> Result<bool> {
        let mut places = vec![audio.pos];
        if self.cheap && self.window.io.is_seekable() {
            let span = len - audio.pos;
            places.extend((1..8).map(|i| audio.pos + span * i / 8));
        }
        let mut constant = true;
        let frames = if self.cheap {
            12
        } else {
            32 * 1024 / first.size
        };
        for pos in places {
            self.window.go_to(pos)?;
            for _ in 0..frames {
                let Some(frame) = self.window.sync(None)? else {
                    break;
                };
                constant &= frame.same_format(first) && frame.bitrate == first.bitrate;
                self.window.skip(frame.size as u64)?;
            }
            if !constant {
                break;
            }
        }
        self.go_to(audio)?;
        Ok(constant)
    }

    /// Bytes per frame over the first ones.
    fn average_size(&mut self, audio: Place) -> Result<f64> {
        let (mut bytes, mut frames) = (0usize, 0u32);
        while bytes < Window::KEPT / 2 {
            let Some(frame) = self.window.sync(self.last)? else {
                break;
            };
            bytes += frame.size;
            frames += 1;
            self.window.skip(frame.size as u64)?;
        }
        self.go_to(audio)?;
        Ok(bytes.max(1) as f64 / f64::from(frames.max(1)))
    }

    /// Go to a frame some way before `target`, the count of the time kept.
    fn approach(&mut self, target: u64) -> Result<()> {
        let frame = self.described;
        let goal = target.saturating_sub(LEAD_IN * frame.ticks()) as i64;
        let known = self
            .index
            .partition_point(|entry| entry.part.clock() <= goal);
        let entry = known
            .checked_sub(1)
            .map_or(self.frontier, |last| self.index[last]);
        self.last = None;
        if self.frontier.part.clock() >= goal {
            return self.go_to(entry);
        }
        // Past what has been read. The chart is that of the first part.
        let first = self.index.first().copied().unwrap_or(self.frontier);
        let decoded = (goal + first.part.delay as i64).max(0) as u64;
        if let Some(pos) = self.chart.position(decoded)
            && pos > self.frontier.pos
            && (self.chart.constant || !self.cheap)
            && (self.chart.constant || pos - self.frontier.pos > READ_THROUGH)
        {
            self.window.go_to(pos)?;
            if let Some(found) = self.window.sync(None)?
                && let Some(decoded) = self.chart.decoded(self.window.pos())
            {
                let ticks = found.ticks();
                self.part = first.part;
                self.part.decoded = (decoded + ticks / 2) / ticks * ticks;
                let ideal = self.chart.position(self.part.decoded);
                let as_drawn = ideal.is_some_and(|pos| pos.abs_diff(self.window.pos()) <= 2);
                if as_drawn || !self.cheap {
                    return Ok(());
                }
            }
        }
        self.go_to(self.frontier)
    }
}

impl Scoreable for ElementaryReader<'_> {
    fn score(mut src: ScopedStream<&mut MediaSourceStream<'_>>) -> Result<Score> {
        let mut before: Option<Frame> = None;
        for _ in 0..3 {
            let mut head = [0; Frame::HEADER];
            if src.bytes_available() < head.len() as u64 {
                break;
            }
            match src.read_buf_exact(&mut head) {
                Ok(()) => {}
                Err(e) if e.kind() == ErrorKind::UnexpectedEof => break,
                Err(e) => return Err(Error::IoError(e)),
            }
            if before.is_some() && (head.starts_with(b"TAG") || head.starts_with(b"APETAGE")) {
                break;
            }
            let Some(frame) = Frame::parse(&head) else {
                return Ok(Score::Unsupported);
            };
            if before.is_some_and(|before| !frame.follows(&before)) {
                return Ok(Score::Unsupported);
            }
            let rest = frame.size.saturating_sub(Frame::HEADER) as u64;
            if src.bytes_available() < rest || src.ignore_bytes(rest).is_err() {
                // Cut: it says nothing on its own.
                break;
            }
            before = Some(frame);
        }
        Ok(match before {
            Some(_) => Score::Supported(255),
            None => Score::Unsupported,
        })
    }
}

impl ProbeableFormat<'_> for ElementaryReader<'_> {
    fn try_probe_new(
        io: MediaSourceStream<'_>,
        opts: FormatOptions,
    ) -> Result<Box<dyn FormatReader + '_>> {
        Ok(Box::new(ElementaryReader::try_new(io, opts)?))
    }

    fn probe_data() -> &'static [ProbeFormatData] {
        // Every second byte `Frame::parse` takes.
        static DATA: [ProbeFormatData; 1] = [ProbeFormatData {
            spec: ProbeDataMatchSpec {
                extensions: &["mp3", "mp2", "mp1", "mpa", "aac"],
                mime_types: &["audio/mpeg", "audio/aac", "audio/aacp"],
                markers: &[
                    &[0xff, 0xe2],
                    &[0xff, 0xe3],
                    &[0xff, 0xe4],
                    &[0xff, 0xe5],
                    &[0xff, 0xe6],
                    &[0xff, 0xe7],
                    &[0xff, 0xf0],
                    &[0xff, 0xf1],
                    &[0xff, 0xf2],
                    &[0xff, 0xf3],
                    &[0xff, 0xf4],
                    &[0xff, 0xf5],
                    &[0xff, 0xf6],
                    &[0xff, 0xf7],
                    &[0xff, 0xf8],
                    &[0xff, 0xf9],
                    &[0xff, 0xfa],
                    &[0xff, 0xfb],
                    &[0xff, 0xfc],
                    &[0xff, 0xfd],
                    &[0xff, 0xfe],
                    &[0xff, 0xff],
                ],
            },
            info: FormatInfo {
                format: FORMAT_ID_MP3,
                short_name: "elementary",
                long_name: "MPEG audio or ADTS frames",
            },
        }];
        &DATA
    }
}

impl FormatReader for ElementaryReader<'_> {
    fn format_info(&self) -> &FormatInfo {
        &self.info
    }

    fn media_info(&self) -> &MediaInfo {
        &self.media_info
    }

    fn chapters(&self) -> Option<&ChapterGroup> {
        self.chapters.as_ref()
    }

    fn metadata(&mut self) -> Metadata<'_> {
        self.metadata.metadata()
    }

    fn tracks(&self) -> &[Track] {
        &self.tracks
    }

    /// The next frame. Where the format changes, `ResetRequired` comes first
    /// and the track describes the new one; the clock goes on.
    fn next_packet(&mut self) -> Result<Option<Packet>> {
        let Some(frame) = self.next_frame()? else {
            return Ok(None);
        };
        if !frame.same_format(&self.described) {
            self.describe(&frame);
            return Err(Error::ResetRequired);
        }
        let len = frame.ticks();
        let (start, end) = self.part.trims(len);
        let mut packet = Packet::new(
            0,
            Timestamp::new(self.part.clock()),
            Duration::new(len - start - end),
            &self.window.peek(frame.size)?[..frame.size],
        );
        packet.trim_start = Duration::new(start);
        packet.trim_end = Duration::new(end);
        self.advance(&frame)?;
        Ok(Some(packet))
    }

    /// To the frame that holds the target, or as many before it as its
    /// decoding depends on. Past what has been read, a stream of varying
    /// bitrate that costs a transfer is only entered at about the target.
    fn seek(&mut self, _mode: SeekMode, to: SeekTo) -> Result<SeekedTo> {
        if !self.window.io.is_seekable() {
            return seek_error(SeekErrorKind::Unseekable);
        }
        let required_ts = match to {
            SeekTo::Timestamp { ts, .. } => ts,
            SeekTo::Time { time, .. } => TimeBase::try_from_recip(CLOCK)
                .and_then(|base| base.calc_timestamp(time))
                .ok_or(Error::SeekError(SeekErrorKind::OutOfRange))?,
        };
        let target = required_ts.get().max(0);
        self.approach(target as u64)?;
        // The last frames, with the bytes each adds to the reservoir.
        let mut trail: VecDeque<(Place, Frame)> = VecDeque::new();
        loop {
            let Some(frame) = self.next_frame()? else {
                return seek_error(SeekErrorKind::OutOfRange);
            };
            if trail
                .back()
                .is_some_and(|(_, last)| !frame.same_format(last))
            {
                trail.clear();
            }
            trail.push_back((self.place(), frame));
            if trail.len() > 2 * LEAD_IN as usize {
                trail.pop_front();
            }
            if self.part.clock() + frame.ticks() as i64 > target {
                break;
            }
            self.advance(&frame)?;
        }
        let (_, frame) = trail.back().expect("just pushed");
        // One frame for the overlap, one more where it has a single granule,
        // and before them what they take from the reservoir.
        let (whole, reservoir) = match frame.codec {
            Codec::Layer1 | Codec::Layer2 => (1, 0),
            Codec::Layer3 => (2, 511),
            Codec::Aac => (2, 0),
        };
        let mut from = trail.len().saturating_sub(1 + whole);
        let mut bytes = 0;
        while bytes < reservoir && from > 0 {
            from -= 1;
            bytes += trail[from].1.size - trail[from].1.overhead;
        }
        let (place, _) = trail[from];
        self.go_to(place)?;
        Ok(SeekedTo {
            track_id: 0,
            required_ts,
            actual_ts: Timestamp::new(self.part.clock()),
        })
    }

    fn into_inner<'a>(self: Box<Self>) -> MediaSourceStream<'a>
    where
        Self: 'a,
    {
        self.window.io
    }
}
