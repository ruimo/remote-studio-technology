use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use crossterm::cursor::MoveToColumn;
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::terminal::{disable_raw_mode, enable_raw_mode, Clear, ClearType};

use super::recording::{Recorder, Recording};

const POLL_INTERVAL: Duration = Duration::from_millis(20);
const DEFAULT_PATH: &str = "recorded.aif";
const RECORD_PROMPT: &str = "Record: 'R'";
const STOP_PROMPT: &str = "Stop recording: 'S'";
const CLIP_WARNING: &str = "*** CLIP detected ***";

pub(super) fn run(
    recorder: Option<Recorder>,
    clip_episodes: &AtomicU64,
    stopping: &AtomicBool,
    output: &mut impl Write,
) -> io::Result<()> {
    let mut clips = ClipWarnings {
        episodes: clip_episodes,
        reported: 0,
    };
    let Some(mut recorder) = recorder else {
        while !stopping.load(Ordering::Relaxed) {
            write_clip_warnings(output, clips.take_pending(), "\n")?;
            std::thread::sleep(POLL_INTERVAL);
        }
        return write_clip_warnings(output, clips.take_pending(), "\n");
    };

    enable_raw_mode()?;
    let _raw_mode = RawMode;
    let mut recording = None;
    let result = controls(&mut recorder, &mut recording, &mut clips, stopping, output);
    if let Some(recording) = recording {
        save(&mut recorder, recording, output)?;
    }
    write_clip_warnings(output, clips.take_pending(), "\r\n")?;
    result
}

fn controls(
    recorder: &mut Recorder,
    recording: &mut Option<Recording>,
    clips: &mut ClipWarnings<'_>,
    stopping: &AtomicBool,
    output: &mut impl Write,
) -> io::Result<()> {
    status(output, RECORD_PROMPT)?;
    while !stopping.load(Ordering::Relaxed) {
        write_clip_warnings(output, clips.take_pending(), "\r\n")?;
        if let Some(file) = recording.as_mut() {
            if let Err(error) = recorder.drain(file) {
                recorder.discard();
                *recording = None;
                recording_error(output, format_args!("AIFF recording failed: {error}"))?;
                status(output, RECORD_PROMPT)?;
            }
        }
        let Some(key) = read_key(stopping)? else {
            continue;
        };
        match key.code {
            KeyCode::Char('r' | 'R') if recording.is_none() => {
                while let Some(path) = read_path(clips, stopping, output)? {
                    match recorder.start(&path) {
                        Ok(file) => {
                            *recording = Some(file);
                            println!("Recording to {}", path.display());
                            status(output, format_args!("Recording to {}", path.display()))?;
                            status(output, STOP_PROMPT)?;
                            break;
                        }
                        Err(error) => {
                            recording_error(
                                output,
                                format_args!("Cannot record to {}: {error}", path.display()),
                            )?;
                        }
                    }
                }
                if recording.is_none() && !stopping.load(Ordering::Relaxed) {
                    status(output, RECORD_PROMPT)?;
                }
            }
            KeyCode::Char('s' | 'S') => {
                if let Some(file) = recording.take() {
                    save(recorder, file, output)?;
                    status(output, RECORD_PROMPT)?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn read_path(
    clips: &mut ClipWarnings<'_>,
    stopping: &AtomicBool,
    output: &mut impl Write,
) -> io::Result<Option<PathBuf>> {
    let mut name = String::new();
    let mut redraw = true;
    let path = loop {
        if stopping.load(Ordering::Relaxed) {
            break None;
        }
        let pending = clips.take_pending();
        if redraw || pending > 0 {
            clear_prompt(output)?;
            write_clip_warnings(output, pending, "\r\n")?;
            write!(output, "File name [{DEFAULT_PATH}]: {name}")?;
            output.flush()?;
            redraw = false;
        }
        let Some(key) = read_key(stopping)? else {
            continue;
        };
        match key.code {
            KeyCode::Enter => {
                let path = if name.is_empty() {
                    Path::new(DEFAULT_PATH).to_owned()
                } else {
                    PathBuf::from(name)
                };
                break Some(path);
            }
            KeyCode::Esc => break None,
            KeyCode::Backspace => {
                name.pop();
                redraw = true;
            }
            KeyCode::Char(character)
                if !character.is_control() && !key.modifiers.contains(KeyModifiers::CONTROL) =>
            {
                name.push(character);
                redraw = true;
            }
            _ => {}
        }
    };
    clear_prompt(output)?;
    output.flush()?;
    Ok(path)
}

fn clear_prompt(output: &mut impl Write) -> io::Result<()> {
    crossterm::queue!(output, MoveToColumn(0), Clear(ClearType::CurrentLine))
}

fn read_key(stopping: &AtomicBool) -> io::Result<Option<KeyEvent>> {
    if event::poll(POLL_INTERVAL)? {
        if let Event::Key(key) = event::read()? {
            if matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
                if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
                    stopping.store(true, Ordering::Relaxed);
                } else {
                    return Ok(Some(key));
                }
            }
        }
    }
    Ok(None)
}

fn save(recorder: &mut Recorder, recording: Recording, output: &mut impl Write) -> io::Result<()> {
    match recorder.finish(recording) {
        Ok(path) => {
            println!("Saved {}", path.display());
            status(output, format_args!("Saved {}", path.display()))
        }
        Err(error) => recording_error(output, format_args!("AIFF recording failed: {error}")),
    }
}

fn recording_error(output: &mut impl Write, message: std::fmt::Arguments<'_>) -> io::Result<()> {
    eprintln!("remote-studio: {message}");
    status(output, message)
}

fn status(output: &mut impl Write, message: impl std::fmt::Display) -> io::Result<()> {
    write!(output, "{message}\r\n")?;
    output.flush()
}

struct ClipWarnings<'a> {
    episodes: &'a AtomicU64,
    reported: u64,
}

impl ClipWarnings<'_> {
    fn take_pending(&mut self) -> u64 {
        let total = self.episodes.load(Ordering::Relaxed);
        let pending = total - self.reported;
        self.reported = total;
        pending
    }
}

fn write_clip_warnings(output: &mut impl Write, count: u64, line_end: &str) -> io::Result<()> {
    if count == 0 {
        return Ok(());
    }
    for _ in 0..count {
        write!(output, "{CLIP_WARNING}{line_end}")?;
    }
    output.flush()
}

struct RawMode;

impl Drop for RawMode {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
    }
}
