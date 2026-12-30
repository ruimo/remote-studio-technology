//! Blocking client for a Remote Studio receiver.

use std::io::{self, BufReader, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::protocol::{
    self as wire,
    binary::{
        self, FrameReader, GetOutputLevel, GetParameters, GetPreset, Message, Play, RecordingId,
        RunId,
    },
    TRANSFER_TIMEOUT,
};

pub use crate::protocol::binary::{
    OutputLevel, ParameterInfo, ParameterValue, Parameters, PresetRevision, PresetSnapshot,
    SetParameters, SetPreset,
};
pub use crate::protocol::TimedEvent;

const POLL_INTERVAL: Duration = Duration::from_millis(50);
const PING_INTERVAL: Duration = Duration::from_secs(1);
static NEXT_RUN_ID: AtomicU64 = AtomicU64::new(1);

/// A connection to a receiver, ready to send one request.
///
/// Open a new `Client` for each playback, output-level, parameter, preset, or recording request.
/// Playback, instrument, and recording requests run one at a time. A separate
/// output-level request can complete while any of those requests is active.
/// `play` keeps its connection alive until the receiver reports completion.
///
/// ```no_run
/// use remote_studio_technology::client::{Client, TimedEvent};
///
/// let client = Client::connect("studio-mac.local:47131", "Klavier")?;
/// println!("Connected to {}", client.receiver_name());
/// client.play(&[
///     TimedEvent { timestamp_us: 0, midi: [0x90, 60, 96] },
///     TimedEvent { timestamp_us: 500_000, midi: [0x80, 60, 0] },
/// ])?;
/// # Ok::<(), std::io::Error>(())
/// ```
pub struct Client {
    stream: TcpStream,
    input: BufReader<TcpStream>,
    frames: FrameReader,
    receiver_name: String,
    supports_vst3_presets: bool,
    supports_vst3_preset_changes: bool,
    supports_aiff_recording: bool,
    supports_output_levels: bool,
}

impl Client {
    /// Connect over TCP and exchange protocol greetings using the given client name.
    ///
    /// The endpoint is a hostname and port, a socket address, or a slice of
    /// socket addresses to try in order. The client name must not be blank.
    pub fn connect(endpoint: impl ToSocketAddrs, name: &str) -> io::Result<Self> {
        if name.trim().is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Client name must not be blank",
            ));
        }
        let mut stream = connect_tcp(endpoint)?;
        let mut input = BufReader::new(stream.try_clone()?);
        stream.write_all(binary::PREFACE)?;

        let deadline = Instant::now() + TRANSFER_TIMEOUT;
        binary::read_preface(&mut input, deadline)?;
        binary::write_frame(&mut stream, binary::hello(name))?;
        let mut frames = FrameReader::default();
        let reply = read_reply(&mut frames, &mut input, deadline, binary::MAX_CONTROL_BYTES)?;
        let supports_vst3_presets = matches!(&reply, Message::Hello(hello) if hello.vst3_presets);
        let supports_vst3_preset_changes =
            matches!(&reply, Message::Hello(hello) if hello.vst3_preset_changes);
        let supports_aiff_recording =
            matches!(&reply, Message::Hello(hello) if hello.aiff_recording);
        let supports_output_levels = matches!(&reply, Message::Hello(hello) if hello.output_levels);
        let receiver_name = binary::hello_name(reply)?;
        Ok(Self {
            stream,
            input,
            frames,
            receiver_name,
            supports_vst3_presets,
            supports_vst3_preset_changes,
            supports_aiff_recording,
            supports_output_levels,
        })
    }

    /// The name announced by the receiver during the handshake.
    pub fn receiver_name(&self) -> &str {
        &self.receiver_name
    }

    /// Whether the receiver announced support for VST3 preset and parameter requests.
    pub fn supports_vst3_presets(&self) -> bool {
        self.supports_vst3_presets
    }

    /// Whether the receiver supports checking for changes to the instrument's state.
    pub fn supports_vst3_preset_changes(&self) -> bool {
        self.supports_vst3_preset_changes
    }

    /// Whether the receiver supports starting and downloading AIFF recordings.
    pub fn supports_aiff_recording(&self) -> bool {
        self.supports_aiff_recording
    }

    /// Whether the receiver can report stereo output levels during and outside playback.
    pub fn supports_output_levels(&self) -> bool {
        self.supports_output_levels
    }

    /// Read the latest completed stereo peak window (about 100 ms).
    ///
    /// Open a separate connection for this request during playback. Levels are
    /// also available after playback, including during the instrument's tail,
    /// and do not require a recording. A zero `end_frame` means no window has
    /// completed yet. Equal `end_frame`s on successive requests denote the same
    /// window.
    pub fn get_output_level(mut self) -> io::Result<OutputLevel> {
        self.require_output_levels()?;
        binary::write_frame(&mut self.stream, Message::GetOutputLevel(GetOutputLevel {}))?;
        match read_reply(
            &mut self.frames,
            &mut self.input,
            Instant::now() + TRANSFER_TIMEOUT,
            binary::MAX_CONTROL_BYTES,
        )? {
            Message::OutputLevel(level) => validate_output_level(level),
            reply => Err(remote_error(reply)),
        }
    }

    fn require_output_levels(&self) -> io::Result<()> {
        if !self.supports_output_levels() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "The receiver does not report output levels",
            ));
        }
        Ok(())
    }

    /// Start recording the receiver's stereo output under a caller-chosen ID.
    ///
    /// Recording continues after this connection closes, including across playback requests.
    /// Retry with the same ID to confirm a start if the reply was lost.
    pub fn start_recording(mut self, id: &str) -> io::Result<()> {
        let id = self.recording_id(id)?;
        binary::write_frame(&mut self.stream, Message::StartRecording(id.clone()))?;
        match read_reply(
            &mut self.frames,
            &mut self.input,
            Instant::now() + TRANSFER_TIMEOUT,
            binary::MAX_CONTROL_BYTES,
        )? {
            Message::RecordingStarted(started) if started == id => Ok(()),
            reply => Err(remote_error(reply)),
        }
    }

    /// Stop recording and stream the finalized AIFF to `output`.
    ///
    /// If an error occurs, `output` may contain a partial file. Retry on a new
    /// connection with the same ID and a fresh writer. The receiver retains its
    /// latest remote result until another remote recording finishes or fails.
    pub fn stop_recording(mut self, id: &str, output: &mut impl Write) -> io::Result<()> {
        let id = self.recording_id(id)?;
        binary::write_frame(&mut self.stream, Message::StopRecording(id))?;
        let mut remaining = match read_reply(
            &mut self.frames,
            &mut self.input,
            Instant::now() + TRANSFER_TIMEOUT,
            binary::MAX_CONTROL_BYTES,
        )? {
            Message::RecordingStopped(stopped)
                if (binary::MIN_AIFF_BYTES..=binary::MAX_AIFF_BYTES)
                    .contains(&stopped.byte_len) =>
            {
                stopped.byte_len
            }
            Message::RecordingStopped(_) => return Err(wire::invalid_data("Invalid AIFF length")),
            reply => return Err(remote_error(reply)),
        };
        while remaining > 0 {
            let chunk = match read_reply(
                &mut self.frames,
                &mut self.input,
                Instant::now() + TRANSFER_TIMEOUT,
                binary::MAX_RECORDING_CHUNK_FRAME_BYTES,
            )? {
                Message::RecordingChunk(chunk) => chunk.data,
                reply => return Err(remote_error(reply)),
            };
            if chunk.is_empty()
                || chunk.len() > binary::RECORDING_CHUNK_BYTES
                || chunk.len() as u64 > remaining
            {
                return Err(wire::invalid_data("Invalid AIFF chunk length"));
            }
            output.write_all(&chunk)?;
            remaining -= chunk.len() as u64;
        }
        Ok(())
    }

    fn recording_id(&self, id: &str) -> io::Result<RecordingId> {
        if !self.supports_aiff_recording() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "The receiver does not support AIFF recording",
            ));
        }
        let id = RecordingId { id: id.into() };
        id.validate()?;
        Ok(id)
    }

    /// Read the loaded instrument's class ID and exposed VST3 parameter metadata and values.
    pub fn get_parameters(mut self) -> io::Result<Parameters> {
        binary::write_frame(&mut self.stream, Message::GetParameters(GetParameters {}))?;
        let deadline = Instant::now() + TRANSFER_TIMEOUT;
        match read_reply(
            &mut self.frames,
            &mut self.input,
            deadline,
            binary::MAX_FRAME_BYTES,
        )? {
            Message::Parameters(parameters) => Ok(parameters),
            reply => Err(remote_error(reply)),
        }
    }

    /// Apply a song's parameter values to the loaded instrument before starting playback.
    ///
    /// Use the class ID returned by [`Self::get_parameters`]. Omitted parameters keep
    /// their current values. A successful response means the update has reached audio processing.
    pub fn set_parameters(mut self, update: SetParameters) -> io::Result<()> {
        binary::write_frame(&mut self.stream, Message::SetParameters(update))?;
        let deadline = Instant::now() + TRANSFER_TIMEOUT;
        match read_reply(
            &mut self.frames,
            &mut self.input,
            deadline,
            binary::MAX_CONTROL_BYTES,
        )? {
            Message::ParametersSet(_) => Ok(()),
            reply => Err(remote_error(reply)),
        }
    }

    /// Capture the loaded instrument's full state as a `.vstpreset`.
    pub fn get_preset(mut self) -> io::Result<PresetSnapshot> {
        match self.request_preset(None)? {
            Message::PresetSnapshot(preset) => Ok(preset),
            reply => Err(remote_error(reply)),
        }
    }

    /// Check for settled plug-in edits since `after`, capturing the preset only if it changed.
    ///
    /// Pass a default revision to establish a baseline without capturing. Reuse the revision
    /// returned in either reply on the next call, after storing any returned snapshot.
    pub fn poll_preset(mut self, after: PresetRevision) -> io::Result<PresetPoll> {
        if !self.supports_vst3_preset_changes() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "The receiver does not support checking for preset changes",
            ));
        }
        match self.request_preset(Some(after.clone()))? {
            Message::PresetRevision(revision) if !revision.session.is_empty() => {
                Ok(PresetPoll::Unchanged(revision))
            }
            Message::PresetSnapshot(preset) => {
                if !preset.revision.as_ref().is_some_and(|revision| {
                    !after.session.is_empty()
                        && revision.session == after.session
                        && revision.number > after.number
                }) {
                    return Err(wire::invalid_data(
                        "Snapshot has an unexpected preset revision",
                    ));
                }
                Ok(PresetPoll::Changed(preset))
            }
            reply => Err(remote_error(reply)),
        }
    }

    fn request_preset(&mut self, after: Option<PresetRevision>) -> io::Result<Message> {
        binary::write_frame(&mut self.stream, Message::GetPreset(GetPreset { after }))?;
        let deadline = Instant::now() + TRANSFER_TIMEOUT;
        read_reply(
            &mut self.frames,
            &mut self.input,
            deadline,
            binary::MAX_PRESET_FRAME_BYTES,
        )
    }

    /// Restore a `.vstpreset` for the currently loaded instrument.
    pub fn set_preset(self, preset: SetPreset) -> io::Result<()> {
        self.set_preset_with_revision(preset).map(drop)
    }

    /// Restore a preset and return the revision to watch for edits after the restore.
    ///
    /// Older receivers restore the preset but do not return a revision.
    pub fn set_preset_with_revision(
        mut self,
        preset: SetPreset,
    ) -> io::Result<Option<PresetRevision>> {
        binary::write_frame(&mut self.stream, Message::SetPreset(preset))?;
        let deadline = Instant::now() + TRANSFER_TIMEOUT;
        match read_reply(
            &mut self.frames,
            &mut self.input,
            deadline,
            binary::MAX_CONTROL_BYTES,
        )? {
            Message::PresetSet(reply) => Ok(reply.revision),
            reply => Err(remote_error(reply)),
        }
    }

    /// Send timestamped MIDI events and block until the receiver reports completion.
    ///
    /// Supply at least one event in timestamp order. Timestamps are measured
    /// in microseconds from playback start. The receiver supports Note On,
    /// Note Off, and Control Change.
    pub fn play(self, events: &[TimedEvent]) -> io::Result<()> {
        self.play_inner(events, None)
    }

    /// Play MIDI and call `on_level` for stereo output peak reports on the playback connection.
    ///
    /// The receiver sends the latest completed window when available, about
    /// every 100 ms. Keep the callback short so playback heartbeats can
    /// continue. Poll [`Self::get_output_level`] on a new connection after this
    /// method returns to measure the tail.
    pub fn play_with_output_levels(
        self,
        events: &[TimedEvent],
        mut on_level: impl FnMut(OutputLevel),
    ) -> io::Result<()> {
        self.require_output_levels()?;
        self.play_inner(events, Some(&mut on_level))
    }

    fn play_inner(
        mut self,
        events: &[TimedEvent],
        on_level: Option<&mut dyn FnMut(OutputLevel)>,
    ) -> io::Result<()> {
        let run_id = NEXT_RUN_ID.fetch_add(1, Ordering::Relaxed);
        let id = RunId { run_id };
        let mut request = Play::from_midi(run_id, events)?;
        request.report_output_levels = on_level.is_some();
        binary::write_frame(&mut self.stream, Message::Play(request))?;

        let deadline = Instant::now() + TRANSFER_TIMEOUT;
        match read_reply(
            &mut self.frames,
            &mut self.input,
            deadline,
            binary::MAX_CONTROL_BYTES,
        )? {
            Message::Playing(run) if run == id => {}
            reply => return Err(remote_error(reply)),
        }
        // Play::from_midi has validated that the event list is nonempty.
        let duration = Duration::from_micros(events.last().unwrap().timestamp_us);
        self.wait_for_finish(id, duration, on_level)
    }

    fn wait_for_finish(
        &mut self,
        id: RunId,
        duration: Duration,
        mut on_level: Option<&mut dyn FnMut(OutputLevel)>,
    ) -> io::Result<()> {
        let now = Instant::now();
        let deadline = now + duration + TRANSFER_TIMEOUT;
        let mut heartbeat_deadline = now + TRANSFER_TIMEOUT;
        let mut ping_at = now + PING_INTERVAL;
        loop {
            match self.frames.read(
                &mut self.input,
                deadline.min(heartbeat_deadline),
                binary::MAX_CONTROL_BYTES,
            ) {
                Ok(Message::Finished(run)) if run == id => return Ok(()),
                Ok(Message::Pong(run)) if run == id => {
                    heartbeat_deadline = Instant::now() + TRANSFER_TIMEOUT
                }
                Ok(Message::OutputLevel(level)) => {
                    let Some(callback) = &mut on_level else {
                        return Err(wire::invalid_data("Unexpected stereo output level"));
                    };
                    callback(validate_output_level(level)?);
                }
                Ok(reply) => return Err(remote_error(reply)),
                Err(error) if wire::timed_out(&error) => {}
                Err(error) => return Err(error),
            }
            let now = Instant::now();
            if now >= deadline || now >= heartbeat_deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Remote Studio receiver stopped responding",
                ));
            }
            if now >= ping_at {
                binary::write_frame(&mut self.stream, Message::Ping(id))?;
                ping_at = now + PING_INTERVAL;
            }
        }
    }
}

fn validate_output_level(level: OutputLevel) -> io::Result<OutputLevel> {
    if level.sample_rate == 0
        || ![level.left_peak, level.right_peak]
            .into_iter()
            .all(|peak| peak.is_finite() && peak >= 0.0)
    {
        return Err(wire::invalid_data("Invalid stereo output level"));
    }
    Ok(level)
}

/// Result of checking for settled plug-in edits.
pub enum PresetPoll {
    /// No snapshot; continue from this revision.
    Unchanged(PresetRevision),
    /// A snapshot of the new state, including its revision.
    Changed(PresetSnapshot),
}

fn read_reply(
    frames: &mut FrameReader,
    input: &mut BufReader<TcpStream>,
    deadline: Instant,
    max_bytes: usize,
) -> io::Result<Message> {
    loop {
        match frames.read(input, deadline, max_bytes) {
            Err(error) if wire::timed_out(&error) && Instant::now() < deadline => {}
            result => return result,
        }
    }
}

fn connect_tcp(endpoint: impl ToSocketAddrs) -> io::Result<TcpStream> {
    let mut result = Err(io::Error::new(
        io::ErrorKind::AddrNotAvailable,
        "No receiver IP address found",
    ));
    for address in endpoint.to_socket_addrs()? {
        result = TcpStream::connect_timeout(&address, TRANSFER_TIMEOUT).map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("Cannot connect to {address}: {error}"),
            )
        });
        if result.is_ok() {
            break;
        }
    }
    let stream = result?;
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(POLL_INTERVAL))?;
    stream.set_write_timeout(Some(TRANSFER_TIMEOUT))?;
    Ok(stream)
}

fn remote_error(reply: Message) -> io::Error {
    match reply {
        Message::Error(message) => io::Error::other(message),
        _ => wire::invalid_data(format!("Unexpected receiver reply: {reply:?}")),
    }
}
