use std::error::Error;
use std::fs::File;
use std::io::{self, BufReader, IsTerminal, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::time::{Duration, Instant};

use remote_studio_technology::protocol::{
    self as wire,
    binary::{self, Message, RunId},
    TRANSFER_TIMEOUT,
};

use super::audio::{Audio, OpenedAudio};
use super::connection::Session;
use super::discovery::Discovery;
use super::instrument::InstrumentRequest;
use super::preset_changes::PresetChanges;
use super::{preset, terminal, ServeOptions};

const POLL_INTERVAL: Duration = Duration::from_millis(20);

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
        eprintln!("remote-studio: recording controls require an interactive terminal");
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
        recorder,
        clip_episodes,
    } = Audio::open(plugin, load_preset, &options, interactive, output)?;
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
    std::thread::scope(|scope| -> Result<(), Box<dyn Error>> {
        let stopping = &stopping;
        let terminal_output = &mut *output;
        let terminal = scope.spawn(move || {
            if let Err(error) = terminal::run(recorder, &clip_episodes, stopping, terminal_output) {
                eprintln!("remote-studio: terminal: {error}");
            }
        });
        let (requests, controls) = mpsc::channel::<InstrumentRequest>();
        let listener_ref = &listener;
        let audio_ref = &mut audio;
        let worker = scope
            .spawn(move || serve_loop(listener_ref, audio_ref, stopping, receiver_name, &requests));
        let mut changes = PresetChanges::new();
        let editor_result = if let Some(editor) = &mut editor {
            editor.run(
                || worker.is_finished(),
                &mut changes,
                |changes| {
                    if let Ok(request) = controls.try_recv() {
                        request.service(&plugin, changes);
                    }
                },
            )
        } else {
            while !worker.is_finished() {
                if let Ok(request) = controls.recv_timeout(POLL_INTERVAL) {
                    request.service(&plugin, &mut changes);
                }
            }
            Ok(())
        };
        stopping.store(true, Ordering::Relaxed);
        drop(controls);
        let server_result = worker.join().map_err(|_| "Receiver thread stopped");
        terminal.join().map_err(|_| "Terminal thread stopped")?;
        editor_result?;
        server_result??;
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

fn serve_loop(
    listener: &TcpListener,
    audio: &mut Audio,
    stopping: &AtomicBool,
    receiver_name: &str,
    requests: &Sender<InstrumentRequest>,
) -> io::Result<()> {
    while !stopping.load(Ordering::Relaxed) {
        audio.check()?;
        match listener.accept() {
            Ok((mut stream, peer)) => {
                if let Err(error) =
                    serve_client(&mut stream, audio, stopping, receiver_name, requests)
                {
                    eprintln!("remote-studio: {peer}: {error}");
                }
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(POLL_INTERVAL);
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn serve_client(
    stream: &mut TcpStream,
    audio: &mut Audio,
    stopping: &AtomicBool,
    receiver_name: &str,
    requests: &Sender<InstrumentRequest>,
) -> io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(TRANSFER_TIMEOUT))?;
    stream.set_write_timeout(Some(TRANSFER_TIMEOUT))?;
    let mut input = BufReader::new(stream.try_clone()?);
    let mut session = Session::accept(&mut input, stream, receiver_name)?;
    let result = serve_session(stream, &mut input, &mut session, audio, stopping, requests);
    if let Err(error) = &result {
        let _ = binary::write_frame(stream, Message::Error(error.to_string()));
    }
    result
}

fn serve_session(
    stream: &mut TcpStream,
    input: &mut BufReader<TcpStream>,
    session: &mut Session,
    audio: &mut Audio,
    stopping: &AtomicBool,
    requests: &Sender<InstrumentRequest>,
) -> io::Result<()> {
    let request = session.read_request(input)?;
    if stopping.load(Ordering::Relaxed) {
        return Err(io::Error::other("Receiver is closing"));
    }
    let (id, events) = match request {
        Message::Play(play) => {
            if !play.expected_class_id.is_empty()
                && !audio
                    .class_id()
                    .eq_ignore_ascii_case(&play.expected_class_id)
            {
                return Err(wire::invalid_data(format!(
                    "VST3_CLASS_MISMATCH expected={} connected={}",
                    play.expected_class_id,
                    audio.class_id(),
                )));
            }
            play.into_midi()?
        }
        Message::GetParameters(_) | Message::GetPreset(_) => {
            return binary::write_frame(stream, request_instrument(requests, request)?);
        }
        Message::SetParameters(_) | Message::SetPreset(_) => {
            let reply = request_instrument(requests, request)?;
            audio.wait_for_next_block(stopping)?;
            return binary::write_frame(stream, reply);
        }
        _ => {
            return Err(wire::invalid_data(
                "Expected play, parameter, or preset request",
            ))
        }
    };
    stream.set_read_timeout(Some(POLL_INTERVAL))?;

    let cancel = audio.start(id, events)?;
    let id = RunId { run_id: id };
    let result = wait_for_client(stream, input, session, audio, id, stopping);
    if !matches!(result, Ok(true)) {
        // Stop, protocol error and disconnect all release the same run. Wait for
        // the audio callback to process the releases before accepting a new run.
        cancel.store(true, Ordering::Relaxed);
        let deadline = Instant::now() + TRANSFER_TIMEOUT;
        while !audio.finished()? {
            if Instant::now() >= deadline {
                audio.fail();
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
) -> io::Result<bool> {
    binary::write_frame(stream, Message::Playing(id))?;
    let mut deadline = Instant::now() + TRANSFER_TIMEOUT;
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
