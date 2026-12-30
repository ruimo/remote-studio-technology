#![forbid(unsafe_code)]

#[cfg(all(target_os = "macos", feature = "audio"))]
mod audio;
#[cfg(any(test, all(target_os = "macos", feature = "audio")))]
mod connection;
mod discovery;
#[cfg(all(target_os = "macos", feature = "audio"))]
mod editor;
#[cfg(all(target_os = "macos", feature = "audio"))]
mod instrument;
mod midi_file;
#[cfg(any(test, all(target_os = "macos", feature = "audio")))]
mod output_meter;
#[cfg(all(target_os = "macos", feature = "audio"))]
mod preset;
#[cfg(any(test, all(target_os = "macos", feature = "audio")))]
mod preset_changes;
#[cfg(any(test, all(target_os = "macos", feature = "audio")))]
mod recording;
mod schedule;
#[cfg(all(target_os = "macos", feature = "audio"))]
mod server;
#[cfg(all(target_os = "macos", feature = "audio"))]
mod settings;
#[cfg(all(target_os = "macos", feature = "audio"))]
mod terminal;

use std::error::Error;
use std::io::{self, BufWriter, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::num::NonZeroU32;
use std::path::Path;
use std::process::ExitCode;

use remote_studio_technology::{
    client::Client,
    protocol::{valid_midi, TimedEvent},
};
use schedule::Schedule;

const USAGE: &str = "Usage: remote-studio timing-check <sample-rate-hz> <block-frames>\n\
    Read timestamp_us status data1 data2 (decimal) from stdin, one MIDI event per line.\n\
    remote-studio serve [--name <name>] [--editor] [--choose-output | --output-device <name>] [--log-file <path>] [bind-ip:port] <instrument.vst3> [preset.vstpreset]\n\
    Serve a local VST3 instrument (macOS). Defaults to 0.0.0.0:47131 with LAN advertisement.\n\
    With --editor, close the window or press Ctrl+C in the receiver terminal to save to the specified preset path.\n\
    Overwrites require confirmation.\n\
    Specify a new .vstpreset path with --editor to save a new preset.\n\
    Receiver and plug-in logs are appended to remote-studio.log by default.\n\
    In the receiver terminal, press R to start AIFF recording and S to stop.\n\
    remote-studio discover\n\
    List receivers advertised on the local network via mDNS/DNS-SD.\n\
    remote-studio play [host:port] <file.mid>\n\
    Send a Standard MIDI File.\n\
    remote-studio output-level [host:port]\n\
    Read the receiver's latest stereo output peaks.\n\
    remote-studio record-start [host:port] <recording-id>\n\
    Start recording the receiver's stereo output.\n\
    remote-studio record-stop [host:port] <recording-id> <file.aif>\n\
    Stop recording and download the AIFF. An existing output file is not replaced.\n\
    With no address, discover a single receiver on the LAN.";
const MAX_INPUT_BYTES: usize = 1024 * 1024;
const DEFAULT_BIND: SocketAddr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 47131));

#[derive(Default)]
struct ServeOptions<'a> {
    name: Option<&'a str>,
    show_editor: bool,
    output_device: Option<&'a str>,
    choose_output: bool,
    log_file: Option<&'a str>,
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("remote-studio: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [arg] if arg == "--help" || arg == "-h" => println!("{USAGE}"),
        [command, rate, frames] if command == "timing-check" => {
            let sample_rate = rate
                .parse::<NonZeroU32>()
                .map_err(|_| "sample rate must be a positive 32-bit integer")?;
            let block_frames = frames
                .parse::<NonZeroU32>()
                .map_err(|_| "block size must be a positive 32-bit integer")?;
            let mut output = BufWriter::new(io::stdout().lock());
            timing_check(io::stdin().lock(), &mut output, sample_rate, block_frames)?;
            output.flush()?;
        }
        [command, args @ ..] if command == "serve" => serve_command(args)?,
        [command] if command == "discover" => discovery::list()?,
        [command, args @ ..] if command == "play" => play_command(args)?,
        [command, args @ ..] if command == "output-level" => output_level_command(args)?,
        [command, args @ ..] if command == "record-start" => record_start_command(args)?,
        [command, args @ ..] if command == "record-stop" => record_stop_command(args)?,
        _ => return Err(USAGE.into()),
    }
    Ok(())
}

fn play_command(args: &[String]) -> Result<(), Box<dyn Error>> {
    let (endpoint, path) = match args {
        [path] => (None, path),
        [endpoint, path] => (Some(endpoint), path),
        _ => return Err(USAGE.into()),
    };
    let (events, skipped) = midi_file::load(std::fs::File::open(path)?)?;
    if skipped > 0 {
        eprintln!("remote-studio: skipped {skipped} unsupported MIDI messages");
    }
    let client = connect_receiver(endpoint.map(String::as_str))?;
    eprintln!("Connected to {}", client.receiver_name().escape_debug());
    client.play(&events)?;
    Ok(())
}

fn record_start_command(args: &[String]) -> Result<(), Box<dyn Error>> {
    let (endpoint, id) = match args {
        [id] => (None, id),
        [endpoint, id] => (Some(endpoint), id),
        _ => return Err(USAGE.into()),
    };
    connect_receiver(endpoint.map(String::as_str))?.start_recording(id)?;
    println!("Recording started: {id}");
    Ok(())
}

fn output_level_command(args: &[String]) -> Result<(), Box<dyn Error>> {
    let endpoint = match args {
        [] => None,
        [endpoint] => Some(endpoint.as_str()),
        _ => return Err(USAGE.into()),
    };
    let level = connect_receiver(endpoint)?.get_output_level()?;
    println!(
        "left_peak={} right_peak={} end_frame={} sample_rate={}",
        level.left_peak, level.right_peak, level.end_frame, level.sample_rate
    );
    Ok(())
}

fn record_stop_command(args: &[String]) -> Result<(), Box<dyn Error>> {
    let (endpoint, id, path) = match args {
        [id, path] => (None, id, path),
        [endpoint, id, path] => (Some(endpoint), id, path),
        _ => return Err(USAGE.into()),
    };
    let path = Path::new(path);
    if path.file_name().is_none() {
        return Err("AIFF output path must include a file name".into());
    }
    match path.symlink_metadata() {
        Ok(_) => return Err(format!("Output already exists: {}", path.display()).into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let parent = path
        .parent()
        .filter(|directory| !directory.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut output = tempfile::NamedTempFile::new_in(parent)?;
    connect_receiver(endpoint.map(String::as_str))?.stop_recording(id, &mut output)?;
    output
        .persist_noclobber(path)
        .map_err(|error| error.error)?;
    println!("Saved {}", path.display());
    Ok(())
}

fn connect_receiver(endpoint: Option<&str>) -> Result<Client, Box<dyn Error>> {
    let client_name = "remote-studio-client";
    let client = if let Some(endpoint) = endpoint {
        Client::connect(endpoint, client_name)?
    } else {
        let endpoints = discovery::find_receiver()?;
        Client::connect(endpoints.as_slice(), client_name)?
    };
    Ok(client)
}

fn serve_command(args: &[String]) -> Result<(), Box<dyn Error>> {
    let mut args = args.iter().map(String::as_str).peekable();
    let mut options = ServeOptions::default();
    while let Some(flag) = args.peek().copied().filter(|arg| arg.starts_with("--")) {
        args.next();
        match flag {
            "--name" if options.name.is_none() => {
                let name = args
                    .next()
                    .filter(|name| !name.trim().is_empty() && !name.starts_with("--"))
                    .ok_or("--name requires a receiver name")?;
                if name.len() > 63 || name.chars().any(char::is_control) {
                    return Err(
                        "--name must be at most 63 UTF-8 bytes and contain no control characters"
                            .into(),
                    );
                }
                options.name = Some(name);
            }
            "--editor" => options.show_editor = true,
            "--choose-output" | "--chose-output" => options.choose_output = true,
            "--output-device" if options.output_device.is_none() => {
                options.output_device = Some(
                    args.next()
                        .filter(|name| !name.is_empty() && !name.starts_with("--"))
                        .ok_or("--output-device requires an output device name")?,
                );
            }
            "--log-file" if options.log_file.is_none() => {
                options.log_file = Some(
                    args.next()
                        .filter(|path| !path.is_empty() && !path.starts_with("--"))
                        .ok_or("--log-file requires a path")?,
                );
            }
            _ => return Err(USAGE.into()),
        }
    }
    if options.choose_output && options.output_device.is_some() {
        return Err("Choose either --choose-output or --output-device".into());
    }
    let (address, plugin, preset) = match (args.next(), args.next(), args.next(), args.next()) {
        (Some(plugin), None, None, None) => (DEFAULT_BIND, plugin, None),
        (Some(first), Some(second), None, None) => match first.parse() {
            Ok(address) => (address, second, None),
            Err(_) => (DEFAULT_BIND, first, Some(second)),
        },
        (Some(address), Some(plugin), Some(preset), None) => {
            (address.parse()?, plugin, Some(preset))
        }
        _ => return Err(USAGE.into()),
    };
    serve(address, plugin, preset, options)
}

#[cfg(all(target_os = "macos", feature = "audio"))]
fn serve(
    address: SocketAddr,
    plugin: &str,
    preset: Option<&str>,
    options: ServeOptions<'_>,
) -> Result<(), Box<dyn Error>> {
    use std::fs::{File, OpenOptions};
    use std::io::IsTerminal;
    use std::os::fd::AsFd;
    use std::os::unix::fs::MetadataExt;

    // Keep the interactive output separate from process stdout and stderr:
    // native VST3 plug-ins can write directly to either descriptor.
    let mut output = File::from(io::stdout().as_fd().try_clone_to_owned()?);
    if io::stdin().is_terminal() && !output.is_terminal() {
        if let Ok(tty) = OpenOptions::new().write(true).open("/dev/tty") {
            output = tty;
        }
    }
    let log_path = Path::new(options.log_file.unwrap_or("remote-studio.log"));
    let preset_path = preset.map(Path::new);
    if let Some(path) = preset_path {
        let same_file = path == log_path
            || match (path.metadata(), log_path.metadata()) {
                (Ok(preset), Ok(log)) => (preset.dev(), preset.ino()) == (log.dev(), log.ino()),
                _ => matches!((preset::new_path(path), preset::new_path(log_path)),
                    (Ok(preset), Ok(log)) if preset == log),
            };
        if same_file {
            return Err("The preset and the receiver log must use different files".into());
        }
    }
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path)
        .map_err(|error| format!("Cannot open log file {}: {error}", log_path.display()))?;
    let mut diagnostics = File::from(io::stderr().as_fd().try_clone_to_owned()?);
    rustix::stdio::dup2_stdout(&log)?;
    rustix::stdio::dup2_stderr(&log)?;

    let result = server::serve(
        address,
        Path::new(plugin),
        preset_path,
        options,
        &mut output,
    );
    if let Err(error) = &result {
        let _ = writeln!(
            diagnostics,
            "remote-studio: {error}\nSee {} for receiver and plug-in logs.",
            log_path.display()
        );
    }
    result
}

#[cfg(not(all(target_os = "macos", feature = "audio")))]
fn serve(
    _: SocketAddr,
    _: &str,
    _: Option<&str>,
    _: ServeOptions<'_>,
) -> Result<(), Box<dyn Error>> {
    Err("serve requires macOS and a build with the audio feature".into())
}

fn timing_check(
    input: impl Read,
    output: &mut impl Write,
    sample_rate: NonZeroU32,
    block_frames: NonZeroU32,
) -> Result<(), Box<dyn Error>> {
    let mut bytes = Vec::new();
    input
        .take(MAX_INPUT_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_INPUT_BYTES {
        return Err("timing-check input exceeds 1 MiB".into());
    }
    let events = parse_events(std::str::from_utf8(&bytes)?)?;
    let schedule = Schedule::new(events, sample_rate)?;
    write_schedule(output, &schedule, block_frames)?;
    Ok(())
}

fn parse_events(input: &str) -> Result<Vec<TimedEvent>, Box<dyn Error>> {
    let mut events = Vec::new();
    for (index, line) in input.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let event = parse_event(line).map_err(|error| format!("line {}: {error}", index + 1))?;
        events.push(event);
    }
    Ok(events)
}

fn parse_event(line: &str) -> Result<TimedEvent, Box<dyn Error>> {
    let mut fields = line.split_ascii_whitespace();
    let missing_field = "expected timestamp_us status data1 data2";
    let timestamp_us = fields.next().ok_or(missing_field)?.parse()?;
    let status: u8 = fields.next().ok_or(missing_field)?.parse()?;
    let data1: u8 = fields.next().ok_or(missing_field)?.parse()?;
    let data2: u8 = fields.next().ok_or(missing_field)?.parse()?;
    if fields.next().is_some() {
        return Err(missing_field.into());
    }
    if !valid_midi([status, data1, data2]) {
        return Err("expected a MIDI Note Off, Note On, or Control Change with 7-bit data".into());
    }
    Ok(TimedEvent {
        timestamp_us,
        midi: [status, data1, data2],
    })
}

fn write_schedule(
    output: &mut impl Write,
    schedule: &Schedule,
    block_frames: NonZeroU32,
) -> io::Result<()> {
    let frames_per_block = u64::from(block_frames.get());
    let mut remaining = schedule.events();
    while let Some(next) = remaining.first() {
        let block_start = next.frame - next.frame % frames_per_block;
        let block = schedule.block(block_start, block_frames);
        for event in block {
            let offset = event.frame - block_start;
            let [status, data1, data2] = event.midi;
            writeln!(
                output,
                "frame={} block_start={block_start} offset={offset} midi={status:02x} {data1:02x} {data2:02x}",
                event.frame
            )?;
        }
        remaining = &remaining[block.len()..];
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timing_check_reports_simultaneous_offsets_and_block_boundary() {
        let input = "1000 144 60 96\n1000 144 64 96\n2000 128 60 0\n";
        let mut output = Vec::new();
        timing_check(
            input.as_bytes(),
            &mut output,
            48_000.try_into().unwrap(),
            96.try_into().unwrap(),
        )
        .unwrap();
        assert_eq!(
            String::from_utf8(output).unwrap(),
            concat!(
                "frame=48 block_start=0 offset=48 midi=90 3c 60\n",
                "frame=48 block_start=0 offset=48 midi=90 40 60\n",
                "frame=96 block_start=96 offset=0 midi=80 3c 00\n"
            )
        );
    }

    #[test]
    fn malformed_midi_reports_the_input_line() {
        let error = parse_events("0 144 60 96\n\n1 176 64 128\n").unwrap_err();
        assert!(error.to_string().starts_with("line 3:"), "{error}");
    }

    #[test]
    fn timing_check_rejects_input_over_the_limit() {
        let input = io::repeat(b' ').take(MAX_INPUT_BYTES as u64 + 1);
        let mut output = Vec::new();
        let error = timing_check(
            input,
            &mut output,
            48_000.try_into().unwrap(),
            96.try_into().unwrap(),
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "timing-check input exceeds 1 MiB");
        assert!(output.is_empty());
    }
}
