//! Matroska and WebM. symphonia's reader finds out what is in the file; the
//! way through the music is our own. After a seek symphonia's takes blocks for
//! seconds later than they are, it can't go back from the end, and it leaves
//! out what the last block says isn't to be heard.

use super::FOLLOWS;
use super::again::{Replayed, be, metadata_of, target};
use std::collections::VecDeque;
use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::sync::Arc;
use symphonia::core::errors::{Error, Result, SeekErrorKind, seek_error, unsupported_error};
use symphonia::core::formats::probe::{ProbeFormatData, ProbeableFormat, Score, Scoreable};
use symphonia::core::formats::{
    FormatInfo, FormatOptions, FormatReader, MediaInfo, SeekMode, SeekTo, SeekedTo, Track,
};
use symphonia::core::io::{MediaSource, MediaSourceStream, ReadBytes, ScopedStream};
use symphonia::core::meta::well_known::METADATA_ID_MATROSKA;
use symphonia::core::meta::{
    Metadata, MetadataBuilder, MetadataInfo, MetadataLog, MetadataRevision, RawTag, StandardTag,
    Tag,
};
use symphonia::core::packet::Packet;
use symphonia::core::units::{Duration, TimeBase, Timestamp};
use symphonia::default::formats::MkvReader;

/// The elements read here.
mod id {
    pub const SEGMENT: u32 = 0x1853_8067;

    pub const SEEK_HEAD: u32 = 0x114d_9b74;
    pub const SEEK: u32 = 0x4dbb;
    pub const SEEK_ID: u32 = 0x53ab;
    pub const SEEK_POSITION: u32 = 0x53ac;

    pub const INFO: u32 = 0x1549_a966;
    pub const TIMESTAMP_SCALE: u32 = 0x2a_d7b1;
    pub const TITLE: u32 = 0x7ba9;

    pub const TRACKS: u32 = 0x1654_ae6b;
    pub const TRACK_ENTRY: u32 = 0xae;
    pub const TRACK_NUMBER: u32 = 0xd7;
    pub const CODEC_DELAY: u32 = 0x56aa;
    pub const DEFAULT_DURATION: u32 = 0x23_e383;
    pub const CONTENT_ENCODINGS: u32 = 0x6d80;
    pub const CONTENT_ENCODING: u32 = 0x6240;
    pub const CONTENT_COMPRESSION: u32 = 0x5034;
    pub const CONTENT_COMP_ALGO: u32 = 0x4254;
    pub const CONTENT_COMP_SETTINGS: u32 = 0x4255;

    pub const CUES: u32 = 0x1c53_bb6b;
    pub const CUE_POINT: u32 = 0xbb;
    pub const CUE_TIME: u32 = 0xb3;
    pub const CUE_TRACK_POSITIONS: u32 = 0xb7;
    pub const CUE_CLUSTER_POSITION: u32 = 0xf1;

    pub const CLUSTER: u32 = 0x1f43_b675;
    pub const TIMESTAMP: u32 = 0xe7;
    pub const SIMPLE_BLOCK: u32 = 0xa3;
    pub const BLOCK_GROUP: u32 = 0xa0;
    pub const BLOCK: u32 = 0xa1;
    pub const BLOCK_DURATION: u32 = 0x9b;
    pub const DISCARD_PADDING: u32 = 0x75a2;
}

/// Ticks of the reader's clock: nanoseconds, in which the file states what
/// isn't to be heard.
const CLOCK: u32 = 1_000_000_000;

/// What is read whole: an index, a group of blocks, pictures.
const MAX_ELEMENT: u64 = 64 * 1024 * 1024;

/// Two clusters are looked for in a file without an index until they are as
/// close as this.
const NEAR: u64 = 256 * 1024;

/// A number of variable length and how long that is. An identifier keeps the
/// bit that tells the length.
fn number(bytes: &[u8], identifier: bool) -> Option<(u64, usize)> {
    let len = bytes.first()?.leading_zeros() as usize + 1;
    let value = be(bytes.get(..len).filter(|bytes| bytes.len() <= 8)?);
    let mark = 1 << (7 * len);
    Some((
        if identifier {
            value
        } else {
            value & (mark - 1)
        },
        len,
    ))
}

/// The elements in `data`, by identifier and content.
struct Elements<'a>(&'a [u8]);

impl<'a> Iterator for Elements<'a> {
    type Item = (u32, &'a [u8]);

    fn next(&mut self) -> Option<Self::Item> {
        let (id, len) = number(self.0, true)?;
        let (size, more) = number(self.0.get(len..)?, false)?;
        let rest = self.0.get(len + more..)?;
        let (content, rest) = rest.split_at_checked(usize::try_from(size).ok()?)?;
        self.0 = rest;
        Some((u32::try_from(id).ok()?, content))
    }
}

/// The content of the element that a path of identifiers leads to.
fn find<'a>(data: &'a [u8], path: &[u32]) -> Option<&'a [u8]> {
    path.iter().try_fold(data, |data, id| {
        Elements(data)
            .find(|(found, _)| found == id)
            .map(|(_, content)| content)
    })
}

/// The frames in a block, given what follows its header.
fn frames(flags: u8, data: &[u8]) -> Option<Vec<&[u8]>> {
    let lacing = (flags >> 1) & 3;
    if lacing == 0 {
        return Some(vec![data]);
    }
    let (&more, mut rest) = data.split_first()?;
    let more = usize::from(more);
    let mut sizes = Vec::with_capacity(more);
    match lacing {
        1 => {
            for _ in 0..more {
                let mut size = 0;
                loop {
                    let (&part, after) = rest.split_first()?;
                    rest = after;
                    size += usize::from(part);
                    if part != 255 {
                        break;
                    }
                }
                sizes.push(size);
            }
        }
        3 => {
            let mut size = 0i64;
            for i in 0..more {
                let (value, len) = number(rest, false)?;
                rest = &rest[len..];
                // The first is a size, the others differences around zero.
                let bias = if i == 0 { 0 } else { (1 << (7 * len - 1)) - 1 };
                size = size.checked_add(value as i64 - bias)?;
                sizes.push(usize::try_from(size).ok()?);
            }
        }
        _ => sizes.resize(more, rest.len() / (more + 1)),
    }
    let mut frames = Vec::with_capacity(more + 1);
    for size in sizes {
        let (frame, after) = rest.split_at_checked(size)?;
        frames.push(frame);
        rest = after;
    }
    frames.push(rest);
    Some(frames)
}

/// What is known of a sound track beyond what symphonia says.
#[derive(Debug, Default)]
struct Stream {
    number: u64,
    /// Nanoseconds before the music starts.
    delay: i64,
    /// Nanoseconds of a frame, if they are all the same.
    frame: Option<i64>,
    /// Bytes every frame starts with, left out of the file.
    common: Vec<u8>,
}

impl Stream {
    fn read(entry: &[u8]) -> Self {
        let value = |id| find(entry, &[id]).map(be);
        let time = |id| value(id).and_then(|n| i64::try_from(n).ok());
        let compression = [
            id::CONTENT_ENCODINGS,
            id::CONTENT_ENCODING,
            id::CONTENT_COMPRESSION,
        ];
        let compression = find(entry, &compression).unwrap_or_default();
        let left_out = find(compression, &[id::CONTENT_COMP_ALGO]).map(be) == Some(3);
        let common = find(compression, &[id::CONTENT_COMP_SETTINGS]).filter(|_| left_out);
        Self {
            number: value(id::TRACK_NUMBER).unwrap_or(0),
            delay: time(id::CODEC_DELAY).unwrap_or(0),
            frame: time(id::DEFAULT_DURATION),
            common: common.unwrap_or_default().to_vec(),
        }
    }
}

/// What comes before the music.
#[derive(Debug, Default)]
struct Head {
    /// Where the positions in the file count from.
    segment: u64,
    /// The first cluster.
    music: u64,
    /// Where the index is, or its content if that comes before the music.
    index: Option<u64>,
    /// Nanoseconds in a unit of the file's clock.
    scale: i64,
    /// Of the whole file. Many have no other.
    title: Option<String>,
    streams: Vec<Stream>,
}

/// A title as symphonia gives those it finds.
fn titled(title: String) -> MetadataRevision {
    let title = Arc::new(title);
    let raw = RawTag::new("TITLE", title.clone());
    let mut named = MetadataBuilder::new(MetadataInfo {
        metadata: METADATA_ID_MATROSKA,
        short_name: "matroska",
        long_name: "Matroska / WebM",
    });
    named.add_tag(Tag::new_std(raw, StandardTag::TrackTitle(title)));
    named.build()
}

/// What comes before the content of an element.
struct Header {
    /// 0 for something that is no element.
    id: u32,
    /// Bytes of the content; a live recording doesn't know them.
    size: Option<u64>,
    raw: [u8; 16],
    len: usize,
}

impl Header {
    /// Read the one that starts here; `None` at the end of the source.
    fn read(io: &mut MediaSourceStream<'_>) -> std::io::Result<Option<Self>> {
        let mut header = Self {
            id: 0,
            size: None,
            raw: [0; 16],
            len: 0,
        };
        let mut number = |identifier: bool| -> std::io::Result<Option<(u64, usize)>> {
            let rest = &mut header.raw[header.len..];
            rest[0] = io.read_byte()?;
            let len = rest[0].leading_zeros() as usize + 1;
            if len > 8 {
                return Ok(None);
            }
            io.read_exact(&mut rest[1..len])?;
            header.len += len;
            Ok(number(rest, identifier))
        };
        let numbers = number(true).and_then(|id| Ok((id, number(false)?)));
        let (id, size) = match numbers {
            Err(e) if e.kind() == ErrorKind::UnexpectedEof => return Ok(None),
            numbers => numbers?,
        };
        if let (Some((id, _)), Some((size, len))) = (id, size) {
            header.id = u32::try_from(id).unwrap_or(0);
            header.size = Some(size).filter(|size| *size != (1 << (7 * len)) - 1);
        }
        Ok(Some(header))
    }
}

impl Head {
    /// Reads up to the first cluster. Also returns what has been read.
    fn read(io: &mut MediaSourceStream<'_>) -> Result<(Self, Vec<u8>)> {
        let mut head = Self {
            scale: 1_000_000,
            ..Self::default()
        };
        let mut read = Vec::new();
        loop {
            let at = io.pos();
            let Some(Header { id, size, raw, len }) = Header::read(io)? else {
                break;
            };
            read.extend(&raw[..len]);
            let content = read.len();
            match id {
                id::CLUSTER => {
                    head.music = at;
                    return Ok((head, read));
                }
                id::SEGMENT => {
                    head.segment = io.pos();
                    continue;
                }
                _ => {}
            }
            let Some(size) = size.filter(|size| *size <= MAX_ELEMENT) else {
                break;
            };
            io.by_ref().take(size).read_to_end(&mut read)?;
            let content = &read[content..];
            match id {
                id::SEEK_HEAD => {
                    let is_index =
                        |seek: &[u8]| find(seek, &[id::SEEK_ID]).map(be) == Some(id::CUES.into());
                    let index = Elements(content)
                        .find(|(id, seek)| *id == id::SEEK && is_index(seek))
                        .and_then(|(_, seek)| find(seek, &[id::SEEK_POSITION]));
                    head.index = index
                        .map(|at| head.segment.saturating_add(be(at)))
                        .or(head.index);
                }
                id::CUES => head.index = Some(at),
                id::INFO => {
                    let scale = find(content, &[id::TIMESTAMP_SCALE]).map(be);
                    head.scale = scale.map_or(head.scale, |n| (n as i64).max(1));
                    head.title = find(content, &[id::TITLE])
                        .and_then(|title| std::str::from_utf8(title).ok())
                        .map(|title| title.trim_end_matches('\0').to_owned())
                        .filter(|title| !title.is_empty());
                }
                id::TRACKS => {
                    head.streams = Elements(content)
                        .filter(|(id, _)| *id == id::TRACK_ENTRY)
                        .map(|(_, entry)| Stream::read(entry))
                        .collect();
                }
                _ => {}
            }
        }
        // symphonia says what is wrong with it.
        Ok((head, read))
    }
}

pub(super) struct MatroskaReader<'s> {
    io: MediaSourceStream<'s>,
    head: Head,
    /// Known clusters: the time in the file's units of a block that is in it,
    /// and where it starts. Rising.
    clusters: Vec<(u64, u64)>,
    /// The time of the cluster being read.
    time: Option<u64>,
    /// Frames of the last block read.
    ready: VecDeque<Packet>,
    info: FormatInfo,
    media_info: MediaInfo,
    tracks: Vec<Track>,
    metadata: MetadataLog,
}

impl<'s> MatroskaReader<'s> {
    fn try_new(mut io: MediaSourceStream<'s>, opts: FormatOptions) -> Result<Self> {
        let (start, seekable) = (io.pos(), io.is_seekable());
        let look_for_end = opts.prebuild_seek_index && seekable;
        if start > 0 && !seekable {
            return unsupported_error("matroska: something before it");
        }
        let (mut head, read) = Head::read(&mut io)?;
        let io = Replayed::stream(io, vec![(start, read)])?;
        let mut reader = MkvReader::try_new(io, opts)?;
        let base = TimeBase::try_from_recip(CLOCK).expect("not zero");
        let mut tracks = reader.tracks().to_vec();
        tracks.retain(|track| {
            let params = track.codec_params.as_ref();
            params.is_some_and(|params| params.audio().is_some())
        });
        // What a player wants to know of are the tracks it can play.
        head.streams
            .retain(|stream| tracks.iter().any(|t| u64::from(t.id) == stream.number));
        for track in &mut tracks {
            track.time_base = Some(base);
            let mut streams = head.streams.iter();
            let stream = streams.find(|s| s.number == u64::from(track.id));
            track.start_ts = Timestamp::new(stream.map_or(0, |stream| -stream.delay));
        }
        let mut media_info = *reader.media_info();
        let mut metadata = metadata_of(&mut reader);
        if let Some(title) = head.title.take() {
            metadata.push(titled(title));
        }
        let mut this = Self {
            info: *reader.format_info(),
            metadata,
            io: Box::new(reader).into_inner(),
            head,
            clusters: Vec::new(),
            time: None,
            ready: VecDeque::new(),
            media_info,
            tracks,
        };
        if seekable {
            this.go_to(this.head.music)?;
        }
        let delay = this.head.streams.first().map_or(0, |stream| stream.delay);
        let mut length = media_info
            .duration
            .and_then(|n| i64::try_from(n.get()).ok()?.checked_mul(this.head.scale))
            .map(|n| n.saturating_sub(delay))
            .filter(|n| *n > 0);
        if length.is_none() && look_for_end {
            length = this.find_end()?;
        }
        media_info.time_base = Some(base);
        media_info.duration = length.map(|n| Duration::new(n as u64));
        this.media_info = media_info;
        Ok(this)
    }

    fn go_to(&mut self, pos: u64) -> Result<()> {
        self.io.seek(SeekFrom::Start(pos))?;
        self.time = None;
        self.ready.clear();
        Ok(())
    }

    fn skip(&mut self, size: u64) -> Result<bool> {
        match self.io.ignore_bytes(size) {
            Err(e) if e.kind() == ErrorKind::UnexpectedEof => Ok(false),
            other => other.map(|()| true).map_err(Error::from),
        }
    }

    /// The content of an element; `None` when the source ends before it does.
    fn content(&mut self, size: u64) -> Result<Option<Vec<u8>>> {
        let mut data = Vec::new();
        let read = self.io.by_ref().take(size).read_to_end(&mut data)?;
        Ok((read as u64 == size).then_some(data))
    }

    /// Read on to a block of a sound track and make its frames ready. False:
    /// there is none left.
    fn read_block(&mut self) -> Result<bool> {
        while self.ready.is_empty() {
            let Some(Header { id, size, .. }) = Header::read(&mut self.io)? else {
                return Ok(false);
            };
            // What is inside a cluster never has the identifier of something
            // outside: one can walk in and out without a look at the sizes,
            // which a live recording doesn't have.
            let whole = match (id, size) {
                (id::CLUSTER, _) => {
                    self.time = None;
                    continue;
                }
                (id::SEGMENT, _) => continue,
                (_, Some(size)) if id != 0 && size <= 1 << 40 => size,
                _ => {
                    if self.next_cluster(u64::MAX)?.is_none() {
                        return Ok(false);
                    }
                    continue;
                }
            };
            let there = match id {
                id::TIMESTAMP => {
                    let content = self.content(whole.min(8))?;
                    self.time = content.as_deref().map(be);
                    content.is_some()
                }
                id::SIMPLE_BLOCK if whole <= MAX_ELEMENT => self.simple_block(whole)?,
                id::BLOCK_GROUP if whole <= MAX_ELEMENT => match self.content(whole)? {
                    Some(group) => {
                        self.block_group(&group);
                        true
                    }
                    None => false,
                },
                _ => self.skip(whole)?,
            };
            if !there {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn simple_block(&mut self, size: u64) -> Result<bool> {
        // Blocks of pictures are large: look at the track first.
        let Some(mut data) = self.content(size.min(8))? else {
            return Ok(false);
        };
        let rest = size - data.len() as u64;
        let track = number(&data, false).map(|(track, _)| track);
        if !self.head.streams.iter().any(|s| Some(s.number) == track) {
            return self.skip(rest);
        }
        let Some(more) = self.content(rest)? else {
            return Ok(false);
        };
        data.extend(more);
        self.take_frames(&data, None, 0);
        Ok(true)
    }

    fn block_group(&mut self, group: &[u8]) {
        let Some(block) = find(group, &[id::BLOCK]) else {
            return;
        };
        let length = find(group, &[id::BLOCK_DURATION])
            .and_then(|n| i64::try_from(be(n)).ok()?.checked_mul(self.head.scale));
        // Signed: a negative one would be for the start.
        let padding = find(group, &[id::DISCARD_PADDING])
            .filter(|n| n.first().is_some_and(|first| first & 0x80 == 0))
            .map_or(0, be);
        self.take_frames(block, length, padding);
    }

    fn take_frames(&mut self, block: &[u8], length: Option<i64>, padding: u64) -> Option<()> {
        let (track, len) = number(block, false)?;
        let stream = self.head.streams.iter().find(|s| s.number == track)?;
        let (&[high, low, flags], data) = block.get(len..)?.split_first_chunk()?;
        let time = self
            .time?
            .checked_add_signed(i16::from_be_bytes([high, low]).into())?;
        let time = (time as i64).checked_mul(self.head.scale)?;
        let time = time.checked_sub(stream.delay)?;
        let frames = frames(flags, data)?;
        let count = frames.len();
        let each = stream.frame.or(length.map(|n| n / count as i64));
        for (i, frame) in frames.into_iter().enumerate() {
            let time = match each {
                Some(each) => Timestamp::new(time.saturating_add(each.saturating_mul(i as i64))),
                None if i == 0 => Timestamp::new(time),
                None => FOLLOWS,
            };
            let data = [stream.common.as_slice(), frame].concat();
            let mut packet =
                Packet::new(track as u32, time, Duration::ZERO, data.into_boxed_slice());
            if i + 1 == count {
                packet.trim_end = Duration::new(padding);
            }
            self.ready.push_back(packet);
        }
        Some(())
    }

    /// Go to the next cluster that starts before `end` and return where it is.
    fn next_cluster(&mut self, end: u64) -> Result<Option<u64>> {
        let mut last = 0u32;
        while self.io.pos() < end.saturating_add(4) {
            match self.io.read_byte() {
                Err(e) if e.kind() == ErrorKind::UnexpectedEof => return Ok(None),
                byte => last = (last << 8) | u32::from(byte?),
            }
            if last == id::CLUSTER {
                let at = self.io.pos() - 4;
                self.go_to(at)?;
                return Ok(Some(at));
            }
        }
        Ok(None)
    }

    /// The time of the cluster that starts here, if it is one.
    fn time_of_cluster(&mut self) -> Result<Option<u64>> {
        let first = Header::read(&mut self.io)?;
        if first.is_none_or(|header| header.id != id::CLUSTER) {
            return Ok(None);
        }
        // The time comes first, or after a checksum.
        for _ in 0..4 {
            let Some(header) = Header::read(&mut self.io)? else {
                break;
            };
            match (header.id, header.size) {
                (id::TIMESTAMP, Some(size @ 0..=8)) => {
                    return Ok(self.content(size)?.as_deref().map(be));
                }
                (_, Some(size @ 0..=1024)) => {
                    self.skip(size)?;
                }
                _ => break,
            }
        }
        Ok(None)
    }

    /// Where the cluster of a time starts, or one some way before it.
    fn cluster_at(&mut self, time: u64) -> Result<u64> {
        if let Some(at) = self.head.index.take() {
            self.go_to(at)?;
            if let Some(header) = Header::read(&mut self.io)?
                && header.id == id::CUES
                && let Some(size @ 0..=MAX_ELEMENT) = header.size
                && let Some(index) = self.content(size)?
            {
                self.clusters = Elements(&index)
                    .filter(|(id, _)| *id == id::CUE_POINT)
                    .filter_map(|(_, point)| {
                        let time = find(point, &[id::CUE_TIME])?;
                        let place = [id::CUE_TRACK_POSITIONS, id::CUE_CLUSTER_POSITION];
                        let place = be(find(point, &place)?);
                        Some((be(time), self.head.segment.saturating_add(place)))
                    })
                    .collect();
                self.clusters.sort_unstable();
            }
        }
        let known = self.clusters.partition_point(|(start, _)| *start <= time);
        let mut near = match known.checked_sub(1) {
            Some(last) => self.clusters[last].1,
            None => self.head.music,
        };
        if !self.clusters.is_empty() {
            return Ok(near);
        }
        // No index: halve the file until the place is found.
        let mut far = self.io.byte_len().unwrap_or(near);
        while far.saturating_sub(near) > NEAR {
            let middle = near + (far - near) / 2;
            self.go_to(middle)?;
            let mut found = None;
            while let Some(at) = self.next_cluster(far)? {
                if let Some(start) = self.time_of_cluster()? {
                    found = Some((at, start));
                    break;
                }
            }
            match found {
                Some((at, start)) if start <= time => near = at,
                _ => far = middle,
            }
        }
        Ok(near)
    }

    /// When the last block ends, by what the one before it takes.
    fn find_end(&mut self) -> Result<Option<i64>> {
        let start = self.cluster_at(u64::MAX)?;
        self.go_to(start)?;
        let mut last: [Option<i64>; 2] = [None; 2];
        while self.read_block()? {
            last = [last[1], self.ready.drain(..).next().map(|p| p.pts.get())];
        }
        self.go_to(self.head.music)?;
        Ok(match last {
            [Some(before), Some(last)] => Some(last.saturating_add(last.saturating_sub(before))),
            [_, last] => last,
        })
    }
}

impl Scoreable for MatroskaReader<'_> {
    fn score(src: ScopedStream<&mut MediaSourceStream<'_>>) -> Result<Score> {
        MkvReader::score(src)
    }
}

impl ProbeableFormat<'_> for MatroskaReader<'_> {
    fn try_probe_new(
        io: MediaSourceStream<'_>,
        opts: FormatOptions,
    ) -> Result<Box<dyn FormatReader + '_>> {
        Ok(Box::new(MatroskaReader::try_new(io, opts)?))
    }

    fn probe_data() -> &'static [ProbeFormatData] {
        MkvReader::probe_data()
    }
}

impl FormatReader for MatroskaReader<'_> {
    fn format_info(&self) -> &FormatInfo {
        &self.info
    }

    fn media_info(&self) -> &MediaInfo {
        &self.media_info
    }

    fn metadata(&mut self) -> Metadata<'_> {
        self.metadata.metadata()
    }

    fn tracks(&self) -> &[Track] {
        &self.tracks
    }

    fn next_packet(&mut self) -> Result<Option<Packet>> {
        self.read_block()?;
        Ok(self.ready.pop_front())
    }

    /// To the block that holds the target.
    fn seek(&mut self, _mode: SeekMode, to: SeekTo) -> Result<SeekedTo> {
        if !self.io.is_seekable() {
            return seek_error(SeekErrorKind::Unseekable);
        }
        let (ts, track_id) = target(to, &self.tracks)?;
        let stream = self
            .head
            .streams
            .iter()
            .find(|stream| stream.number == u64::from(track_id))
            .ok_or(Error::SeekError(SeekErrorKind::InvalidTrack))?;
        let time = (ts.get().saturating_add(stream.delay)).max(0) / self.head.scale;
        let start = self.cluster_at(time as u64)?;
        self.go_to(start)?;
        // Two blocks at a time: the target is in the one before the first
        // that starts after it.
        let mut held = VecDeque::new();
        while self.read_block()? {
            let Some(first) = self.ready.iter().find(|p| p.track_id == track_id) else {
                self.ready.clear();
                continue;
            };
            if first.pts > ts {
                break;
            }
            held = std::mem::take(&mut self.ready);
        }
        held.append(&mut self.ready);
        self.ready = held;
        match self.ready.iter().find(|packet| packet.track_id == track_id) {
            Some(packet) => Ok(SeekedTo {
                track_id,
                required_ts: ts,
                actual_ts: packet.pts,
            }),
            None => seek_error(SeekErrorKind::OutOfRange),
        }
    }

    fn into_inner<'a>(self: Box<Self>) -> MediaSourceStream<'a>
    where
        Self: 'a,
    {
        self.io
    }
}
