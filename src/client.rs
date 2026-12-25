use std::io::{self, BufReader};
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

use remote_studio_technology::protocol::{
    self as wire,
    binary::{Message, RunId},
    TimedEvent, TRANSFER_TIMEOUT,
};

use super::connection::Session;

const POLL_INTERVAL: Duration = Duration::from_millis(50);
const PING_INTERVAL: Duration = Duration::from_secs(1);

pub(super) fn play(endpoint: SocketAddr, events: &[TimedEvent]) -> io::Result<()> {
    let id = RunId { run_id: 1 };
    let (mut session, mut stream, mut input) = Session::connect(endpoint)?;
    session.write_run(&mut stream, id.run_id, events)?;

    let deadline = Instant::now() + TRANSFER_TIMEOUT;
    loop {
        match session.read_control(&mut input, deadline) {
            Ok(Message::Playing(run)) if run == id => break,
            Ok(reply) => return Err(remote_error(reply)),
            Err(error) if wire::timed_out(&error) && Instant::now() < deadline => continue,
            Err(error) => return Err(error),
        }
    }
    // write_run has validated that the event list is nonempty.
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
            session.write_control(stream, Message::Ping(id))?;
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
    use std::io::Write;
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
            let mut session = Session::detect(&mut input).unwrap();
            assert!(matches!(session, Session::Binary(_)));
            session.receive_hello(&mut input, &mut stream).unwrap();
            let (run_id, received) = session.read_run(&mut input).unwrap();
            assert_eq!(received, events);
            let id = RunId { run_id };
            session
                .write_control(&mut stream, Message::Playing(id))
                .unwrap();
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
            session
                .write_control(&mut stream, Message::Pong(id))
                .unwrap();
            session
                .write_control(&mut stream, Message::Finished(id))
                .unwrap();
        });
        play(endpoint, &events).unwrap();
        receiver.join().unwrap();
    }

    #[test]
    fn retries_a_version_2_receiver_on_a_new_connection() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = listener.local_addr().unwrap();
        let events = [TimedEvent {
            timestamp_us: 0,
            midi: [0x90, 64, 96],
        }];
        let receiver = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(TRANSFER_TIMEOUT)).unwrap();
            let mut input = BufReader::new(stream.try_clone().unwrap());
            let error = wire::server_handshake(&mut input, &mut stream).unwrap_err();
            writeln!(stream, "ERROR {error}").unwrap();
            drop(input);
            drop(stream);

            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(TRANSFER_TIMEOUT)).unwrap();
            let mut input = BufReader::new(stream.try_clone().unwrap());
            wire::server_handshake(&mut input, &mut stream).unwrap();
            let (id, received) = wire::read_run(&mut input).unwrap();
            assert_eq!(received, events);
            writeln!(stream, "PLAYING {id}\nFINISHED {id}").unwrap();
        });
        play(endpoint, &events).unwrap();
        receiver.join().unwrap();
    }
}
