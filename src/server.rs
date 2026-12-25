use std::error::Error;
use std::io::{self, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use remote_studio_technology::protocol::{self as wire, ControlLine, TRANSFER_TIMEOUT};

use super::audio::Audio;
use super::ServeOptions;

const POLL_INTERVAL: Duration = Duration::from_millis(20);

pub(super) fn serve(
    address: SocketAddr,
    plugin: &Path,
    preset: Option<&Path>,
    options: ServeOptions<'_>,
) -> Result<(), Box<dyn Error>> {
    let (mut audio, editor) = Audio::open(plugin, preset, options)?;
    let listener = TcpListener::bind(address)?;
    listener.set_nonblocking(true)?;
    println!("Listening on {}", listener.local_addr()?);

    let stopping = AtomicBool::new(false);
    if let Some(mut editor) = editor {
        std::thread::scope(|scope| -> Result<(), Box<dyn Error>> {
            let worker = scope.spawn(|| serve_loop(&listener, &mut audio, &stopping));
            let editor_result = editor.run(|| worker.is_finished());
            stopping.store(true, Ordering::Relaxed);
            let server_result = worker.join().map_err(|_| "Receiver thread stopped")?;
            editor_result?;
            server_result?;
            Ok(())
        })
    } else {
        serve_loop(&listener, &mut audio, &stopping)?;
        Ok(())
    }
}

fn serve_loop(listener: &TcpListener, audio: &mut Audio, stopping: &AtomicBool) -> io::Result<()> {
    while !stopping.load(Ordering::Relaxed) {
        audio.check()?;
        match listener.accept() {
            Ok((mut stream, peer)) => {
                if let Err(error) = serve_client(&mut stream, audio, stopping) {
                    eprintln!("remote-studio: {peer}: {error}");
                    let _ = writeln!(stream, "ERROR {error}");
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
) -> io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(TRANSFER_TIMEOUT))?;
    stream.set_write_timeout(Some(TRANSFER_TIMEOUT))?;
    let mut input = BufReader::new(stream.try_clone()?);
    wire::server_handshake(&mut input, stream)?;
    let (id, events) = wire::read_run(&mut input)?;
    if stopping.load(Ordering::Relaxed) {
        return Err(io::Error::other("Receiver is closing"));
    }
    stream.set_read_timeout(Some(POLL_INTERVAL))?;

    let cancel = audio.start(id, events)?;
    let result = wait_for_client(stream, &mut input, audio, id, stopping);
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
    writeln!(stream, "FINISHED {id}")
}

fn wait_for_client(
    stream: &mut TcpStream,
    input: &mut BufReader<TcpStream>,
    audio: &mut Audio,
    id: u64,
    stopping: &AtomicBool,
) -> io::Result<bool> {
    writeln!(stream, "PLAYING {id}")?;
    let mut line = ControlLine::default();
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
        match line.read(input, deadline) {
            Ok(command) => {
                let Some((verb, run)) = command.split_once(' ') else {
                    return Err(wire::invalid_data("Expected STOP or PING with a run ID"));
                };
                let run = run
                    .parse::<u64>()
                    .map_err(|_| wire::invalid_data("Invalid run ID"))?;
                match verb {
                    "STOP" if run == id => return Ok(false),
                    "STOP" => {} // A delayed stop must not release a different run.
                    "PING" if run == id => {
                        writeln!(stream, "PONG {id}")?;
                        deadline = Instant::now() + TRANSFER_TIMEOUT;
                    }
                    _ => return Err(wire::invalid_data("Unexpected playback command")),
                }
            }
            Err(error) if wire::timed_out(&error) => {}
            Err(error) => return Err(error),
        }
    }
}
