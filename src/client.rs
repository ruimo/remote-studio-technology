use std::io::{self, BufReader, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

use remote_studio_technology::protocol::{self as wire, ControlLine, TimedEvent, TRANSFER_TIMEOUT};

const POLL_INTERVAL: Duration = Duration::from_millis(50);
const PING_INTERVAL: Duration = Duration::from_secs(1);

pub(super) fn play(endpoint: SocketAddr, events: &[TimedEvent]) -> io::Result<()> {
    const RUN_ID: u64 = 1;
    let mut stream = TcpStream::connect_timeout(&endpoint, TRANSFER_TIMEOUT).map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("Cannot connect to {endpoint}: {error}"),
        )
    })?;
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(TRANSFER_TIMEOUT))?;
    stream.set_write_timeout(Some(TRANSFER_TIMEOUT))?;
    let mut input = BufReader::new(stream.try_clone()?);
    wire::client_handshake(&mut input, &mut stream)?;
    wire::write_run(&mut stream, RUN_ID, events)?;

    let mut line = ControlLine::default();
    let reply = line.read(&mut input, Instant::now() + TRANSFER_TIMEOUT)?;
    if reply != format!("PLAYING {RUN_ID}") {
        return Err(remote_error(&reply));
    }
    // write_run has validated that the event list is nonempty.
    let duration = Duration::from_micros(events.last().unwrap().timestamp_us);
    wait_for_finish(&mut stream, &mut input, line, RUN_ID, duration)
}

fn wait_for_finish(
    stream: &mut TcpStream,
    input: &mut BufReader<TcpStream>,
    mut line: ControlLine,
    id: u64,
    duration: Duration,
) -> io::Result<()> {
    stream.set_read_timeout(Some(POLL_INTERVAL))?;
    let finished = format!("FINISHED {id}");
    let pong = format!("PONG {id}");
    let now = Instant::now();
    let deadline = now + duration + TRANSFER_TIMEOUT;
    let mut heartbeat_deadline = now + TRANSFER_TIMEOUT;
    let mut ping_at = now + PING_INTERVAL;
    loop {
        match line.read(input, deadline.min(heartbeat_deadline)) {
            Ok(reply) if reply == finished => return Ok(()),
            Ok(reply) if reply == pong => heartbeat_deadline = Instant::now() + TRANSFER_TIMEOUT,
            Ok(reply) => return Err(remote_error(&reply)),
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
            writeln!(stream, "PING {id}")?;
            ping_at = now + PING_INTERVAL;
        }
    }
}

fn remote_error(reply: &str) -> io::Error {
    match reply.strip_prefix("ERROR ") {
        Some(message) => io::Error::other(message.to_owned()),
        None => wire::invalid_data(format!("Unexpected receiver reply: {reply}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn sends_a_run_and_keeps_the_connection_alive_until_finished() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = listener.local_addr().unwrap();
        let events = [TimedEvent {
            timestamp_us: 1_500_000,
            midi: [0x80, 60, 0],
        }];
        let receiver = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(TRANSFER_TIMEOUT)).unwrap();
            let mut input = BufReader::new(stream.try_clone().unwrap());
            wire::server_handshake(&mut input, &mut stream).unwrap();
            let (id, received) = wire::read_run(&mut input).unwrap();
            assert_eq!(received, events);
            writeln!(stream, "PLAYING {id}").unwrap();
            let ping = ControlLine::default()
                .read(&mut input, Instant::now() + TRANSFER_TIMEOUT)
                .unwrap();
            assert_eq!(ping, format!("PING {id}"));
            writeln!(stream, "PONG {id}\nFINISHED {id}").unwrap();
        });
        play(endpoint, &events).unwrap();
        receiver.join().unwrap();
    }
}
