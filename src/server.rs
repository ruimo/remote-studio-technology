use std::error::Error;
use std::io::{self, BufReader};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use remote_studio_technology::protocol::{
    self as wire,
    binary::{self, Message, RunId},
    TRANSFER_TIMEOUT,
};

use super::audio::Audio;
use super::connection::Session;
use super::discovery::Discovery;
use super::ServeOptions;

const POLL_INTERVAL: Duration = Duration::from_millis(20);

pub(super) fn serve(
    address: SocketAddr,
    plugin: &Path,
    preset: Option<&Path>,
    options: ServeOptions<'_>,
) -> Result<(), Box<dyn Error>> {
    let name = options.name;
    let receiver_name = name.unwrap_or("remote-studio-receiver");
    let (mut audio, editor) = Audio::open(plugin, preset, options)?;
    let listener = TcpListener::bind(address)?;
    listener.set_nonblocking(true)?;
    let endpoint = listener.local_addr()?;
    println!("Listening on {endpoint}");
    let _advertisement = if endpoint.ip().is_loopback() {
        None
    } else {
        Discovery::advertise(endpoint, name)
            .map_err(|error| {
                eprintln!("remote-studio: cannot advertise receiver via mDNS: {error}")
            })
            .ok()
    };

    let stopping = AtomicBool::new(false);
    if let Some(mut editor) = editor {
        std::thread::scope(|scope| -> Result<(), Box<dyn Error>> {
            let worker =
                scope.spawn(|| serve_loop(&listener, &mut audio, &stopping, receiver_name));
            let editor_result = editor.run(|| worker.is_finished());
            stopping.store(true, Ordering::Relaxed);
            let server_result = worker.join().map_err(|_| "Receiver thread stopped")?;
            editor_result?;
            server_result?;
            Ok(())
        })
    } else {
        serve_loop(&listener, &mut audio, &stopping, receiver_name)?;
        Ok(())
    }
}

fn serve_loop(
    listener: &TcpListener,
    audio: &mut Audio,
    stopping: &AtomicBool,
    receiver_name: &str,
) -> io::Result<()> {
    while !stopping.load(Ordering::Relaxed) {
        audio.check()?;
        match listener.accept() {
            Ok((mut stream, peer)) => {
                if let Err(error) = serve_client(&mut stream, audio, stopping, receiver_name) {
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
) -> io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(TRANSFER_TIMEOUT))?;
    stream.set_write_timeout(Some(TRANSFER_TIMEOUT))?;
    let mut input = BufReader::new(stream.try_clone()?);
    let mut session = Session::accept(&mut input, stream, receiver_name)?;
    let result = serve_session(stream, &mut input, &mut session, audio, stopping);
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
) -> io::Result<()> {
    let (id, events) = session.read_run(input)?;
    if stopping.load(Ordering::Relaxed) {
        return Err(io::Error::other("Receiver is closing"));
    }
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
