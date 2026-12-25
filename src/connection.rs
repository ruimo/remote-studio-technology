use std::io::{self, BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

#[cfg(any(test, all(target_os = "macos", feature = "audio")))]
use remote_studio_technology::protocol::TimedEvent;
use remote_studio_technology::protocol::{
    self as wire,
    binary::{self, FrameReader, Message},
    TRANSFER_TIMEOUT,
};

const BINARY_POLL_INTERVAL: Duration = Duration::from_millis(50);

pub(super) struct Session(FrameReader);

impl Session {
    pub(super) fn connect(
        endpoint: SocketAddr,
    ) -> io::Result<(Self, TcpStream, BufReader<TcpStream>)> {
        let (mut output, mut input) = connect(endpoint)?;
        output.write_all(binary::PREFACE)?;

        let deadline = Instant::now() + TRANSFER_TIMEOUT;
        output.set_read_timeout(Some(BINARY_POLL_INTERVAL))?;
        binary::read_preface(&mut input, deadline)?;
        binary::write_frame(&mut output, binary::hello("remote-studio-client"))?;
        let mut frames = FrameReader::default();
        let hello = read_binary(&mut frames, &mut input, deadline, binary::MAX_CONTROL_BYTES)?;
        binary::validate_hello(hello)?;
        Ok((Self(frames), output, input))
    }

    #[cfg(any(test, all(target_os = "macos", feature = "audio")))]
    pub(super) fn accept(
        input: &mut BufReader<TcpStream>,
        output: &mut TcpStream,
    ) -> io::Result<Self> {
        output.set_read_timeout(Some(BINARY_POLL_INTERVAL))?;
        let deadline = Instant::now() + TRANSFER_TIMEOUT;
        binary::read_preface(input, deadline)?;
        output.write_all(binary::PREFACE)?;

        let mut frames = FrameReader::default();
        if let Err(error) = read_binary(&mut frames, input, deadline, binary::MAX_CONTROL_BYTES)
            .and_then(binary::validate_client_hello)
        {
            let _ = binary::write_frame(output, Message::Error(error.to_string()));
            return Err(error);
        }
        binary::write_frame(output, binary::hello("remote-studio-receiver"))?;
        Ok(Self(frames))
    }

    #[cfg(any(test, all(target_os = "macos", feature = "audio")))]
    pub(super) fn read_run(
        &mut self,
        input: &mut BufReader<TcpStream>,
    ) -> io::Result<(u64, Vec<TimedEvent>)> {
        let deadline = Instant::now() + TRANSFER_TIMEOUT;
        match read_binary(&mut self.0, input, deadline, binary::MAX_FRAME_BYTES)? {
            Message::Play(play) => play.into_midi(),
            _ => Err(wire::invalid_data("Expected play request")),
        }
    }

    pub(super) fn read_control(
        &mut self,
        input: &mut impl BufRead,
        deadline: Instant,
    ) -> io::Result<Message> {
        self.0.read(input, deadline, binary::MAX_CONTROL_BYTES)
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
