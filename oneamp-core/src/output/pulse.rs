//! Output through the sound server of a Linux desktop: PipeWire (its
//! `pipewire-pulse` front) or PulseAudio, both spoken to in the PulseAudio
//! protocol.
//!
//! The server converts every stream to the rate its sink runs at, with a
//! converter built for economy: PipeWire's default loses 1.2 dB at 18 kHz
//! and 13 dB at 20 kHz when it takes 44.1 kHz to 48 kHz. So the stream
//! runs at the rate of the track when the sink follows it, and otherwise
//! at the rate of the sink, behind our own resampler.
//!
//! One thread per stream answers the server's requests for audio from the
//! ring. The stream names a sink only when the user chose one, so it moves
//! along with the default device. After a move the output is reopened: the
//! new sink may run at another rate.

use super::cpal::{DitherRng, to_device};
use super::ring::{RingReader, channel_mapping, ring};
use super::{Device, FaultSlot, Output, OutputFault, OutputInfo, OutputRequest, report};
use crate::dsp::channels::{ChannelLayout, Speaker};
use crate::error::{ErrorCategory, PlayerError};
use audio_thread_priority::promote_current_thread_to_real_time;
use pulseaudio::protocol::sample_spec::MAX_CHANNELS;
use pulseaudio::protocol::stream::{BufferAttr, CorkStreamParams, StreamFlags};
use pulseaudio::protocol::{
    self, AuthParams, AuthReply, ChannelMap, ChannelPosition, Command, CommandReply,
    CreatePlaybackStreamReply, Descriptor, DescriptorFlags, GetSinkInfo, LatencyParams,
    PlaybackLatency, PlaybackStreamParams, Prop, Props, ProtocolError, PulseError, SampleFormat,
    SampleSpec, SetClientNameReply, SetPlaybackStreamBufferAttrParams, SinkInfo, SinkState,
    SubscriptionEventFacility, SubscriptionMask, TagStructReader,
};
use std::collections::HashMap;
use std::ffi::{CStr, CString};
use std::io::{BufReader, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

/// Audio held by the server, its sink included: how late our thread may
/// be, and how long a pause or a new volume takes to be heard. Doubled when
/// it proves too short, up to the maximum.
const BUFFER: Duration = Duration::from_millis(150);
const MAX_BUFFER: Duration = Duration::from_millis(600);
/// Audio asked for at a time.
const PERIOD: Duration = Duration::from_millis(25);
/// A server that says nothing for this long is gone.
const TIMEOUT: Duration = Duration::from_secs(2);
/// A sink opens its hardware within this time.
const SETTLE: Duration = Duration::from_millis(500);
const S16_LSB: f32 = 1.0 / 32768.0;
/// The first block waits this long for the engine to have written it.
const FIRST_BLOCK: Duration = Duration::from_millis(500);
/// A sink still busy with the stream that was just closed is given this
/// long to come free, since a busy sink keeps its rate.
const SINK_RELEASE: Duration = Duration::from_millis(150);

type Result<T> = std::result::Result<T, ProtocolError>;

/// `None` when there is no server, or when it is on another machine: cpal
/// reaches that one through ALSA.
fn server_socket() -> Option<PathBuf> {
    match std::env::var("PULSE_SERVER") {
        Ok(server) if !server.is_empty() && !server.starts_with("unix:") => None,
        _ => pulseaudio::socket_path_from_env(),
    }
}

fn output_error(e: ProtocolError) -> PlayerError {
    let message = match e {
        ProtocolError::ServerError(PulseError::NoEntity) => "no audio output device".into(),
        e => format!("sound server: {e}"),
    };
    PlayerError::new(ErrorCategory::Output, message)
}

/// How mixers and sound settings show the application.
fn identity() -> Props {
    let pid = CString::new(std::process::id().to_string()).unwrap_or_default();
    let mut props = Props::new();
    props.set(Prop::ApplicationName, c"OneAmp");
    props.set(Prop::ApplicationId, c"io.github.all3f0r1.OneAmp");
    props.set(Prop::ApplicationIconName, c"io.github.all3f0r1.OneAmp");
    props.set(Prop::ApplicationProcessId, pid);
    props
}

/// The writing half of a connection, shared by the thread of a stream and
/// the engine.
struct Writer {
    sock: UnixStream,
    version: u16,
    seq: u32,
    buf: Vec<u8>,
    /// The stream is put to sleep (corked) until playback resumes.
    asleep: bool,
}

impl Writer {
    fn send(&mut self, command: &Command) -> Result<u32> {
        self.seq += 1;
        self.buf.clear();
        protocol::encode_command_message(&mut self.buf, self.seq, command, self.version)?;
        self.sock.write_all(&self.buf)?;
        Ok(self.seq)
    }
}

fn cork(channel: u32, cork: bool) -> Command {
    Command::CorkPlaybackStream(CorkStreamParams { channel, cork })
}

/// A message from the server. A reply carries its payload unread: only
/// the sender of the command knows its type.
struct Message {
    seq: u32,
    command: Command,
    payload: Vec<u8>,
    version: u16,
}

impl Message {
    fn reply<R: CommandReply>(&self) -> Result<R> {
        match self.command {
            Command::Reply => TagStructReader::new(&mut &self.payload[..], self.version).read(),
            Command::Error(e) => Err(ProtocolError::ServerError(e)),
            _ => Err(ProtocolError::Invalid("expected a reply".into())),
        }
    }
}

struct Connection {
    rx: BufReader<UnixStream>,
    tx: Arc<Mutex<Writer>>,
    version: u16,
}

impl Connection {
    fn open(path: &Path) -> Result<Self> {
        let sock = UnixStream::connect(path)?;
        sock.set_read_timeout(Some(TIMEOUT))?;
        sock.set_write_timeout(Some(TIMEOUT))?;
        let version = protocol::MAX_VERSION;
        let mut connection = Self {
            tx: Arc::new(Mutex::new(Writer {
                sock: sock.try_clone()?,
                version,
                seq: 0,
                buf: Vec::new(),
                asleep: false,
            })),
            rx: BufReader::new(sock),
            version,
        };
        // Servers insist on the length of the cookie, even those that do
        // not check it (libpulse sends zeros as well when it has none).
        let cookie = pulseaudio::cookie_path_from_env()
            .and_then(|path| std::fs::read(path).ok())
            .unwrap_or_else(|| vec![0; 256]);
        let auth: AuthReply = connection.ask(&Command::Auth(AuthParams {
            version,
            supports_shm: false,
            supports_memfd: false,
            cookie,
        }))?;
        connection.version = version.min(auth.version);
        connection.writer().version = connection.version;
        let _: SetClientNameReply = connection.ask(&Command::SetClientName(identity()))?;
        Ok(connection)
    }

    fn writer(&self) -> MutexGuard<'_, Writer> {
        self.tx.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn read(&mut self) -> Result<Message> {
        loop {
            let descriptor = protocol::read_descriptor(&mut self.rx)?;
            let length = descriptor.length as usize;
            if length > protocol::MAX_MEMBLOCKQ_LENGTH {
                return Err(ProtocolError::Invalid("oversized message".into()));
            }
            let mut body = vec![0; length];
            self.rx.read_exact(&mut body)?;
            let mut rest = &body[..];
            // A command unknown to the library is not one we wait for.
            if let Ok((seq, command)) = Command::read_tag_prefixed(&mut rest, self.version) {
                return Ok(Message {
                    seq,
                    command,
                    payload: rest.to_vec(),
                    version: self.version,
                });
            }
        }
    }

    /// Send a command and wait for its reply. Only before a stream exists:
    /// other messages are dropped.
    fn ask<R: CommandReply>(&mut self, command: &Command) -> Result<R> {
        let seq = self.writer().send(command)?;
        loop {
            let message = self.read()?;
            if message.seq == seq {
                return message.reply();
            }
        }
    }

    fn sink(&mut self, name: &CStr) -> Result<SinkInfo> {
        self.ask(&Command::GetSinkInfo(GetSinkInfo {
            index: None,
            name: Some(name.to_owned()),
        }))
    }
}

fn channel_map(channels: u16) -> ChannelMap {
    use ChannelPosition as P;
    let layout = ChannelLayout::default_for(channels).unwrap_or(ChannelLayout::STEREO);
    if layout.channels() == 1 {
        return ChannelMap::mono();
    }
    ChannelMap::new(layout.speakers().iter().map(|speaker| match speaker {
        Speaker::FrontLeft => P::FrontLeft,
        Speaker::FrontRight => P::FrontRight,
        Speaker::FrontCenter => P::FrontCenter,
        Speaker::Lfe => P::Lfe,
        Speaker::RearLeft => P::RearLeft,
        Speaker::RearRight => P::RearRight,
        Speaker::FrontLeftCenter => P::FrontLeftOfCenter,
        Speaker::FrontRightCenter => P::FrontRightOfCenter,
        Speaker::RearCenter => P::RearCenter,
        Speaker::SideLeft => P::SideLeft,
        Speaker::SideRight => P::SideRight,
        Speaker::Other => P::TopCenter,
    }))
}

fn buffer_attr(spec: &SampleSpec, buffer: Duration) -> BufferAttr {
    let frame = spec.format.bytes_per_sample() as u32 * u32::from(spec.channels);
    let bytes = |d: Duration| (d.as_secs_f64() * f64::from(spec.sample_rate)) as u32 * frame;
    BufferAttr {
        target_length: bytes(buffer),
        minimum_request_length: bytes(PERIOD),
        ..Default::default()
    }
}

/// The server's half of a playback stream, as its messages tell it.
struct Stream {
    connection: Connection,
    channel: u32,
    spec: SampleSpec,
    /// Bytes the server asked for and has not got yet.
    owed: usize,
    /// The sink being played on, and the pending question about it.
    sink: SinkInfo,
    sink_query: Option<u32>,
    /// Answer of the server: the delay before what is sent next is heard.
    latency: Option<Duration>,
    latency_query: Option<u32>,
    buffer: Duration,
    underflows: u64,
    moved: bool,
}

impl Stream {
    fn create(mut connection: Connection, sink: Option<CString>, spec: SampleSpec) -> Result<Self> {
        // No media role: the volume and the device chosen in a mixer would
        // be remembered for all music players together.
        let mut props = identity();
        props.set(Prop::MediaName, c"OneAmp");
        let reply: CreatePlaybackStreamReply =
            connection.ask(&Command::CreatePlaybackStream(PlaybackStreamParams {
                sample_spec: spec,
                channel_map: channel_map(u16::from(spec.channels)),
                sink_name: sink,
                buffer_attr: buffer_attr(&spec, BUFFER),
                flags: StreamFlags {
                    adjust_latency: true,
                    ..Default::default()
                },
                props,
                ..Default::default()
            }))?;
        let mut stream = Self {
            connection,
            channel: reply.channel,
            spec,
            owed: reply.requested_bytes as usize,
            sink: SinkInfo {
                index: reply.sink_index,
                ..Default::default()
            },
            sink_query: None,
            latency: None,
            latency_query: None,
            buffer: BUFFER,
            underflows: 0,
            moved: false,
        };
        let events = Command::Subscribe(SubscriptionMask::SINK);
        stream.connection.writer().send(&events)?;
        stream.refresh_sink()?;
        Ok(stream)
    }

    fn frame_bytes(&self) -> usize {
        self.spec.format.bytes_per_sample() * usize::from(self.spec.channels)
    }

    fn query_sink(&mut self) -> Result<()> {
        let query = Command::GetSinkInfo(GetSinkInfo {
            index: Some(self.sink.index),
            name: None,
        });
        self.sink_query = Some(self.connection.writer().send(&query)?);
        Ok(())
    }

    fn refresh_sink(&mut self) -> Result<()> {
        self.query_sink()?;
        while self.sink_query.is_some() {
            self.step()?;
        }
        Ok(())
    }

    fn query_latency(&mut self) -> Result<()> {
        let query = Command::GetPlaybackLatency(LatencyParams {
            channel: self.channel,
            now: SystemTime::now(),
        });
        self.latency_query = Some(self.connection.writer().send(&query)?);
        Ok(())
    }

    fn lengthen_buffer(&mut self) -> Result<()> {
        if self.buffer < MAX_BUFFER {
            self.buffer *= 2;
            let command = Command::SetPlaybackStreamBufferAttr(SetPlaybackStreamBufferAttrParams {
                index: self.channel,
                buffer_attr: buffer_attr(&self.spec, self.buffer),
                adjust_latency: true,
                early_requests: false,
            });
            self.connection.writer().send(&command)?;
        }
        Ok(())
    }

    /// Read one message and take note of it.
    fn step(&mut self) -> Result<()> {
        let message = self.connection.read()?;
        let answers = |query: &Option<u32>| *query == Some(message.seq);
        match &message.command {
            Command::Request(r) if r.channel == self.channel => self.owed += r.length as usize,
            Command::Underflow(u) if u.channel == self.channel => {
                self.underflows += 1;
                self.lengthen_buffer()?;
            }
            Command::PlaybackStreamKilled(channel) if *channel == self.channel => {
                return Err(ProtocolError::Invalid("the stream was closed".into()));
            }
            Command::PlaybackStreamMoved(to) => {
                self.moved = true;
                self.sink.index = to.device_index;
                self.query_sink()?;
            }
            Command::SubscribeEvent(e)
                if e.event_facility == SubscriptionEventFacility::Sink
                    && e.index == Some(self.sink.index) =>
            {
                self.query_sink()?;
            }
            Command::Reply | Command::Error(_) if answers(&self.sink_query) => {
                self.sink_query = None;
                // An error means the sink just went away; a move follows.
                if let Ok(sink) = message.reply::<SinkInfo>() {
                    self.sink = sink;
                }
            }
            Command::Reply if answers(&self.latency_query) => {
                self.latency_query = None;
                let l: PlaybackLatency = message.reply()?;
                let queued = (l.write_offset - l.read_offset).max(0) as usize;
                let sink = Duration::from_micros(l.sink_usec);
                self.latency = Some(sink + self.spec.bytes_to_duration(queued));
            }
            _ => {}
        }
        Ok(())
    }

    fn at_sink_rate(&self) -> bool {
        self.sink.sample_spec.sample_rate == self.spec.sample_rate
    }

    /// The server resamples this stream for its sink. Known once the sink
    /// runs: at rest it may show another rate.
    fn is_converted(&self) -> bool {
        self.sink.state == SinkState::Running && !self.at_sink_rate()
    }

    /// If the sink shows another rate than the stream's, play silence
    /// until it runs and has chosen.
    fn settle(&mut self) -> Result<()> {
        let deadline = Instant::now() + SETTLE;
        while !self.at_sink_rate()
            && self.sink.state != SinkState::Running
            && Instant::now() < deadline
        {
            let owed = std::mem::take(&mut self.owed);
            if owed > 0 {
                self.send_audio(&mut vec![0; protocol::DESCRIPTOR_SIZE + owed])?;
            }
            std::thread::sleep(Duration::from_millis(1));
            self.refresh_sink()?;
        }
        Ok(())
    }

    /// Send one block. `message` has room for the descriptor in front.
    fn send_audio(&mut self, message: &mut [u8]) -> Result<()> {
        let Some((head, body)) = message.split_first_chunk_mut::<{ protocol::DESCRIPTOR_SIZE }>()
        else {
            return Ok(());
        };
        protocol::encode_descriptor(
            head,
            &Descriptor {
                length: body.len() as u32,
                channel: self.channel,
                offset: 0,
                flags: DescriptorFlags::empty(),
            },
        );
        self.connection.writer().sock.write_all(message)?;
        Ok(())
    }
}

/// The thread between the ring and the server.
struct Feeder {
    stream: Stream,
    reader: RingReader,
    rng: DitherRng,
    samples: Vec<f32>,
    message: Vec<u8>,
    started: bool,
    native_rate: u32,
    known_rates: KnownRates,
    closing: Arc<AtomicBool>,
}

impl Feeder {
    fn run(mut self, fault: FaultSlot) {
        let mut told = false;
        loop {
            if let Err(e) = self.feed().and_then(|()| self.stream.step()) {
                if !self.closing.load(Ordering::Acquire) {
                    let errors = &self.reader.shared.errors;
                    errors.fetch_add(1, Ordering::Relaxed);
                    report(&fault, OutputFault::DeviceLost(output_error(e).message));
                }
                return;
            }
            if let Some(latency) = self.stream.latency.take() {
                self.reader.set_latency(latency);
            }
            let underruns = &self.reader.shared.underruns;
            let underflows = std::mem::take(&mut self.stream.underflows);
            underruns.fetch_add(underflows, Ordering::Relaxed);
            let converts = self.stream.is_converted();
            if converts {
                learn(&self.known_rates, &self.stream.sink, self.native_rate);
            }
            if (self.stream.moved || converts) && !told {
                told = true;
                // Played on until the engine has faded it out.
                report(&fault, OutputFault::RouteChanged);
            }
        }
    }

    /// Send what the server asked for, or put the stream to sleep once a
    /// pause has been heard: the sink may then power down, or take another
    /// rate for another stream.
    fn feed(&mut self) -> Result<()> {
        let bytes = self.stream.owed - self.stream.owed % self.stream.frame_bytes();
        if bytes == 0 {
            return Ok(());
        }
        let sample_bytes = self.stream.spec.format.bytes_per_sample();
        if !self.started {
            self.wait_for_audio(bytes / self.stream.frame_bytes());
        }
        {
            let mut writer = self.stream.connection.writer();
            // Checked under the lock `wake` takes after lifting the pause.
            if !writer.asleep && self.reader.paused() && self.reader.is_at_rest() {
                writer.send(&cork(self.stream.channel, true))?;
                writer.send(&Command::FlushPlaybackStream(self.stream.channel))?;
                writer.asleep = true;
            }
            if writer.asleep {
                return Ok(());
            }
        }

        self.stream.owed -= bytes;
        self.samples.resize(bytes / sample_bytes, 0.0);
        self.reader.render(&mut self.samples);

        self.message.resize(protocol::DESCRIPTOR_SIZE + bytes, 0);
        let body = self.message[protocol::DESCRIPTOR_SIZE..].chunks_exact_mut(sample_bytes);
        if self.stream.spec.format == SampleFormat::S16Le {
            let dither = !self.reader.last_exact;
            for (out, &v) in body.zip(&self.samples) {
                let noise = if dither { self.rng.tpdf(S16_LSB) } else { 0.0 };
                let v: i16 = to_device(v + noise, Some(1.0 / S16_LSB));
                out.copy_from_slice(&v.to_le_bytes());
            }
        } else {
            for (out, &v) in body.zip(&self.samples) {
                out.copy_from_slice(&v.clamp(-1.0, 1.0).to_le_bytes());
            }
        }
        self.stream.send_audio(&mut self.message)?;
        if self.stream.latency_query.is_none() {
            self.stream.query_latency()?;
        }
        if !self.started {
            self.started = true;
            self.gain_priority()?;
        }
        Ok(())
    }

    /// The server allows for this thread to be late, but not by much: it
    /// has to run on time on a busy machine too. Sandboxes may refuse the
    /// priority, and then the buffer has to make up for it.
    fn gain_priority(&mut self) -> Result<()> {
        let rate = self.stream.spec.sample_rate;
        let frames = rate / 1000 * BUFFER.as_millis() as u32;
        if promote_current_thread_to_real_time(frames, rate).is_err() {
            self.stream.lengthen_buffer()?;
        }
        Ok(())
    }

    /// The engine writes its first block right after opening the output.
    /// Sending silence meanwhile would only delay the music.
    fn wait_for_audio(&mut self, frames: usize) {
        let deadline = Instant::now() + FIRST_BLOCK;
        while !self.reader.paused()
            && !self.reader.can_start(frames)
            && !self.closing.load(Ordering::Acquire)
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

/// The engine's hold on the stream: dropping it closes the connection.
struct Playing {
    tx: Arc<Mutex<Writer>>,
    channel: u32,
    sock: UnixStream,
    closing: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Device for Playing {
    fn wake(&self) {
        let mut writer = self.tx.lock().unwrap_or_else(PoisonError::into_inner);
        if std::mem::take(&mut writer.asleep) {
            // The reply wakes the thread. An error means a dead connection,
            // which the thread reports.
            let _ = writer.send(&cork(self.channel, false));
        }
    }
}

impl Drop for Playing {
    fn drop(&mut self) {
        self.closing.store(true, Ordering::Release);
        let _ = self.sock.shutdown(Shutdown::Both);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The rate a sink was seen running at, by its name and the rate of the
/// track played on it. A sink at rest does not tell it.
type KnownRates = Arc<Mutex<HashMap<(CString, u32), u32>>>;

fn learn(rates: &KnownRates, sink: &SinkInfo, native_rate: u32) {
    let mut rates = rates.lock().unwrap_or_else(PoisonError::into_inner);
    let runs_at = sink.sample_spec.sample_rate;
    rates.insert((sink.name.clone(), native_rate), runs_at);
}

#[derive(Default)]
pub(super) struct SoundServer {
    known_rates: KnownRates,
}

impl SoundServer {
    /// `None` when there is no server to talk to.
    pub fn open(
        &mut self,
        req: &OutputRequest,
    ) -> Option<std::result::Result<Output, PlayerError>> {
        let path = server_socket()?;
        let connection = Connection::open(&path).ok()?;
        Some(self.open_on(connection, &path, req))
    }

    fn open_on(
        &mut self,
        connection: Connection,
        path: &Path,
        req: &OutputRequest,
    ) -> std::result::Result<Output, PlayerError> {
        let stream = self.stream(connection, path, req).map_err(output_error)?;
        let SampleSpec {
            format,
            channels,
            sample_rate,
        } = stream.spec;
        let (writer, reader) = ring(
            req.sample_rate,
            req.channels,
            sample_rate,
            u16::from(channels),
        )?;
        let sink = &stream.sink;
        let name = sink.description.as_ref().unwrap_or(&sink.name);
        let is_s16 = format == SampleFormat::S16Le;
        let info = OutputInfo {
            backend: "sound server".into(),
            device: name.to_string_lossy().into_owned(),
            input_rate: req.sample_rate,
            input_channels: req.channels,
            device_rate: sample_rate,
            device_channels: u16::from(channels),
            sample_format: if is_s16 { "I16" } else { "F32" }.into(),
            resampled: writer.is_resampling(),
            channel_mapping: channel_mapping(req.channels, u16::from(channels)),
            dither: is_s16,
            device_bits: is_s16.then_some(16),
            shared_mode: true,
            mixer_rate: Some(sink.sample_spec.sample_rate),
        };

        let sock = stream.connection.writer().sock.try_clone();
        let sock = sock.map_err(|e| output_error(e.into()))?;
        // From here on silence is normal: a sleeping stream gets no message.
        let _ = sock.set_read_timeout(None);
        let closing = Arc::new(AtomicBool::new(false));
        let fault = FaultSlot::default();
        let mut playing = Playing {
            tx: stream.connection.tx.clone(),
            channel: stream.channel,
            sock,
            closing: closing.clone(),
            thread: None,
        };
        let feeder = Feeder {
            stream,
            reader,
            rng: DitherRng::new(),
            samples: Vec::new(),
            message: Vec::new(),
            started: false,
            native_rate: req.sample_rate,
            known_rates: self.known_rates.clone(),
            closing,
        };
        let slot = fault.clone();
        let thread = std::thread::Builder::new()
            .name("oneamp-output".into())
            .spawn(move || feeder.run(slot))
            .map_err(|e| PlayerError::internal(format!("output thread: {e}")))?;
        playing.thread = Some(thread);
        Ok(Output::new(writer, info, fault, playing))
    }

    /// Open a stream at the rate its sink really runs at, which is the
    /// rate of the track if the server can bring the sink to it.
    fn stream(
        &mut self,
        mut connection: Connection,
        path: &Path,
        req: &OutputRequest,
    ) -> Result<Stream> {
        let chosen = req.device.as_deref().and_then(|d| CString::new(d).ok());
        let chosen = chosen.and_then(|name| connection.sink(&name).ok());
        let target = chosen.as_ref().map(|sink| sink.name.clone());
        let mut sink = match chosen {
            Some(sink) => sink,
            None => connection.sink(protocol::DEFAULT_SINK)?,
        };

        let native = req.sample_rate;
        let rate_of = |sink: &SinkInfo| sink.sample_spec.sample_rate;
        let deadline = Instant::now() + SINK_RELEASE;
        while rate_of(&sink) != native
            && sink.state == SinkState::Running
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(5));
            sink = connection.sink(&sink.name)?;
        }
        let rate = if sink.state == SinkState::Running {
            rate_of(&sink)
        } else {
            let known = self.known_rates.lock();
            let known = known.unwrap_or_else(PoisonError::into_inner);
            let key = (sink.name.clone(), native);
            known.get(&key).copied().unwrap_or(native)
        };
        let spec_for = |sink: &SinkInfo, sample_rate| SampleSpec {
            // Our dither suits a 16-bit sink better than the server's bare
            // rounding.
            format: match sink.sample_spec.format {
                SampleFormat::S16Le | SampleFormat::S16Be => SampleFormat::S16Le,
                _ => SampleFormat::Float32Le,
            },
            channels: req.channels.clamp(2, u16::from(MAX_CHANNELS)) as u8,
            sample_rate,
        };
        let mut stream = Stream::create(connection, target.clone(), spec_for(&sink, rate))?;
        stream.settle()?;
        if stream.is_converted() {
            let sink = stream.sink.clone();
            learn(&self.known_rates, &sink, native);
            drop(stream);
            let spec = spec_for(&sink, rate_of(&sink));
            stream = Stream::create(Connection::open(path)?, target, spec)?;
        }
        Ok(stream)
    }
}

#[cfg(test)]
mod tests {
    use super::super::Entry;
    use super::super::ring::Stretch;
    use super::*;
    use crate::dsp::DspParams;
    use pulseaudio::protocol::{
        PlaybackStreamMovedParams, Request, SubscriptionEvent, SubscriptionEventType,
    };
    use std::os::unix::net::UnixListener;

    /// Just enough of a sound server: sinks, and streams that play twenty
    /// times too fast.
    #[derive(Default)]
    struct State {
        sinks: Vec<SinkInfo>,
        /// Sinks take the rate of the first stream, or this one.
        follows: bool,
        forced: Option<u32>,
        /// Format of every stream created, and what each was sent.
        streams: Vec<(SampleSpec, Vec<u8>)>,
        corks: Vec<bool>,
        messages: Vec<Command>,
        client: Option<UnixStream>,
    }

    struct Server {
        path: std::path::PathBuf,
        state: Arc<Mutex<State>>,
    }

    impl Server {
        fn start(rate: u32, format: SampleFormat, follows: bool) -> Self {
            static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let n = N.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!("oneamp-{}-{n}", std::process::id()));
            let sink = |index, name: &CStr| SinkInfo {
                index,
                name: name.to_owned(),
                sample_spec: SampleSpec {
                    format,
                    channels: 2,
                    sample_rate: rate,
                },
                channel_map: ChannelMap::stereo(),
                ..SinkInfo::new_dummy(index)
            };
            let state = Arc::new(Mutex::new(State {
                sinks: vec![sink(3, c"first"), sink(7, c"second")],
                follows,
                ..Default::default()
            }));
            state.lock().unwrap().sinks[0].state = SinkState::Suspended;
            let listener = UnixListener::bind(&path).unwrap();
            let shared = state.clone();
            std::thread::spawn(move || {
                for client in listener.incoming() {
                    let state = shared.clone();
                    std::thread::spawn(move || {
                        let _ = serve(client.unwrap(), &state);
                    });
                }
            });
            Self { path, state }
        }

        fn state(&self) -> MutexGuard<'_, State> {
            self.state.lock().unwrap()
        }

        fn play(&self, server: &mut SoundServer, rate: u32) -> Output {
            let request = OutputRequest {
                sample_rate: rate,
                channels: 2,
                device: None,
            };
            let connection = Connection::open(&self.path).unwrap();
            server.open_on(connection, &self.path, &request).unwrap()
        }

        /// Have a message sent along with the next request for audio.
        fn tell(&self, message: &Command) {
            self.state().messages.push(message.clone());
        }

        /// What the last stream got, as samples.
        fn heard(&self) -> Vec<f32> {
            let state = self.state();
            let (spec, bytes) = state.streams.last().unwrap();
            if spec.format == SampleFormat::S16Le {
                let samples = bytes.as_chunks::<2>().0.iter();
                samples
                    .map(|b| f32::from(i16::from_le_bytes(*b)) / 32768.0)
                    .collect()
            } else {
                let samples = bytes.as_chunks::<4>().0.iter();
                samples.map(|b| f32::from_le_bytes(*b)).collect()
            }
        }
    }

    impl Drop for Server {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
        }
    }

    fn serve(client: UnixStream, state: &Mutex<State>) -> Result<()> {
        const V: u16 = protocol::MAX_VERSION;
        const CHANNEL: u32 = 5;
        let mut tx = client.try_clone()?;
        let mut rx = BufReader::new(client);
        let mut sink = 0;
        let mut stream = 0;
        loop {
            let head = protocol::read_descriptor(&mut rx)?;
            let mut body = vec![0; head.length as usize];
            rx.read_exact(&mut body)?;
            if head.channel != u32::MAX {
                // Audio: played, then asked for again.
                let played = {
                    let mut state = state.lock().unwrap();
                    let (spec, data) = &mut state.streams[stream];
                    data.extend(&body);
                    let (spec, first) = (*spec, data.len() == body.len());
                    let follows = state.follows.then_some(spec.sample_rate);
                    if let Some(rate) = state.forced.or(follows) {
                        state.sinks[sink].sample_spec.sample_rate = rate;
                    }
                    state.sinks[sink].state = SinkState::Running;
                    if first {
                        protocol::write_command_message(
                            &mut tx,
                            u32::MAX,
                            &Command::Started(CHANNEL),
                            V,
                        )?;
                    }
                    spec.bytes_to_duration(body.len())
                };
                std::thread::sleep(played / 20);
                let more = Command::Request(Request {
                    channel: CHANNEL,
                    length: head.length,
                });
                let messages = std::mem::take(&mut state.lock().unwrap().messages);
                for message in std::iter::once(more).chain(messages) {
                    protocol::write_command_message(&mut tx, u32::MAX, &message, V)?;
                }
                continue;
            }
            let (seq, command) = Command::read_tag_prefixed(&mut &body[..], V)?;
            match command {
                Command::Auth(auth) => {
                    assert_eq!(auth.cookie.len(), 256);
                    let reply = AuthReply {
                        version: V,
                        use_memfd: false,
                        use_shm: false,
                    };
                    protocol::write_reply_message(&mut tx, seq, &reply, V)?;
                }
                Command::SetClientName(_) => {
                    let reply = SetClientNameReply { client_id: 1 };
                    protocol::write_reply_message(&mut tx, seq, &reply, V)?;
                }
                Command::GetSinkInfo(wanted) => {
                    let state = state.lock().unwrap();
                    let known = state.sinks.iter().find(|s| {
                        wanted.index == Some(s.index) || wanted.name.as_ref() == Some(&s.name)
                    });
                    let default = wanted.name.as_deref() == Some(protocol::DEFAULT_SINK);
                    match known.or(default.then_some(&state.sinks[0])) {
                        Some(s) => protocol::write_reply_message(&mut tx, seq, s, V)?,
                        None => protocol::write_error(&mut tx, seq, &PulseError::NoEntity)?,
                    }
                }
                Command::CreatePlaybackStream(params) => {
                    let mut state = state.lock().unwrap();
                    let named = |s: &SinkInfo| Some(&s.name) == params.sink_name.as_ref();
                    sink = state.sinks.iter().position(named).unwrap_or(0);
                    stream = state.streams.len();
                    state.streams.push((params.sample_spec, Vec::new()));
                    state.client = Some(tx.try_clone()?);
                    let reply = CreatePlaybackStreamReply {
                        channel: CHANNEL,
                        requested_bytes: params.buffer_attr.target_length,
                        sample_spec: params.sample_spec,
                        channel_map: params.channel_map,
                        sink_index: state.sinks[sink].index,
                        ..Default::default()
                    };
                    protocol::write_reply_message(&mut tx, seq, &reply, V)?;
                }
                Command::GetPlaybackLatency(_) => {
                    let reply = PlaybackLatency {
                        sink_usec: 1_000,
                        source_usec: 0,
                        playing: true,
                        local_time: SystemTime::now(),
                        remote_time: SystemTime::now(),
                        write_offset: 0,
                        read_offset: 0,
                        underrun_for: 0,
                        playing_for: 0,
                    };
                    protocol::write_reply_message(&mut tx, seq, &reply, V)?;
                }
                Command::CorkPlaybackStream(p) => {
                    state.lock().unwrap().corks.push(p.cork);
                    protocol::write_ack_message(&mut tx, seq)?;
                }
                _ => protocol::write_ack_message(&mut tx, seq)?,
            }
        }
    }

    fn wait(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !done() {
            assert!(Instant::now() < deadline, "timed out: {what}");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// A counter: every sample tells its place.
    fn ramp(frames: usize) -> Vec<f32> {
        let step = |n| [n as f32 / 65_536.0; 2];
        (1..=frames).flat_map(step).collect()
    }

    #[test]
    fn a_sink_that_follows_gets_the_track_untouched() {
        let server = Server::start(48_000, SampleFormat::S32Le, true);
        let mut output = server.play(&mut SoundServer::default(), 44_100);
        let info = output.info;
        assert_eq!((info.device_rate, info.mixer_rate), (44_100, Some(44_100)));
        assert!(!info.resampled);
        output.ring.plan(&[Stretch {
            from: 0,
            params: DspParams::default(),
            exact: true,
        }]);
        let audio = ramp(30_000);
        output.ring.write(&audio);
        output.ring.finish();
        wait("the end", || output.ring.is_drained());
        let heard = server.heard();
        let start = heard.iter().position(|&s| s != 0.0).unwrap();
        assert_eq!(heard[start..start + audio.len()], audio);
        assert_eq!(server.state().streams.len(), 1);
    }

    #[test]
    fn a_sink_that_keeps_its_rate_gets_our_resampler() {
        let server = Server::start(48_000, SampleFormat::S32Le, false);
        let mut known = SoundServer::default();
        let info = server.play(&mut known, 44_100).info;
        assert_eq!((info.device_rate, info.mixer_rate), (48_000, Some(48_000)));
        assert!(info.resampled);
        let rates = |s: &State| -> Vec<u32> { s.streams.iter().map(|s| s.0.sample_rate).collect() };
        assert_eq!(rates(&server.state()), [44_100, 48_000]);
        // Asked once, it is not asked again.
        server.state().sinks[0].state = SinkState::Idle;
        assert!(server.play(&mut known, 44_100).info.resampled);
        assert_eq!(rates(&server.state()), [44_100, 48_000, 48_000]);
    }

    #[test]
    fn a_sink_running_at_another_rate_than_it_said_is_reopened_once() {
        let server = Server::start(48_000, SampleFormat::S32Le, false);
        server.state().forced = Some(96_000);
        let mut known = SoundServer::default();
        let mut output = server.play(&mut known, 48_000);
        assert!(!output.info.resampled);
        output.ring.write(&ramp(48_000));
        wait("some audio", || !server.state().streams[0].1.is_empty());
        let event = Command::SubscribeEvent(SubscriptionEvent {
            event_facility: SubscriptionEventFacility::Sink,
            event_type: SubscriptionEventType::Changed,
            index: Some(3),
        });
        server.tell(&event);
        wait("the fault", || {
            output.take_fault() == Some(OutputFault::RouteChanged)
        });
        drop(output);
        // At rest, the sink pretends again.
        {
            let sink = &mut server.state().sinks[0];
            sink.state = SinkState::Suspended;
            sink.sample_spec.sample_rate = 48_000;
        }
        let mut output = server.play(&mut known, 48_000);
        assert_eq!(output.info.device_rate, 96_000);
        output.ring.write(&ramp(48_000));
        wait("some audio", || server.heard().len() > 40_000);
        server.tell(&event);
        output.ring.finish();
        wait("the end", || output.ring.is_drained());
        assert_eq!(output.take_fault(), None);
    }

    #[test]
    fn a_sink_playing_something_else_is_left_at_its_rate() {
        let server = Server::start(48_000, SampleFormat::S32Le, true);
        server.state().sinks[0].state = SinkState::Running;
        let info = server.play(&mut SoundServer::default(), 44_100).info;
        assert_eq!(info.device_rate, 48_000);
        assert_eq!(server.state().streams.len(), 1);
    }

    #[test]
    fn a_16_bit_sink_gets_our_dither() {
        let server = Server::start(48_000, SampleFormat::S16Le, true);
        let mut output = server.play(&mut SoundServer::default(), 48_000);
        assert_eq!(output.info.device_bits, Some(16));
        // A quarter of a step: rounding alone would mute it.
        output.ring.write(&vec![0.25 / 32_768.0; 48_000]);
        wait("some audio", || server.heard().len() > 40_000);
        let heard = server.heard();
        let mean = heard.iter().sum::<f32>() / heard.len() as f32 * 32_768.0;
        assert!((0.2..0.3).contains(&mean), "{mean}");
    }

    #[test]
    fn a_pause_puts_the_stream_to_sleep_and_loses_nothing() {
        let server = Server::start(48_000, SampleFormat::S32Le, true);
        let mut output = server.play(&mut SoundServer::default(), 48_000);
        output.ring.write(&ramp(40_000));
        wait("some audio", || server.heard().len() > 20_000);
        output.set_paused(true);
        wait("sleep", || server.state().corks == [true]);
        assert!(output.ring.is_silent());
        let before = server.heard().len();
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(server.heard().len(), before, "asleep");
        output.set_paused(false);
        output.ring.finish();
        wait("the end", || output.ring.is_drained());
        assert_eq!(server.state().corks, [true, false]);
        // Frames advance by one all along: before, after, and across.
        let heard = server.heard();
        let frame = |s: f32| (s * 65_536.0).round() as i64;
        let resumed = before + 2 * 960;
        let last = heard[..before].iter().rposition(|&s| s != 0.0).unwrap();
        // The fade's own last frame is silent.
        let faded_out = frame(heard[last - 2 * 959]) + 960;
        assert_eq!(frame(heard[resumed]), faded_out + 961);
        assert_eq!(frame(heard.iter().fold(0.0, |m, &s| s.max(m))), 40_000);
    }

    #[test]
    fn a_move_to_another_sink_reopens() {
        let server = Server::start(48_000, SampleFormat::S32Le, true);
        let mut output = server.play(&mut SoundServer::default(), 48_000);
        output.ring.write(&ramp(48_000));
        wait("some audio", || server.heard().len() > 5_000);
        assert_eq!(output.take_fault(), None);
        let moved = Command::PlaybackStreamMoved(PlaybackStreamMovedParams {
            stream_index: 0,
            device_index: 7,
            device_name: c"second".into(),
            device_suspended: false,
            buffer_attr: BufferAttr::default(),
            configured_sink_latency: 0,
        });
        server.tell(&moved);
        let mut fault = None;
        wait("the fault", || {
            fault = fault.take().or(output.take_fault());
            fault.is_some()
        });
        assert_eq!(fault, Some(OutputFault::RouteChanged));
        // Still there to fade out.
        output.ring.clear(Entry::MidTrack);
        output.set_paused(true);
        wait("silence", || output.ring.is_silent());
    }

    #[test]
    fn a_server_that_dies_is_a_lost_device() {
        let server = Server::start(48_000, SampleFormat::S32Le, true);
        let mut output = server.play(&mut SoundServer::default(), 48_000);
        output.ring.write(&ramp(48_000));
        wait("some audio", || server.heard().len() > 5_000);
        let client = server.state().client.take().unwrap();
        client.shutdown(Shutdown::Both).unwrap();
        wait("the fault", || {
            matches!(output.take_fault(), Some(OutputFault::DeviceLost(_)))
        });
        assert_eq!(output.diagnostics().errors, 1);
        assert!(output.diagnostics().last_error.is_some());
    }

    #[test]
    fn a_chosen_sink_is_used_and_a_missing_one_replaced() {
        let server = Server::start(48_000, SampleFormat::S32Le, true);
        server.state().sinks[1].description = Some(c"Second sink".into());
        let open = |device: &str| {
            let request = OutputRequest {
                sample_rate: 48_000,
                channels: 1,
                device: Some(device.into()),
            };
            let connection = Connection::open(&server.path).unwrap();
            let output = SoundServer::default().open_on(connection, &server.path, &request);
            output.unwrap().info
        };
        assert_eq!(open("second").device, "Second sink");
        assert_eq!(open("second").device_channels, 2);
        assert_eq!(open("unplugged").device, "first");
    }
}
