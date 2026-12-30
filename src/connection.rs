use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use remote_studio_technology::protocol::{
    binary::{self, FrameReader, Message},
    timed_out, TRANSFER_TIMEOUT,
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
        binary::write_frame(output, binary::receiver_hello(receiver_name))?;
        Ok(Self(frames))
    }

    pub(super) fn read_request(&mut self, input: &mut BufReader<TcpStream>) -> io::Result<Message> {
        let deadline = Instant::now() + TRANSFER_TIMEOUT;
        read_binary(&mut self.0, input, deadline, binary::MAX_PRESET_FRAME_BYTES)
    }

    pub(super) fn read_control(
        &mut self,
        input: &mut impl BufRead,
        deadline: Instant,
    ) -> io::Result<Message> {
        self.0.read(input, deadline, binary::MAX_CONTROL_BYTES)
    }
}

pub(super) fn send_recording(
    output: &mut impl Write,
    input: &mut impl Read,
    byte_len: u64,
    stopping: &AtomicBool,
) -> io::Result<()> {
    binary::write_frame(
        output,
        Message::RecordingStopped(binary::RecordingStopped { byte_len }),
    )?;
    let mut remaining = byte_len;
    while remaining > 0 {
        if stopping.load(Ordering::Relaxed) {
            return Err(io::Error::other("Receiver is closing"));
        }
        let count = remaining.min(binary::RECORDING_CHUNK_BYTES as u64) as usize;
        let mut data = vec![0; count];
        input.read_exact(&mut data)?;
        binary::write_frame(
            output,
            Message::RecordingChunk(binary::RecordingChunk { data }),
        )?;
        remaining -= count as u64;
    }
    Ok(())
}

fn read_binary(
    frames: &mut FrameReader,
    input: &mut impl BufRead,
    deadline: Instant,
    max_bytes: usize,
) -> io::Result<Message> {
    loop {
        match frames.read(input, deadline, max_bytes) {
            Err(error) if timed_out(&error) && Instant::now() < deadline => {}
            result => return result,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use remote_studio_technology::{
        client::{Client, ParameterInfo, ParameterValue, Parameters, SetParameters},
        protocol::{
            binary::{ParametersSet, RunId},
            TimedEvent,
        },
    };
    use std::net::TcpListener;

    #[test]
    fn downloads_a_recording_across_multiple_frames_and_retries_after_a_disconnect() {
        use crate::recording::Recordings;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = listener.local_addr().unwrap();
        let receiver = std::thread::spawn(move || {
            let (mut capture, mut recordings) = Recordings::new(48_000.try_into().unwrap());
            let (mut stream, _) = listener.accept().unwrap();
            let mut input = BufReader::new(stream.try_clone().unwrap());
            let mut session = Session::accept(&mut input, &mut stream, "Studio").unwrap();
            let Message::StartRecording(id) = session.read_request(&mut input).unwrap() else {
                panic!("Expected recording start");
            };
            assert_eq!(id.id, "take-01");
            recordings.start_remote(id.id.clone()).unwrap();
            capture.push(&[0.5, -0.5].repeat(12_000));
            recordings.start_remote(id.id.clone()).unwrap(); // A retried start keeps the samples.
            assert!(recordings.stop_remote("other-take").is_err());
            binary::write_frame(&mut stream, Message::RecordingStarted(id.clone())).unwrap();
            drop(input);
            drop(stream);

            for truncate in [true, false] {
                let (mut stream, _) = listener.accept().unwrap();
                let mut input = BufReader::new(stream.try_clone().unwrap());
                let mut session = Session::accept(&mut input, &mut stream, "Studio").unwrap();
                assert_eq!(
                    session.read_request(&mut input).unwrap(),
                    Message::StopRecording(id.clone())
                );
                let mut file = recordings.stop_remote(&id.id).unwrap();
                let byte_len = file.metadata().unwrap().len();
                let stopping = AtomicBool::new(false);
                if truncate {
                    let mut incomplete = file.take(binary::RECORDING_CHUNK_BYTES as u64);
                    assert_eq!(
                        send_recording(&mut stream, &mut incomplete, byte_len, &stopping)
                            .unwrap_err()
                            .kind(),
                        io::ErrorKind::UnexpectedEof
                    );
                } else {
                    send_recording(&mut stream, &mut file, byte_len, &stopping).unwrap();
                }
            }
        });
        let client = Client::connect(endpoint, "Sequencer").unwrap();
        assert!(client.supports_aiff_recording());
        client.start_recording("take-01").unwrap();

        let mut incomplete = Vec::new();
        let error = Client::connect(endpoint, "Sequencer")
            .unwrap()
            .stop_recording("take-01", &mut incomplete)
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
        assert_eq!(incomplete.len(), binary::RECORDING_CHUNK_BYTES);

        let mut output = Vec::new();
        Client::connect(endpoint, "Sequencer")
            .unwrap()
            .stop_recording("take-01", &mut output)
            .unwrap();
        assert_eq!(&output[..4], b"FORM");
        assert_eq!(&output[8..12], b"AIFF");
        assert_eq!(&output[54..], &[0x40, 0, 0, 0xc0, 0, 0].repeat(12_000));
        assert!(output.starts_with(&incomplete));
        receiver.join().unwrap();
    }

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
            let Message::Play(play) = session.read_request(&mut input).unwrap() else {
                panic!("Expected play request");
            };
            let (run_id, received) = play.into_midi().unwrap();
            assert_eq!(received, events);
            let id = RunId { run_id };
            binary::write_frame(&mut stream, Message::Playing(id)).unwrap();
            let deadline = Instant::now() + TRANSFER_TIMEOUT;
            loop {
                match session.read_control(&mut input, deadline) {
                    Err(error) if timed_out(&error) && Instant::now() < deadline => continue,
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
    fn exchanges_instrument_parameters_on_separate_connections() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = listener.local_addr().unwrap();
        let receiver = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut input = BufReader::new(stream.try_clone().unwrap());
            let mut session = Session::accept(&mut input, &mut stream, "Studio").unwrap();
            assert!(matches!(
                session.read_request(&mut input).unwrap(),
                Message::GetParameters(_)
            ));
            // A typical instrument's full list is bigger than the 4 KiB control limit.
            let parameters = (0..300)
                .map(|id| ParameterInfo {
                    id,
                    name: format!("Instrument parameter {id}"),
                    normalized_value: 0.75,
                    ..Default::default()
                })
                .collect();
            binary::write_frame(
                &mut stream,
                Message::Parameters(Parameters {
                    class_id: "A1B2C3D4".into(),
                    instrument_name: "Piano".into(),
                    parameters,
                }),
            )
            .unwrap();

            let (mut stream, _) = listener.accept().unwrap();
            let mut input = BufReader::new(stream.try_clone().unwrap());
            let mut session = Session::accept(&mut input, &mut stream, "Studio").unwrap();
            let Message::SetParameters(update) = session.read_request(&mut input).unwrap() else {
                panic!("Expected parameter update");
            };
            assert_eq!(update.class_id, "A1B2C3D4");
            assert_eq!(
                update.values,
                [ParameterValue {
                    id: 0,
                    normalized_value: 0.25
                }]
            );
            binary::write_frame(&mut stream, Message::ParametersSet(ParametersSet {})).unwrap();
        });
        let parameters = Client::connect(endpoint, "Sequencer")
            .unwrap()
            .get_parameters()
            .unwrap();
        assert_eq!(parameters.parameters.len(), 300);
        assert_eq!(parameters.parameters[0].normalized_value, 0.75);
        Client::connect(endpoint, "Sequencer")
            .unwrap()
            .set_parameters(SetParameters {
                class_id: parameters.class_id,
                values: vec![ParameterValue {
                    id: 0,
                    normalized_value: 0.25,
                }],
            })
            .unwrap();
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
                vst3_presets: false,
                vst3_preset_changes: false,
                aiff_recording: false,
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
