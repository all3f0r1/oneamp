//! MP4 files with the part of each track that is to be heard: an AAC encoder
//! starts with a thousand samples or two that aren't the music and fills up the
//! last packet, and says so in an edit list or, in files made by iTunes, in a
//! tag. symphonia's reader looks at neither.
//!
//! It also refuses to seek to where a track of another kind (chapters,
//! pictures) has ended.

use super::again::{Again, Parts, Replayed, be, target};
use std::io::{Read, Seek, SeekFrom};
use symphonia::core::codecs::CodecParameters;
use symphonia::core::codecs::audio::well_known::{CODEC_ID_AAC, CODEC_ID_OPUS};
use symphonia::core::errors::Result;
use symphonia::core::formats::probe::{ProbeFormatData, ProbeableFormat, Score, Scoreable};
use symphonia::core::formats::{
    FormatInfo, FormatOptions, FormatReader, MediaInfo, SeekMode, SeekTo, SeekedTo, Track,
};
use symphonia::core::io::{MediaSource, MediaSourceStream, ReadBytes, ScopedStream, SeekBuffered};
use symphonia::core::meta::Metadata;
use symphonia::core::packet::Packet;
use symphonia::core::units::{Duration, Timestamp};
use symphonia::default::formats::IsoMp4Reader;

/// The index of a day of music is a tenth of this.
const MAX_MOOV: u64 = 64 * 1024 * 1024;

/// The longest that playback waits for the length of a file.
const PATIENCE: std::time::Duration = std::time::Duration::from_secs(1);

/// The boxes in `data`, by type and content.
struct Boxes<'a>(&'a [u8]);

impl<'a> Iterator for Boxes<'a> {
    type Item = (&'a [u8], &'a [u8]);

    fn next(&mut self) -> Option<Self::Item> {
        let (size, kind) = (be(self.0.get(..4)?), self.0.get(4..8)?);
        let (start, end) = match size {
            0 => (8, self.0.len()),
            1 => (16, usize::try_from(be(self.0.get(8..16)?)).ok()?),
            size => (8, size as usize),
        };
        let content = self.0.get(start..end)?;
        self.0 = &self.0[end..];
        Some((kind, content))
    }
}

/// The content of the box that a path of types leads to.
fn find<'a>(data: &'a [u8], path: &[&[u8; 4]]) -> Option<&'a [u8]> {
    path.iter().try_fold(data, |data, kind| {
        Boxes(data)
            .find(|(k, _)| k == *kind)
            .map(|(_, content)| content)
    })
}

/// The time scale in a `mvhd` or `mdhd` box.
fn timescale(header: &[u8]) -> Option<u64> {
    let at = if *header.first()? == 1 { 20 } else { 12 };
    Some(be(header.get(at..at + 4)?)).filter(|scale| *scale > 0)
}

/// What is heard of a track, in its own time scale.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Heard {
    from: u64,
    /// `None`: to the end.
    to: Option<u64>,
}

/// The samples an iTunes tag says are music: `total` are in the track.
fn from_tag(moov: &[u8], total: u64) -> Option<Heard> {
    // The content of `meta` starts with a version.
    let meta = find(moov, &[b"udta", b"meta"])?;
    let items = find(meta.get(4..)?, &[b"ilst"]).or_else(|| find(meta, &[b"ilst"]))?;
    let text = Boxes(items)
        .filter(|(kind, _)| kind == b"----")
        .find(|(_, item)| {
            find(item, &[b"name"]).is_some_and(|name| name.get(4..) == Some(b"iTunSMPB"))
        })
        .and_then(|(_, item)| find(item, &[b"data"])?.get(8..))?;
    let numbers: Vec<u64> = std::str::from_utf8(text)
        .ok()?
        .split_ascii_whitespace()
        .map_while(|word| u64::from_str_radix(word, 16).ok())
        .collect();
    let &[_, before, after, heard, ..] = numbers.as_slice() else {
        return None;
    };
    let stated = before.checked_add(heard)?.checked_add(after)?;
    // HE-AAC is counted at the rate it plays at, twice that of the track.
    let halves = match total {
        0 => 1,
        _ if stated.abs_diff(total) <= 2048 => 1,
        _ if stated.abs_diff(2 * total) <= 4096 => 2,
        _ => return None,
    };
    (heard > 0).then_some(Heard {
        from: before / halves,
        to: Some((before + heard) / halves),
    })
}

/// The samples the edit list of a track keeps: from where its first edit
/// starts to where its last one ends.
fn from_edits(trak: &[u8], scale: u64, movie_scale: u64, total: u64) -> Option<Heard> {
    let list = find(trak, &[b"edts", b"elst"])?;
    let wide = *list.first()? == 1;
    let count = be(list.get(4..8)?) as usize;
    let (word, entry) = if wide { (8, 20) } else { (4, 12) };
    let edits: Vec<(u64, u64)> = list
        .get(8..)?
        .chunks_exact(entry)
        .take(count)
        .filter_map(|edit| {
            let start = be(&edit[word..2 * word]);
            // -1: nothing is played for that time.
            let empty = start >> (8 * word - 1) == 1;
            (!empty).then_some((start, be(&edit[..word])))
        })
        .collect();
    let (&(from, _), &(last, length)) = (edits.first()?, edits.last()?);
    // The length is in the time scale of the movie, often much coarser than
    // the samples: close to the end is the end.
    let coarse = scale.div_ceil(movie_scale);
    let to = u128::from(length) * u128::from(scale);
    let to = last.checked_add(u64::try_from(to.div_ceil(u128::from(movie_scale))).ok()?)?;
    let whole = length == 0 || (total > 0 && to.saturating_add(coarse) >= total);
    Some(Heard {
        from,
        to: match total {
            _ if !whole => Some(to),
            0 => None,
            total => Some(total),
        },
    })
}

/// The identification header of an Opus stream, from its box: there the
/// numbers are big endian.
fn opus_head(trak: &[u8]) -> Option<Box<[u8]>> {
    let entries = find(trak, &[b"mdia", b"minf", b"stbl", b"stsd"])?.get(8..)?;
    let entry = find(entries, &[b"Opus"])?;
    // After the fields every audio entry has.
    let config = find(entry.get(28..)?, &[b"dOps"])?;
    let swap = |at: std::ops::Range<usize>| config.get(at).map(|b| b.iter().rev().copied());
    let mut head = b"OpusHead\x01".to_vec();
    head.push(*config.get(1)?);
    head.extend(swap(2..4)?);
    head.extend(swap(4..8)?);
    head.extend(swap(8..10)?);
    head.extend(config.get(10..)?);
    Some(head.into())
}

/// What is known of a sound track beyond what symphonia says.
#[derive(Debug)]
struct Extra {
    id: u32,
    heard: Heard,
    /// Ticks of all its packets, none in a fragmented file.
    total: u64,
    /// Ticks of most packets.
    step: u64,
    /// All of its packets decode to as much.
    even: bool,
    opus_head: Option<Box<[u8]>>,
}

impl Extra {
    fn read(moov: &[u8], trak: &[u8]) -> Option<Self> {
        let header = find(trak, &[b"tkhd"])?;
        let at = if *header.first()? == 1 { 20 } else { 12 };
        let id = be(header.get(at..at + 4)?) as u32;
        let movie_scale = find(moov, &[b"mvhd"]).and_then(timescale);
        let scale = find(trak, &[b"mdia", b"mdhd"]).and_then(timescale);
        let times = find(trak, &[b"mdia", b"minf", b"stbl", b"stts"])?.get(8..)?;
        let runs = || {
            times
                .as_chunks::<8>()
                .0
                .iter()
                .map(|run| (be(&run[..4]), be(&run[4..])))
        };
        let total = runs().fold(0, |total: u64, (n, ticks)| total.saturating_add(n * ticks));
        Some(Self {
            id,
            heard: from_tag(moov, total)
                .or_else(|| from_edits(trak, scale?, movie_scale?, total))
                .filter(|heard| heard.to.is_none_or(|to| to > heard.from))
                .unwrap_or(Heard {
                    from: 0,
                    to: (total > 0).then_some(total),
                }),
            total,
            step: runs().max().map_or(0, |(_, ticks)| ticks),
            even: false,
            opus_head: opus_head(trak),
        })
    }

    /// The ticks of a packet: those that come before what is to be heard,
    /// that, and those after it.
    fn cut(&mut self, at: u64, stated: u64) -> (u64, u64, u64) {
        // Many writers count only what is heard of the last packet.
        let last = match self.total {
            0 => self.even,
            total => at + stated >= total,
        };
        if self.total == 0 {
            self.step = self.step.max(stated);
        }
        let whole = last && stated > 1;
        let len = if whole { stated.max(self.step) } else { stated };
        let start = self.heard.from.saturating_sub(at).min(len);
        let to = (at + stated).min(self.heard.to.unwrap_or(u64::MAX));
        let end = (at + len).saturating_sub(to).min(len - start);
        (start, len - start - end, end)
    }
}

/// Hide the tracks that aren't sound. symphonia needs to know them all in a
/// fragmented file.
fn keep_sound(moov: &mut [u8]) {
    let is_sound = |trak: &[u8]| {
        find(trak, &[b"mdia", b"hdlr"]).and_then(|hdlr| hdlr.get(8..12)) == Some(b"soun")
    };
    let has_sound = Boxes(moov).any(|(kind, trak)| kind == b"trak" && is_sound(trak));
    if !has_sound || find(moov, &[b"mvex"]).is_some() {
        return;
    }
    let end_of = |content: &[u8]| content.as_ptr_range().end as usize - moov.as_ptr() as usize;
    let mut start = 0;
    let mut hidden = Vec::new();
    for (kind, content) in Boxes(moov) {
        if kind == b"trak" && !is_sound(content) {
            hidden.push(start + 4..start + 8);
        }
        start = end_of(content);
    }
    for kind in hidden {
        moov[kind].copy_from_slice(b"free");
    }
}

/// Reads up to the end of the `moov` box, or to where it can't be reached
/// without losing the music. `io` is at the start of the first box. Returns
/// what has been read and where the `moov` content is in it.
fn read_moov(
    io: &mut MediaSourceStream<'_>,
) -> std::io::Result<(Parts, Option<std::ops::Range<usize>>)> {
    let mut parts: Parts = vec![(io.pos(), Vec::new())];
    loop {
        let (_, part) = parts.last_mut().expect("never empty");
        let at = part.len();
        let mut take = |len: u64, part: &mut Vec<u8>| -> std::io::Result<bool> {
            let read = io.by_ref().take(len).read_to_end(part)?;
            Ok(read as u64 == len)
        };
        if !take(8, part)? {
            return Ok((parts, None));
        }
        let mut size = be(&part[at..at + 4]);
        let mut header = 8;
        if size == 1 {
            if !take(8, part)? {
                return Ok((parts, None));
            }
            size = be(&part[at + 8..]);
            header = 16;
        }
        let kind: [u8; 4] = part[at + 4..at + 8].try_into().expect("4 bytes");
        let Some(content) = size.checked_sub(header) else {
            return Ok((parts, None));
        };
        if &kind == b"moov" {
            if content > MAX_MOOV || !take(content, part)? {
                return Ok((parts, None));
            }
            let end = part.len();
            return Ok((parts, Some(at + header as usize..end)));
        }
        if content <= 4096 {
            if !take(content, part)? {
                return Ok((parts, None));
            }
        } else if io.is_seekable() {
            let next = io.pos() + content;
            if io.byte_len().is_some_and(|len| next >= len) {
                return Ok((parts, None));
            }
            io.seek(SeekFrom::Start(next))?;
            parts.push((next, Vec::new()));
        } else {
            return Ok((parts, None));
        }
    }
}

pub(super) struct Mp4Reader<'s> {
    inner: Again<IsoMp4Reader<'s>>,
    extras: Vec<Extra>,
}

impl<'s> Mp4Reader<'s> {
    fn try_new(mut io: MediaSourceStream<'s>, opts: FormatOptions) -> Result<Self> {
        let look_for_end = opts.prebuild_seek_index && io.is_seekable();
        // The size comes before the type, which is what the probe looks for.
        io.seek_buffered_rel(-4);
        let mut extras = Vec::new();
        // What is replayed must be where the file says it is.
        if io.pos() == 0 || io.is_seekable() {
            let (mut parts, moov) = read_moov(&mut io)?;
            if let (Some(range), Some((_, part))) = (moov, parts.last_mut()) {
                let moov = &mut part[range];
                keep_sound(moov);
                extras.extend(
                    Boxes(moov)
                        .filter(|(kind, _)| kind == b"trak")
                        .filter_map(|(_, trak)| Extra::read(moov, trak)),
                );
            }
            io = Replayed::stream(io, parts)?;
        }
        io.ignore_bytes(4)?;
        let mut reader = Self {
            inner: Again::new(io, opts)?,
            extras,
        };
        for i in 0..reader.inner.tracks.len() {
            reader.describe(i, look_for_end);
        }
        if let [track] = reader.inner.tracks.as_slice() {
            reader.inner.media_info = MediaInfo::from_track(track);
        }
        Ok(reader)
    }

    /// What is heard of a track, in the place of what is in the file.
    fn describe(&mut self, index: usize, look_for_end: bool) {
        let id = self.inner.tracks[index].id;
        let stated = self.inner.tracks[index].duration.map(|length| length.get());
        let mut end = stated.filter(|end| *end > 0);
        if end.is_none() && look_for_end {
            end = self.find_end(id);
        }
        let track = &mut self.inner.tracks[index];
        let mut from = 0;
        if let Some(extra) = self.extras.iter_mut().find(|extra| extra.id == id) {
            if let Some(CodecParameters::Audio(params)) = &mut track.codec_params {
                extra.even = params.codec == CODEC_ID_AAC;
                if params.codec == CODEC_ID_OPUS
                    && let Some(head) = &extra.opus_head
                {
                    params.with_extra_data(head.clone());
                }
            }
            from = extra.heard.from;
            end = extra.heard.to.or(end);
        }
        let length = end.map(|end| end.saturating_sub(from));
        track.start_ts = Timestamp::new(-(from as i64));
        track.duration = length.map(Duration::new);
        track.num_frames = track.num_frames.and(length);
    }

    /// The end of a fragmented file that states no length: where there is
    /// nothing more to seek to. Only the first attempt reads the file.
    fn find_end(&mut self, track_id: u32) -> Option<u64> {
        let mut reaches = |ts: u64| {
            let ts = Timestamp::new(ts as i64);
            let to = SeekTo::Timestamp { ts, track_id };
            self.inner.seek(SeekMode::Accurate, to).is_ok()
        };
        let started = std::time::Instant::now();
        let (mut inside, mut outside) = (0, 1 << 48);
        if reaches(outside) || !reaches(inside) {
            return None;
        }
        while outside - inside > 1 {
            if started.elapsed() > PATIENCE {
                let _ = reaches(0);
                return None;
            }
            let middle = inside + (outside - inside) / 2;
            if reaches(middle) {
                inside = middle;
            } else {
                outside = middle;
            }
        }
        let _ = reaches(0);
        Some(outside)
    }
}

impl Scoreable for Mp4Reader<'_> {
    fn score(src: ScopedStream<&mut MediaSourceStream<'_>>) -> Result<Score> {
        IsoMp4Reader::score(src)
    }
}

impl ProbeableFormat<'_> for Mp4Reader<'_> {
    fn try_probe_new(
        io: MediaSourceStream<'_>,
        opts: FormatOptions,
    ) -> Result<Box<dyn FormatReader + '_>> {
        Ok(Box::new(Mp4Reader::try_new(io, opts)?))
    }

    fn probe_data() -> &'static [ProbeFormatData] {
        IsoMp4Reader::probe_data()
    }
}

impl FormatReader for Mp4Reader<'_> {
    fn format_info(&self) -> &FormatInfo {
        self.inner.format_info()
    }

    fn media_info(&self) -> &MediaInfo {
        self.inner.media_info()
    }

    fn metadata(&mut self) -> Metadata<'_> {
        self.inner.metadata()
    }

    fn tracks(&self) -> &[Track] {
        self.inner.tracks()
    }

    /// The clock starts at the first sample heard, and the packets say how
    /// much of them isn't.
    fn next_packet(&mut self) -> Result<Option<Packet>> {
        let Some(mut packet) = self.inner.next_packet()? else {
            return Ok(None);
        };
        if let Some(extra) = self.extras.iter_mut().find(|e| e.id == packet.track_id) {
            let at = packet.pts.get();
            let (start, heard, end) = extra.cut(at as u64, packet.dur.get());
            packet.pts = Timestamp::new(at - extra.heard.from as i64);
            packet.dts = packet.pts;
            packet.dur = Duration::new(heard);
            packet.trim_start = Duration::new(start);
            packet.trim_end = Duration::new(end);
        }
        Ok(Some(packet))
    }

    fn seek(&mut self, mode: SeekMode, to: SeekTo) -> Result<SeekedTo> {
        let (ts, track_id) = target(to, self.tracks())?;
        let extra = self.extras.iter().find(|extra| extra.id == track_id);
        let start = extra.map_or(0, |extra| extra.heard.from as i64);
        let to = SeekTo::Timestamp {
            ts: Timestamp::new(ts.get().saturating_add(start).max(0)),
            track_id,
        };
        let reached = self.inner.seek(mode, to)?;
        Ok(SeekedTo {
            track_id,
            required_ts: ts,
            actual_ts: Timestamp::new(reached.actual_ts.get() - start),
        })
    }

    fn into_inner<'a>(self: Box<Self>) -> MediaSourceStream<'a>
    where
        Self: 'a,
    {
        Box::new(self.inner).into_inner()
    }
}
