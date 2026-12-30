use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError};
use std::sync::Mutex;
use std::thread::{self, ScopedJoinHandle};
use std::time::{Duration, Instant};

use remote_studio_technology::protocol::{
    binary::{self, FrameReader, Message, OutputLevel},
    timed_out, TRANSFER_TIMEOUT,
};

const BINARY_POLL_INTERVAL: Duration = Duration::from_millis(50);
const ACCEPT_POLL_INTERVAL: Duration = Duration::from_millis(20);
const MAX_REQUEST_READERS: usize = 4;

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

struct Connection {
    stream: TcpStream,
    input: BufReader<TcpStream>,
    session: Session,
    peer: SocketAddr,
}

impl Connection {
    fn accept(mut stream: TcpStream, peer: SocketAddr, receiver_name: &str) -> io::Result<Self> {
        stream.set_nonblocking(false)?;
        stream.set_nodelay(true)?;
        stream.set_write_timeout(Some(TRANSFER_TIMEOUT))?;
        let mut input = BufReader::new(stream.try_clone()?);
        let session = Session::accept(&mut input, &mut stream, receiver_name)?;
        Ok(Self {
            stream,
            input,
            session,
            peer,
        })
    }

    fn report_error(&mut self, error: io::Error) {
        eprintln!("remote-studio: {}: {error}", self.peer);
        let _ = binary::write_frame(&mut self.stream, Message::Error(error.to_string()));
    }
}

pub(super) struct PendingRequest {
    connection: Connection,
    message: Message,
    deadline: Instant,
}

impl PendingRequest {
    pub(super) fn handle(
        self,
        handle: impl FnOnce(
            &mut TcpStream,
            &mut BufReader<TcpStream>,
            &mut Session,
            Message,
        ) -> io::Result<()>,
    ) {
        let Self {
            mut connection,
            message,
            deadline,
        } = self;
        // Do not apply changes from requests that timed out while waiting in line.
        let result = if Instant::now() >= deadline {
            Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Receiver request timed out waiting its turn",
            ))
        } else {
            handle(
                &mut connection.stream,
                &mut connection.input,
                &mut connection.session,
                message,
            )
        };
        if let Err(error) = result {
            connection.report_error(error);
        }
    }
}

pub(super) fn accept_requests(
    listener: &TcpListener,
    receiver_name: &str,
    output_level: &Mutex<OutputLevel>,
    pending: SyncSender<PendingRequest>,
    stopping: &AtomicBool,
) -> io::Result<()> {
    thread::scope(|scope| {
        let mut readers = Vec::<ScopedJoinHandle<'_, ()>>::new();
        while !stopping.load(Ordering::Relaxed) {
            readers.retain(|reader| !reader.is_finished());
            if readers.len() >= MAX_REQUEST_READERS {
                thread::sleep(ACCEPT_POLL_INTERVAL);
                continue;
            }
            match listener.accept() {
                Ok((stream, peer)) => {
                    let pending = &pending;
                    readers.push(scope.spawn(move || {
                        let mut connection = match Connection::accept(stream, peer, receiver_name) {
                            Ok(connection) => connection,
                            Err(error) => {
                                eprintln!("remote-studio: {peer}: {error}");
                                return;
                            }
                        };
                        match connection.session.read_request(&mut connection.input) {
                            Ok(message) if !stopping.load(Ordering::Relaxed) => {
                                route_request(connection, message, output_level, pending);
                            }
                            Ok(_) => {
                                connection.report_error(io::Error::other("Receiver is closing"))
                            }
                            Err(error) => connection.report_error(error),
                        }
                    }));
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(ACCEPT_POLL_INTERVAL);
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    })
}

fn route_request(
    mut connection: Connection,
    message: Message,
    output_level: &Mutex<OutputLevel>,
    pending: &SyncSender<PendingRequest>,
) {
    if matches!(message, Message::GetOutputLevel(_)) {
        let level = *output_level.lock().unwrap();
        if let Err(error) = binary::write_frame(&mut connection.stream, Message::OutputLevel(level))
        {
            connection.report_error(error);
        }
        return;
    }

    // Waiting for playback or an AIFF transfer belongs to the serial worker,
    // not to a connection reader that could otherwise answer a level request.
    let request = PendingRequest {
        connection,
        message,
        deadline: Instant::now() + TRANSFER_TIMEOUT,
    };
    match pending.try_send(request) {
        Ok(()) => {}
        Err(TrySendError::Full(mut request)) => {
            request
                .connection
                .report_error(io::Error::other("Receiver is busy"));
        }
        Err(TrySendError::Disconnected(mut request)) => {
            request
                .connection
                .report_error(io::Error::other("Receiver is closing"));
        }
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
            binary::{OutputLevel, ParametersSet, RunId},
            TimedEvent,
        },
    };
    use std::net::TcpListener;

    #[test]
    fn answers_separate_level_queries_while_playback_is_active() {
        struct StopListener<'a>(&'a AtomicBool);

        impl Drop for StopListener<'_> {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Relaxed);
            }
        }

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let endpoint = listener.local_addr().unwrap();
        let level = OutputLevel {
            left_peak: 0.625,
            right_peak: 0.25,
            end_frame: 4_800,
            sample_rate: 48_000,
        };
        let output_level = Mutex::new(level);
        let stopping = AtomicBool::new(false);
        let (pending, incoming) = std::sync::mpsc::sync_channel(1);
        thread::scope(|scope| {
            let stop = StopListener(&stopping);
            let acceptor = scope
                .spawn(|| accept_requests(&listener, "Studio", &output_level, pending, &stopping));
            let client = scope.spawn(|| {
                Client::connect(endpoint, "Sequencer")
                    .unwrap()
                    .play(&[TimedEvent {
                        timestamp_us: 0,
                        midi: [0x90, 60, 96],
                    }])
                    .unwrap()
            });
            let request = incoming.recv_timeout(TRANSFER_TIMEOUT).unwrap();
            let (started, playing) = std::sync::mpsc::channel();
            let (finish, wait_for_finish) = std::sync::mpsc::channel();
            let playback = scope.spawn(move || {
                request.handle(|stream, _, _, message| {
                    let Message::Play(play) = message else {
                        panic!("Expected play request");
                    };
                    let id = RunId {
                        run_id: play.run_id,
                    };
                    binary::write_frame(stream, Message::Playing(id))?;
                    started.send(()).unwrap();
                    wait_for_finish.recv_timeout(TRANSFER_TIMEOUT).unwrap();
                    binary::write_frame(stream, Message::Finished(id))
                });
            });
            playing.recv_timeout(TRANSFER_TIMEOUT).unwrap();

            for _ in 0..2 {
                let received = Client::connect(endpoint, "Meter")
                    .unwrap()
                    .get_output_level()
                    .unwrap();
                assert_eq!(received, level);
            }
            assert!(!playback.is_finished());
            assert!(matches!(
                incoming.try_recv(),
                Err(std::sync::mpsc::TryRecvError::Empty)
            ));
            finish.send(()).unwrap();
            client.join().unwrap();
            playback.join().unwrap();
            drop(stop);
            acceptor.join().unwrap().unwrap();
        });
    }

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
            assert!(!play.report_output_levels);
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
    fn receives_output_levels_during_playback_and_polls_for_the_tail() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = listener.local_addr().unwrap();
        let during = OutputLevel {
            left_peak: 1.1,
            right_peak: 0.5,
            end_frame: 4_800,
            sample_rate: 48_000,
        };
        let tail = OutputLevel {
            left_peak: 0.1,
            right_peak: 0.05,
            end_frame: 9_600,
            ..during
        };
        let receiver = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut input = BufReader::new(stream.try_clone().unwrap());
            let mut session = Session::accept(&mut input, &mut stream, "Studio").unwrap();
            let Message::Play(play) = session.read_request(&mut input).unwrap() else {
                panic!("Expected play request");
            };
            assert!(play.report_output_levels);
            let id = RunId {
                run_id: play.run_id,
            };
            binary::write_frame(&mut stream, Message::Playing(id)).unwrap();
            binary::write_frame(&mut stream, Message::OutputLevel(during)).unwrap();
            binary::write_frame(&mut stream, Message::Finished(id)).unwrap();
            drop(input);
            drop(stream);

            let (mut stream, _) = listener.accept().unwrap();
            let mut input = BufReader::new(stream.try_clone().unwrap());
            let mut session = Session::accept(&mut input, &mut stream, "Studio").unwrap();
            assert!(matches!(
                session.read_request(&mut input).unwrap(),
                Message::GetOutputLevel(_)
            ));
            binary::write_frame(&mut stream, Message::OutputLevel(tail)).unwrap();
        });
        let client = Client::connect(endpoint, "Sequencer").unwrap();
        assert!(client.supports_output_levels());
        let mut received = Vec::new();
        client
            .play_with_output_levels(
                &[TimedEvent {
                    timestamp_us: 0,
                    midi: [0x90, 60, 96],
                }],
                |level| received.push(level),
            )
            .unwrap();
        assert_eq!(received, [during]);
        let received_tail = Client::connect(endpoint, "Sequencer")
            .unwrap()
            .get_output_level()
            .unwrap();
        assert_eq!(received_tail, tail);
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
                output_levels: false,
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
