use std::io::{self, BufReader};
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

use remote_studio_technology::protocol::{
    self as wire,
    binary::{self, Message, Play, RunId},
    TimedEvent, TRANSFER_TIMEOUT,
};

use super::connection::Session;

const POLL_INTERVAL: Duration = Duration::from_millis(50);
const PING_INTERVAL: Duration = Duration::from_secs(1);

pub(super) fn play(endpoint: SocketAddr, events: &[TimedEvent]) -> io::Result<()> {
    let id = RunId { run_id: 1 };
    let (mut session, mut stream, mut input) = Session::connect(endpoint)?;
    let request = Play::from_midi(id.run_id, events)?;
    binary::write_frame(&mut stream, Message::Play(request))?;

    let deadline = Instant::now() + TRANSFER_TIMEOUT;
    loop {
        match session.read_control(&mut input, deadline) {
            Ok(Message::Playing(run)) if run == id => break,
            Ok(reply) => return Err(remote_error(reply)),
            Err(error) if wire::timed_out(&error) && Instant::now() < deadline => continue,
            Err(error) => return Err(error),
        }
    }
    // Play::from_midi has validated that the event list is nonempty.
    let duration = Duration::from_micros(events.last().unwrap().timestamp_us);
    wait_for_finish(&mut stream, &mut input, &mut session, id, duration)
}

fn wait_for_finish(
    stream: &mut TcpStream,
    input: &mut BufReader<TcpStream>,
    session: &mut Session,
    id: RunId,
    duration: Duration,
) -> io::Result<()> {
    stream.set_read_timeout(Some(POLL_INTERVAL))?;
    let now = Instant::now();
    let deadline = now + duration + TRANSFER_TIMEOUT;
    let mut heartbeat_deadline = now + TRANSFER_TIMEOUT;
    let mut ping_at = now + PING_INTERVAL;
    loop {
        match session.read_control(input, deadline.min(heartbeat_deadline)) {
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
            binary::write_frame(stream, Message::Ping(id))?;
            ping_at = now + PING_INTERVAL;
        }
    }
}

fn remote_error(reply: Message) -> io::Error {
    match reply {
        Message::Error(message) => io::Error::other(message),
        _ => wire::invalid_data(format!("Unexpected receiver reply: {reply:?}")),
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
            let mut session = Session::accept(&mut input, &mut stream).unwrap();
            let (run_id, received) = session.read_run(&mut input).unwrap();
            assert_eq!(received, events);
            let id = RunId { run_id };
            binary::write_frame(&mut stream, Message::Playing(id)).unwrap();
            let deadline = Instant::now() + TRANSFER_TIMEOUT;
            loop {
                match session.read_control(&mut input, deadline) {
                    Err(error) if wire::timed_out(&error) && Instant::now() < deadline => continue,
                    ping => {
                        assert_eq!(ping.unwrap(), Message::Ping(id));
                        break;
                    }
                }
            }
            binary::write_frame(&mut stream, Message::Pong(id)).unwrap();
            binary::write_frame(&mut stream, Message::Finished(id)).unwrap();
        });
        play(endpoint, &events).unwrap();
        receiver.join().unwrap();
    }

    #[test]
    fn receiver_sends_version_error_after_the_preface() {
        use std::io::Write;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        client.set_read_timeout(Some(TRANSFER_TIMEOUT)).unwrap();
        let (mut receiver, _) = listener.accept().unwrap();
        let mut receiver_input = BufReader::new(receiver.try_clone().unwrap());

        client.write_all(binary::PREFACE).unwrap();
        binary::write_frame(
            &mut client,
            Message::Hello(binary::Hello {
                protocol_version: 4,
                name: "klavier".to_owned(),
            }),
        )
        .unwrap();
        assert!(Session::accept(&mut receiver_input, &mut receiver).is_err());

        let mut client_input = BufReader::new(client);
        let deadline = Instant::now() + TRANSFER_TIMEOUT;
        binary::read_preface(&mut client_input, deadline).unwrap();
        let error = binary::FrameReader::default()
            .read(&mut client_input, deadline, binary::MAX_CONTROL_BYTES)
            .unwrap();
        assert_eq!(
            error,
            Message::Error("CLIENT_PROTOCOL_TOO_NEW client=4 receiver=3".to_owned())
        );
    }
}
