use std::error::Error;
use std::fs::File;
use std::io::{self, BufReader, IsTerminal, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use remote_studio_technology::protocol::{
    self as wire,
    binary::{self, Message, RunId},
    TRANSFER_TIMEOUT,
};

use super::audio::{Audio, OpenedAudio};
use super::connection::{accept_requests, send_recording, PendingRequest, Session};
use super::discovery::Discovery;
use super::instrument::InstrumentRequest;
use super::preset_changes::PresetChanges;
use super::recording::Recordings;
use super::{preset, terminal, ServeOptions};

const POLL_INTERVAL: Duration = Duration::from_millis(20);
const MAX_PENDING_REQUESTS: usize = 4;

pub(super) fn serve(
    address: SocketAddr,
    plugin: &Path,
    preset_path: Option<&Path>,
    options: ServeOptions<'_>,
    output: &mut File,
) -> Result<(), Box<dyn Error>> {
    let name = options.name;
    let receiver_name = name.unwrap_or("remote-studio-receiver");
    let interactive = io::stdin().is_terminal() && output.is_terminal();
    if !interactive {
        eprintln!("remote-studio: local recording keys require an interactive terminal");
    }
    let (load_preset, save_preset) = match (preset_path, options.show_editor) {
        (Some(path), true) => {
            let (load, save) = preset::open_for_editing(path)
                .map_err(|error| format!("Cannot open preset {}: {error}", path.display()))?;
            if load.is_none() {
                writeln!(
                    output,
                    "Close the editor or press Ctrl+C in the receiver terminal to create preset {}",
                    save.display()
                )?;
                output.flush()?;
            }
            (load, Some(save))
        }
        _ => (preset_path, None),
    };
    let OpenedAudio {
        mut audio,
        mut editor,
        plugin,
        recordings,
        clip_episodes,
    } = Audio::open(plugin, load_preset, &options, output)?;
    let listener = TcpListener::bind(address)?;
    listener.set_nonblocking(true)?;
    let endpoint = listener.local_addr()?;
    println!("Listening on {endpoint}");
    let advertisement = if endpoint.ip().is_loopback() {
        None
    } else {
        Discovery::advertise(endpoint, name)
            .map_err(|error| {
                eprintln!("remote-studio: cannot advertise receiver via mDNS: {error}")
            })
            .ok()
    };

    let stopping = AtomicBool::new(false);
    let recordings = Mutex::new(recordings);
    std::thread::scope(|scope| -> Result<(), Box<dyn Error>> {
        let stopping = &stopping;
        let recordings = &recordings;
        scope.spawn(move || {
            while !stopping.load(Ordering::Relaxed) {
                recordings.lock().unwrap().drain();
                std::thread::sleep(POLL_INTERVAL);
            }
        });
        let terminal_output = &mut *output;
        let terminal = scope.spawn(move || {
            if let Err(error) = terminal::run(
                recordings,
                interactive,
                &clip_episodes,
                stopping,
                terminal_output,
            ) {
                eprintln!("remote-studio: terminal: {error}");
            }
        });
        let (requests, controls) = mpsc::channel::<InstrumentRequest>();
        let (pending, incoming) = mpsc::sync_channel(MAX_PENDING_REQUESTS);
        let listener_ref = &listener;
        let output_level = audio.output_level_reader();
        let acceptor = scope.spawn(move || {
            accept_requests(
                listener_ref,
                receiver_name,
                &output_level,
                pending,
                stopping,
            )
        });
        let audio_ref = &mut audio;
        let worker = scope.spawn(move || {
            serve_loop(
                incoming,
                &mut Server {
                    audio: audio_ref,
                    recordings,
                    stopping,
                    requests: &requests,
                },
            )
        });
        let mut changes = PresetChanges::new();
        let editor_result = if let Some(editor) = &mut editor {
            editor.run(
                || worker.is_finished() || acceptor.is_finished(),
                &mut changes,
                |changes| {
                    if let Ok(request) = controls.try_recv() {
                        request.service(&plugin, changes);
                    }
                },
            )
        } else {
            while !worker.is_finished() && !acceptor.is_finished() {
                if let Ok(request) = controls.recv_timeout(POLL_INTERVAL) {
                    request.service(&plugin, &mut changes);
                }
            }
            Ok(())
        };
        stopping.store(true, Ordering::Relaxed);
        drop(controls);
        let server_result = worker.join().map_err(|_| "Receiver thread stopped");
        let accept_result = acceptor.join().map_err(|_| "Receiver listener stopped");
        terminal.join().map_err(|_| "Terminal thread stopped")?;
        editor_result?;
        server_result??;
        accept_result??;
        Ok(())
    })?;

    if let (Some(path), Some(editor)) = (save_preset, editor) {
        audio.check()?;
        drop(advertisement);
        drop(listener);
        drop(audio);
        let stdin = io::stdin();
        preset::save(
            &path,
            |path| editor.save_vstpreset(path),
            interactive.then(|| stdin.lock()),
            output,
        )
        .map_err(|error| format!("Cannot save preset {}: {error}", path.display()))?;
    }
    Ok(())
}

struct Server<'a> {
    audio: &'a mut Audio,
    recordings: &'a Mutex<Recordings>,
    stopping: &'a AtomicBool,
    requests: &'a Sender<InstrumentRequest>,
}

fn serve_loop(incoming: mpsc::Receiver<PendingRequest>, server: &mut Server<'_>) -> io::Result<()> {
    while !server.stopping.load(Ordering::Relaxed) {
        server.audio.check()?;
        match incoming.recv_timeout(POLL_INTERVAL) {
            Ok(request) => {
                request.handle(|stream, input, session, message| {
                    serve_session(stream, input, session, message, server)
                });
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    Ok(())
}

fn serve_session(
    stream: &mut TcpStream,
    input: &mut BufReader<TcpStream>,
    session: &mut Session,
    request: Message,
    server: &mut Server<'_>,
) -> io::Result<()> {
    if server.stopping.load(Ordering::Relaxed) {
        return Err(io::Error::other("Receiver is closing"));
    }
    let (id, events, report_output_levels) = match request {
        Message::StartRecording(id) => {
            id.validate()?;
            server
                .recordings
                .lock()
                .unwrap()
                .start_remote(id.id.clone())?;
            return binary::write_frame(stream, Message::RecordingStarted(id));
        }
        Message::StopRecording(id) => {
            id.validate()?;
            let mut file = server.recordings.lock().unwrap().stop_remote(&id.id)?;
            let byte_len = file.metadata()?.len();
            return send_recording(stream, &mut file, byte_len, server.stopping);
        }
        Message::Play(play) => {
            if !play.expected_class_id.is_empty()
                && !server
                    .audio
                    .class_id()
                    .eq_ignore_ascii_case(&play.expected_class_id)
            {
                return Err(wire::invalid_data(format!(
                    "VST3_CLASS_MISMATCH expected={} connected={}",
                    play.expected_class_id,
                    server.audio.class_id(),
                )));
            }
            let report_output_levels = play.report_output_levels;
            let (id, events) = play.into_midi()?;
            (id, events, report_output_levels)
        }
        Message::GetParameters(_) | Message::GetPreset(_) => {
            return binary::write_frame(stream, request_instrument(server.requests, request)?);
        }
        Message::SetParameters(_) | Message::SetPreset(_) => {
            let reply = request_instrument(server.requests, request)?;
            server.audio.wait_for_next_block(server.stopping)?;
            return binary::write_frame(stream, reply);
        }
        _ => {
            return Err(wire::invalid_data(
                "Expected play, parameter, preset, or recording request",
            ))
        }
    };
    stream.set_read_timeout(Some(POLL_INTERVAL))?;

    let cancel = server.audio.start(id, events)?;
    let id = RunId { run_id: id };
    let result = wait_for_client(
        stream,
        input,
        session,
        server.audio,
        id,
        server.stopping,
        report_output_levels,
    );
    if !matches!(result, Ok(true)) {
        // Stop, protocol error and disconnect all release the same run. Wait for
        // the audio callback to process the releases before starting a new run.
        cancel.store(true, Ordering::Relaxed);
        let deadline = Instant::now() + TRANSFER_TIMEOUT;
        while !server.audio.finished()? {
            if Instant::now() >= deadline {
                server.audio.fail();
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Audio did not acknowledge stop",
                ));
            }
            std::thread::sleep(POLL_INTERVAL);
        }
    }
    result?;
    binary::write_frame(stream, Message::Finished(id))
}

fn request_instrument(
    requests: &Sender<InstrumentRequest>,
    message: Message,
) -> io::Result<Message> {
    let (reply, result) = mpsc::channel();
    requests
        .send(InstrumentRequest {
            message,
            reply,
            deadline: Instant::now() + TRANSFER_TIMEOUT,
        })
        .map_err(|_| io::Error::other("Receiver is closing"))?;
    result
        .recv_timeout(TRANSFER_TIMEOUT)
        .map_err(|error| match error {
            mpsc::RecvTimeoutError::Timeout => {
                io::Error::new(io::ErrorKind::TimedOut, "Instrument request timed out")
            }
            mpsc::RecvTimeoutError::Disconnected => io::Error::other("Receiver is closing"),
        })?
}

fn wait_for_client(
    stream: &mut TcpStream,
    input: &mut BufReader<TcpStream>,
    session: &mut Session,
    audio: &mut Audio,
    id: RunId,
    stopping: &AtomicBool,
    report_output_levels: bool,
) -> io::Result<bool> {
    binary::write_frame(stream, Message::Playing(id))?;
    let mut deadline = Instant::now() + TRANSFER_TIMEOUT;
    let mut last_reported_frame = if report_output_levels {
        audio.output_level().end_frame
    } else {
        0
    };
    loop {
        if audio.finished()? {
            return Ok(true);
        }
        if stopping.load(Ordering::Relaxed) {
            return Ok(false);
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Client stopped responding",
            ));
        }
        if report_output_levels {
            let level = audio.output_level();
            if level.end_frame > last_reported_frame {
                binary::write_frame(stream, Message::OutputLevel(level))?;
                last_reported_frame = level.end_frame;
            }
        }
        match session.read_control(input, deadline) {
            Ok(Message::Stop(run)) if run == id => return Ok(false),
            Ok(Message::Stop(_)) => {} // A delayed stop must not release a different run.
            Ok(Message::Ping(run)) if run == id => {
                binary::write_frame(stream, Message::Pong(id))?;
                deadline = Instant::now() + TRANSFER_TIMEOUT;
            }
            Ok(_) => return Err(wire::invalid_data("Unexpected playback command")),
            Err(error) if wire::timed_out(&error) => {}
            Err(error) => return Err(error),
        }
    }
}
