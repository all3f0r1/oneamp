//! What the readers built on symphonia's share.

use std::collections::VecDeque;
use std::io::{ErrorKind, Read, Seek, SeekFrom};
use symphonia::core::codecs::audio::well_known::{CODEC_ID_ADPCM_IMA_WAV, CODEC_ID_ADPCM_MS};
use symphonia::core::errors::{Error, Result, SeekErrorKind, seek_error};
use symphonia::core::formats::probe::{ProbeFormatData, ProbeableFormat, Score, Scoreable};
use symphonia::core::formats::{
    FormatInfo, FormatOptions, FormatReader, MediaInfo, SeekMode, SeekTo, SeekedTo, Track,
};
use symphonia::core::io::{MediaSource, MediaSourceStream, ReadBytes, ScopedStream};
use symphonia::core::meta::{Metadata, MetadataLog};
use symphonia::core::packet::Packet;
use symphonia::core::units::{Duration, Timestamp};
use symphonia::default::formats::{CafReader, FlacReader, IsoMp4Reader, WavReader};

pub(super) fn be(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0, |n, b| (n << 8) | u64::from(*b))
}

/// Takes the metadata out of a reader.
pub(super) fn metadata_of(reader: &mut dyn FormatReader) -> MetadataLog {
    let mut log = MetadataLog::default();
    let mut found = reader.metadata();
    while let Some(revision) = found.pop() {
        log.push(revision);
    }
    if let Some(revision) = found.current() {
        log.push(revision.clone());
    }
    log
}

/// Parts of a source by position, rising.
pub(super) type Parts = Vec<(u64, Vec<u8>)>;

/// A source of which some parts have been read already: they aren't read
/// twice.
pub(super) struct Replayed<'s> {
    inner: MediaSourceStream<'s>,
    parts: Parts,
    pos: u64,
}

impl<'s> Replayed<'s> {
    /// A stream at the start of the first part.
    pub(super) fn stream(
        inner: MediaSourceStream<'s>,
        parts: Parts,
    ) -> Result<MediaSourceStream<'s>> {
        let start = parts.first().map_or(0, |(start, _)| *start);
        let seekable = inner.is_seekable();
        let replayed = Self {
            inner,
            parts,
            pos: 0,
        };
        let mut io = MediaSourceStream::new(Box::new(replayed), Default::default());
        if start > 0 {
            if seekable {
                io.seek(SeekFrom::Start(start))?;
            } else {
                return Err(Error::SeekError(SeekErrorKind::Unseekable));
            }
        }
        Ok(io)
    }
}

impl Read for Replayed<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let next = self
            .parts
            .iter()
            .find(|(start, part)| self.pos < start + part.len() as u64);
        let read = match next {
            Some((start, part)) if *start <= self.pos => {
                (&part[(self.pos - start) as usize..]).read(buf)?
            }
            _ => {
                let room = next.map_or(u64::MAX, |(start, _)| start - self.pos);
                let len = buf.len().min(usize::try_from(room).unwrap_or(usize::MAX));
                if self.inner.pos() != self.pos {
                    self.inner.seek(SeekFrom::Start(self.pos))?;
                }
                self.inner.read(&mut buf[..len])?
            }
        };
        self.pos += read as u64;
        Ok(read)
    }
}

impl Seek for Replayed<'_> {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        let pos = match to {
            SeekFrom::Start(pos) => Some(pos),
            SeekFrom::Current(by) => self.pos.checked_add_signed(by),
            SeekFrom::End(by) => self
                .inner
                .byte_len()
                .and_then(|len| len.checked_add_signed(by)),
        };
        self.pos = pos.ok_or(ErrorKind::InvalidInput)?;
        Ok(self.pos)
    }
}

impl MediaSource for Replayed<'_> {
    fn is_seekable(&self) -> bool {
        self.inner.is_seekable()
    }

    fn byte_len(&self) -> Option<u64> {
        self.inner.byte_len()
    }
}

/// The place a seek asks for, on the clock of its track.
pub(super) fn target(to: SeekTo, tracks: &[Track]) -> Result<(Timestamp, u32)> {
    match to {
        SeekTo::Timestamp { ts, track_id } => Ok((ts, track_id)),
        SeekTo::Time { time, track_id } => {
            let track = tracks
                .iter()
                .find(|track| track_id.is_none_or(|id| id == track.id))
                .ok_or(Error::SeekError(SeekErrorKind::InvalidTrack))?;
            let ts = track.time_base.and_then(|base| base.calc_timestamp(time));
            let ts = ts.ok_or(Error::SeekError(SeekErrorKind::OutOfRange))?;
            Ok((ts, track.id))
        }
    }
}

/// How one of symphonia's readers is made.
pub(super) trait Open<'s>: FormatReader + Sized {
    /// Bytes it goes back from the marker the probe looks for.
    const LEAD: u64;
    /// Whether it can take what comes after the packet it goes back to for a
    /// part of it.
    const SWALLOWS: bool = false;

    fn open(io: MediaSourceStream<'s>, opts: FormatOptions) -> Result<Self>;

    fn go_to(&mut self, mode: SeekMode, ts: Timestamp, track_id: u32) -> Result<SeekedTo> {
        self.seek(mode, SeekTo::Timestamp { ts, track_id })
    }

    /// Whether it can go anywhere else than to the start.
    fn finds(&self) -> bool {
        true
    }
}

impl<'s> Open<'s> for IsoMp4Reader<'s> {
    const LEAD: u64 = 4;

    fn open(io: MediaSourceStream<'s>, opts: FormatOptions) -> Result<Self> {
        Self::try_new(io, opts)
    }
}

impl<'s> Open<'s> for CafReader<'s> {
    const LEAD: u64 = 0;

    fn open(io: MediaSourceStream<'s>, opts: FormatOptions) -> Result<Self> {
        Self::try_new(io, opts)
    }

    /// Going forward, the reader stops short by as many packets as it has
    /// read: from the first one that is none.
    fn go_to(&mut self, mode: SeekMode, ts: Timestamp, track_id: u32) -> Result<SeekedTo> {
        let start = self.tracks().first().map(|track| track.start_ts);
        if let Some(ts) = start {
            self.seek(mode, SeekTo::Timestamp { ts, track_id })?;
        }
        self.seek(mode, SeekTo::Timestamp { ts, track_id })
    }
}

impl<'s> Open<'s> for FlacReader<'s> {
    const LEAD: u64 = 0;
    // It looks for a packet later than the last one it read. In small files it
    // doesn't forget that one.
    const SWALLOWS: bool = true;

    fn open(io: MediaSourceStream<'s>, opts: FormatOptions) -> Result<Self> {
        Self::try_new(io, opts)
    }
}

impl<'s> Open<'s> for WavReader<'s> {
    const LEAD: u64 = 0;

    fn open(io: MediaSourceStream<'s>, opts: FormatOptions) -> Result<Self> {
        Self::try_new(io, opts)
    }

    /// It takes the number of a sample for that of a block.
    fn finds(&self) -> bool {
        let params = self.tracks().first().and_then(|t| t.codec_params.as_ref());
        let codec = params.and_then(|params| params.audio()).map(|p| p.codec);
        !matches!(codec, Some(CODEC_ID_ADPCM_IMA_WAV | CODEC_ID_ADPCM_MS))
    }
}

/// One of symphonia's readers that doesn't always go where it should: it is
/// opened again when it fails to, as they do once the last packet is read.
pub(super) struct Again<R> {
    /// None when it could not be.
    reader: Option<R>,
    /// It gave no packet, for whatever reason.
    spent: bool,
    /// Read already, to see where a seek went.
    next: VecDeque<Packet>,
    /// Where the marker is.
    start: u64,
    info: FormatInfo,
    pub(super) media_info: MediaInfo,
    pub(super) tracks: Vec<Track>,
    metadata: MetadataLog,
}

impl<'s, R: Open<'s> + 's> Again<R> {
    pub(super) fn new(io: MediaSourceStream<'s>, opts: FormatOptions) -> Result<Self> {
        let start = io.pos();
        let mut reader = R::open(io, opts)?;
        Ok(Self {
            info: *reader.format_info(),
            media_info: *reader.media_info(),
            tracks: reader.tracks().to_vec(),
            metadata: metadata_of(&mut reader),
            reader: Some(reader),
            spent: false,
            next: VecDeque::new(),
            start,
        })
    }

    fn read(&mut self) -> Result<Option<Packet>> {
        let Some(reader) = &mut self.reader else {
            return Ok(None);
        };
        let packet = reader.next_packet();
        self.spent |= !matches!(packet, Ok(Some(_)));
        packet
    }

    fn go_to(&mut self, mode: SeekMode, ts: Timestamp, track_id: u32) -> Result<SeekedTo> {
        const GONE: Error = Error::SeekError(SeekErrorKind::Unseekable);
        self.next.clear();
        let reader = self.reader.as_mut().ok_or(GONE)?;
        let finds = reader.finds();
        let start = if finds { ts } else { Timestamp::new(0) };
        let reached = reader.go_to(mode, start, track_id);
        self.spent = reached.is_err();
        if finds {
            return reached;
        }
        while let Some(packet) = self.read()? {
            let actual_ts = packet.pts;
            if actual_ts.saturating_add(packet.dur) > ts {
                self.next.push_back(packet);
                return Ok(SeekedTo {
                    track_id,
                    required_ts: ts,
                    actual_ts,
                });
            }
        }
        seek_error(SeekErrorKind::OutOfRange)
    }

    /// Whether the packets from there on follow one another.
    fn is_whole(&mut self, reached: &SeekedTo) -> bool {
        let mut at = reached.actual_ts;
        for _ in 0..2 {
            let Ok(Some(packet)) = self.read() else {
                let length = self.tracks.first().and_then(|track| track.num_frames);
                return length.is_none_or(|length| at.get() as u64 >= length);
            };
            let follows = packet.pts == at;
            at = packet.pts.saturating_add(packet.dur);
            self.next.push_back(packet);
            if !follows {
                return false;
            }
        }
        true
    }

    fn open_again(&mut self) -> Result<()> {
        let gone = Error::SeekError(SeekErrorKind::Unseekable);
        let mut io = Box::new(self.reader.take().ok_or(gone)?).into_inner();
        io.seek(SeekFrom::Start(self.start - R::LEAD))?;
        io.ignore_bytes(R::LEAD)?;
        self.reader = Some(R::open(io, FormatOptions::default())?);
        self.spent = false;
        Ok(())
    }
}

impl<'s, R: Open<'s> + 's> FormatReader for Again<R> {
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
        let packet = match self.next.pop_front() {
            None => self.read()?,
            packet => packet,
        };
        let Some(mut packet) = packet else {
            return Ok(None);
        };
        // The packets don't say what an encoder added at the end.
        let track = self.tracks.iter().find(|t| t.id == packet.track_id);
        if let Some(track) = track.filter(|track| track.padding.is_some())
            && let Some(frames) = track.num_frames
            && packet.trim_end == Duration::ZERO
        {
            let end = packet.pts.get().saturating_add_unsigned(packet.dur.get());
            let over = end.saturating_sub_unsigned(frames).max(0) as u64;
            packet.trim_end = Duration::new(over.min(packet.dur.get()));
            packet.dur = Duration::new(packet.dur.get() - packet.trim_end.get());
        }
        Ok(Some(packet))
    }

    fn seek(&mut self, mode: SeekMode, to: SeekTo) -> Result<SeekedTo> {
        let (ts, track_id) = target(to, &self.tracks)?;
        if !self.spent {
            match self.go_to(mode, ts, track_id) {
                Ok(reached) if !R::SWALLOWS || self.is_whole(&reached) => return Ok(reached),
                Ok(_) | Err(Error::DecodeError(_)) => {}
                error => return error,
            }
        }
        self.open_again()?;
        self.go_to(mode, ts, track_id)
    }

    fn into_inner<'a>(self: Box<Self>) -> MediaSourceStream<'a>
    where
        Self: 'a,
    {
        match self.reader {
            Some(reader) => Box::new(reader).into_inner(),
            None => MediaSourceStream::new(
                Box::new(std::io::Cursor::new(Vec::new())),
                Default::default(),
            ),
        }
    }
}

macro_rules! probeable {
    ($reader:ident) => {
        impl Scoreable for Again<$reader<'_>> {
            fn score(src: ScopedStream<&mut MediaSourceStream<'_>>) -> Result<Score> {
                $reader::score(src)
            }
        }

        impl ProbeableFormat<'_> for Again<$reader<'_>> {
            fn try_probe_new(
                io: MediaSourceStream<'_>,
                opts: FormatOptions,
            ) -> Result<Box<dyn FormatReader + '_>> {
                Ok(Box::new(Again::<$reader<'_>>::new(io, opts)?))
            }

            fn probe_data() -> &'static [ProbeFormatData] {
                $reader::probe_data()
            }
        }
    };
}

probeable!(CafReader);
probeable!(FlacReader);
probeable!(WavReader);
