use std::io::{self, BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

use remote_studio_technology::protocol::{
    self as wire,
    binary::{self, FrameReader, Message, Play, RunId},
    ControlLine, TimedEvent, TRANSFER_TIMEOUT,
};

const BINARY_POLL_INTERVAL: Duration = Duration::from_millis(50);

pub(super) enum Session {
    Binary(FrameReader),
    Legacy(ControlLine),
}

impl Session {
    pub(super) fn connect(
        endpoint: SocketAddr,
    ) -> io::Result<(Self, TcpStream, BufReader<TcpStream>)> {
        let (mut output, mut input) = connect(endpoint)?;
        output.write_all(binary::PREFACE)?;

        let deadline = Instant::now() + TRANSFER_TIMEOUT;
        // A version 2 receiver rejects the preface as a text greeting.
        if input.fill_buf()?.first() == Some(&b'E') {
            let reply = ControlLine::default().read(&mut input, deadline)?;
            if reply == "ERROR Invalid Remote Studio handshake" {
                let (mut output, mut input) = connect(endpoint)?;
                wire::client_handshake(&mut input, &mut output)?;
                return Ok((Self::Legacy(ControlLine::default()), output, input));
            }
            return Err(wire::invalid_data(reply));
        }
        output.set_read_timeout(Some(BINARY_POLL_INTERVAL))?;
        binary::read_preface(&mut input, deadline)?;
        binary::write_frame(&mut output, binary::hello())?;
        let mut frames = FrameReader::default();
        let hello = read_binary(&mut frames, &mut input, deadline, binary::MAX_CONTROL_BYTES)?;
        binary::validate_hello(hello)?;
        Ok((Self::Binary(frames), output, input))
    }

    #[cfg(any(test, all(target_os = "macos", feature = "audio")))]
    pub(super) fn detect(input: &mut impl BufRead) -> io::Result<Self> {
        if input.fill_buf()?.first() == binary::PREFACE.first() {
            Ok(Self::Binary(FrameReader::default()))
        } else {
            Ok(Self::Legacy(ControlLine::default()))
        }
    }

    #[cfg(any(test, all(target_os = "macos", feature = "audio")))]
    pub(super) fn receive_hello(
        &mut self,
        input: &mut BufReader<TcpStream>,
        output: &mut TcpStream,
    ) -> io::Result<()> {
        match self {
            Self::Binary(frames) => {
                output.write_all(binary::PREFACE)?;
                output.set_read_timeout(Some(BINARY_POLL_INTERVAL))?;
                let deadline = Instant::now() + TRANSFER_TIMEOUT;
                binary::read_preface(input, deadline)?;
                let hello = read_binary(frames, input, deadline, binary::MAX_CONTROL_BYTES)?;
                binary::validate_hello(hello)?;
                binary::write_frame(output, binary::hello())
            }
            Self::Legacy(_) => wire::server_handshake(input, output),
        }
    }

    pub(super) fn write_run(
        &self,
        output: &mut impl Write,
        id: u64,
        events: &[TimedEvent],
    ) -> io::Result<()> {
        match self {
            Self::Binary(_) => {
                binary::write_frame(output, Message::Play(Play::from_midi(id, events)?))
            }
            Self::Legacy(_) => wire::write_run(output, id, events),
        }
    }

    #[cfg(any(test, all(target_os = "macos", feature = "audio")))]
    pub(super) fn read_run(
        &mut self,
        input: &mut BufReader<TcpStream>,
    ) -> io::Result<(u64, Vec<TimedEvent>)> {
        match self {
            Self::Binary(frames) => {
                let deadline = Instant::now() + TRANSFER_TIMEOUT;
                match read_binary(frames, input, deadline, binary::MAX_FRAME_BYTES)? {
                    Message::Play(play) => play.into_midi(),
                    _ => Err(wire::invalid_data("Expected play request")),
                }
            }
            Self::Legacy(_) => wire::read_run(input),
        }
    }

    pub(super) fn read_control(
        &mut self,
        input: &mut impl BufRead,
        deadline: Instant,
    ) -> io::Result<Message> {
        match self {
            Self::Binary(frames) => frames.read(input, deadline, binary::MAX_CONTROL_BYTES),
            Self::Legacy(lines) => {
                let line = lines.read(input, deadline)?;
                let (command, payload) = line
                    .split_once(' ')
                    .ok_or_else(|| wire::invalid_data("Expected a playback command"))?;
                if command == "ERROR" {
                    return Ok(Message::Error(payload.to_owned()));
                }
                let id = RunId {
                    run_id: payload
                        .parse()
                        .map_err(|_| wire::invalid_data("Invalid run ID"))?,
                };
                match command {
                    "PLAYING" => Ok(Message::Playing(id)),
                    "PING" => Ok(Message::Ping(id)),
                    "PONG" => Ok(Message::Pong(id)),
                    "STOP" => Ok(Message::Stop(id)),
                    "FINISHED" => Ok(Message::Finished(id)),
                    _ => Err(wire::invalid_data("Unexpected playback command")),
                }
            }
        }
    }

    pub(super) fn write_control(
        &self,
        output: &mut impl Write,
        message: Message,
    ) -> io::Result<()> {
        if matches!(self, Self::Binary(_)) {
            return binary::write_frame(output, message);
        }
        let (command, id) = match message {
            Message::Playing(id) => ("PLAYING", id),
            Message::Ping(id) => ("PING", id),
            Message::Pong(id) => ("PONG", id),
            Message::Stop(id) => ("STOP", id),
            Message::Finished(id) => ("FINISHED", id),
            Message::Error(message) => return writeln!(output, "ERROR {message}"),
            _ => return Err(wire::invalid_data("Expected a playback command")),
        };
        writeln!(output, "{command} {}", id.run_id)
    }
}

fn connect(endpoint: SocketAddr) -> io::Result<(TcpStream, BufReader<TcpStream>)> {
    let stream = TcpStream::connect_timeout(&endpoint, TRANSFER_TIMEOUT).map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("Cannot connect to {endpoint}: {error}"),
        )
    })?;
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(TRANSFER_TIMEOUT))?;
    stream.set_write_timeout(Some(TRANSFER_TIMEOUT))?;
    let input = BufReader::new(stream.try_clone()?);
    Ok((stream, input))
}

fn read_binary(
    frames: &mut FrameReader,
    input: &mut impl BufRead,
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
