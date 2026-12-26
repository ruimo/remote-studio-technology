//! Blocking playback client for a Remote Studio receiver.

use std::io::{self, BufReader, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::protocol::{
    self as wire,
    binary::{self, FrameReader, Message, Play, RunId},
    TRANSFER_TIMEOUT,
};

pub use crate::protocol::TimedEvent;

const POLL_INTERVAL: Duration = Duration::from_millis(50);
const PING_INTERVAL: Duration = Duration::from_secs(1);
static NEXT_RUN_ID: AtomicU64 = AtomicU64::new(1);

/// A connection to a receiver, ready to send one playback request.
///
/// Open a new `Client` for each run. `play` keeps the connection alive until
/// the receiver reports completion, and closes it when the call returns.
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
        let receiver_name = binary::hello_name(read_reply(&mut frames, &mut input, deadline)?)?;
        Ok(Self {
            stream,
            input,
            frames,
            receiver_name,
        })
    }

    /// The name announced by the receiver during the handshake.
    pub fn receiver_name(&self) -> &str {
        &self.receiver_name
    }

    /// Send timestamped MIDI events and block until the receiver reports completion.
    ///
    /// Supply at least one event in timestamp order. Timestamps are measured
    /// in microseconds from playback start. The receiver supports Note On,
    /// Note Off, and Control Change.
    pub fn play(mut self, events: &[TimedEvent]) -> io::Result<()> {
        let run_id = NEXT_RUN_ID.fetch_add(1, Ordering::Relaxed);
        let id = RunId { run_id };
        let request = Play::from_midi(run_id, events)?;
        binary::write_frame(&mut self.stream, Message::Play(request))?;

        let deadline = Instant::now() + TRANSFER_TIMEOUT;
        match read_reply(&mut self.frames, &mut self.input, deadline)? {
            Message::Playing(run) if run == id => {}
            reply => return Err(remote_error(reply)),
        }
        // Play::from_midi has validated that the event list is nonempty.
        let duration = Duration::from_micros(events.last().unwrap().timestamp_us);
        self.wait_for_finish(id, duration)
    }

    fn wait_for_finish(&mut self, id: RunId, duration: Duration) -> io::Result<()> {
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

fn read_reply(
    frames: &mut FrameReader,
    input: &mut BufReader<TcpStream>,
    deadline: Instant,
) -> io::Result<Message> {
    loop {
        match frames.read(input, deadline, binary::MAX_CONTROL_BYTES) {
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
