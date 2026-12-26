use std::io::{self, BufRead, BufReader, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

use remote_studio_technology::protocol::{
    self as wire,
    binary::{self, FrameReader, Message},
    TimedEvent, TRANSFER_TIMEOUT,
};

const BINARY_POLL_INTERVAL: Duration = Duration::from_millis(50);

pub(super) struct Session(FrameReader);

impl Session {
    pub(super) fn accept(
        input: &mut BufReader<TcpStream>,
        output: &mut TcpStream,
        receiver_name: &str,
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
        binary::write_frame(output, binary::hello(receiver_name))?;
        Ok(Self(frames))
    }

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

#[cfg(test)]
mod tests {
    use super::*;
    use remote_studio_technology::{client::Client, protocol::binary::RunId};
    use std::net::TcpListener;

    #[test]
    fn sends_a_run_and_keeps_the_connection_alive_until_finished() {
        let name = "第1スタジオ Piano";
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("localhost:{}", listener.local_addr().unwrap().port());
        let events = [TimedEvent {
            timestamp_us: 1_500_000,
            midi: [0x80, 60, 0],
        }];
        let receiver = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut input = BufReader::new(stream.try_clone().unwrap());
            let mut session = Session::accept(&mut input, &mut stream, name).unwrap();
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
        let client = Client::connect(endpoint.as_str(), "Klavier").unwrap();
        assert_eq!(client.receiver_name(), name);
        client.play(&events).unwrap();
        receiver.join().unwrap();
    }

    #[test]
    fn receiver_sends_version_error_after_the_preface() {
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
        assert!(Session::accept(&mut receiver_input, &mut receiver, "Studio Piano").is_err());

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
