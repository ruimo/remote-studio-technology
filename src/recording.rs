use std::fs::File;
use std::io::{self, Seek, SeekFrom, Write};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use rtrb::{Consumer, Producer, RingBuffer};
use tempfile::NamedTempFile;

const FRAME_BYTES: u32 = 6; // Stereo, 24-bit PCM
const HEADER_BYTES: u32 = 54;
const MAX_FRAMES: u32 = (u32::MAX - (HEADER_BYTES - 8)) / FRAME_BYTES;

#[derive(Default)]
struct State {
    active: Mutex<bool>,
    overrun: AtomicBool,
}

pub(super) struct Capture {
    samples: Producer<f32>,
    state: Arc<State>,
}

impl Capture {
    /// Queue interleaved device samples without allocating or doing file I/O.
    pub(super) fn push(&mut self, output: &[f32]) {
        // Only start and stop take this lock outside the callback. The lock makes
        // sure no callback can queue samples after stopping and draining.
        let Ok(active) = self.state.active.try_lock() else {
            return;
        };
        if *active
            && !self.state.overrun.load(Ordering::Relaxed)
            && self.samples.push_entire_slice(output).is_err()
        {
            self.state.overrun.store(true, Ordering::Relaxed);
        }
    }
}

struct Recorder {
    samples: Consumer<f32>,
    state: Arc<State>,
    sample_rate: NonZeroU32,
}

struct Recording {
    file: NamedTempFile,
    frames: u32,
}

enum Destination {
    Local(PathBuf),
    Remote(String),
}

pub(super) struct Recordings {
    recorder: Recorder,
    active: Option<(Destination, Recording)>,
    remote_result: Option<(String, io::Result<NamedTempFile>)>,
    local_failure: Option<io::Error>,
}

impl Recordings {
    pub(super) fn new(sample_rate: NonZeroU32) -> (Capture, Self) {
        let (capture, recorder) = Recorder::new(sample_rate);
        (
            capture,
            Self {
                recorder,
                active: None,
                remote_result: None,
                local_failure: None,
            },
        )
    }

    pub(super) fn start_local(&mut self, path: &Path) -> io::Result<()> {
        self.check_idle()?;
        let file = local_file(path)?;
        let recording = self.recorder.start(file)?;
        self.active = Some((Destination::Local(path.to_owned()), recording));
        Ok(())
    }

    pub(super) fn stop_local(&mut self) -> io::Result<Option<PathBuf>> {
        let Some((Destination::Local(path), recording)) = self
            .active
            .take_if(|(destination, _)| matches!(destination, Destination::Local(_)))
        else {
            return Ok(None);
        };
        self.recorder
            .finish(recording)?
            .persist(&path)
            .map_err(|error| error.error)?;
        Ok(Some(path))
    }

    pub(super) fn local_active(&self) -> bool {
        matches!(self.active, Some((Destination::Local(_), _)))
    }

    pub(super) fn take_local_failure(&mut self) -> Option<io::Error> {
        self.local_failure.take()
    }

    pub(super) fn start_remote(&mut self, id: String) -> io::Result<()> {
        if self.remote_active(&id) {
            return Ok(());
        }
        self.check_idle()?;
        if self
            .remote_result
            .as_ref()
            .is_some_and(|(last, _)| last == &id)
        {
            return Err(io::Error::other("Recording already stopped; use a new ID"));
        }
        let recording = self.recorder.start(NamedTempFile::new()?)?;
        self.active = Some((Destination::Remote(id), recording));
        Ok(())
    }

    pub(super) fn stop_remote(&mut self, id: &str) -> io::Result<File> {
        if self.remote_active(id) {
            let Some((Destination::Remote(id), recording)) = self.active.take() else {
                unreachable!();
            };
            self.remote_result = Some((id, self.recorder.finish(recording)));
        }
        match &self.remote_result {
            Some((last, result)) if last == id => match result {
                Ok(file) => file.reopen(),
                Err(error) => Err(io::Error::new(error.kind(), error.to_string())),
            },
            _ => Err(io::Error::other("No remote recording with that ID")),
        }
    }

    fn remote_active(&self, id: &str) -> bool {
        matches!(&self.active, Some((Destination::Remote(active), _)) if active == id)
    }

    fn check_idle(&self) -> io::Result<()> {
        if self.active.is_some() {
            return Err(io::Error::other("A recording is already in progress"));
        }
        Ok(())
    }

    pub(super) fn drain(&mut self) {
        let Some((_, recording)) = &mut self.active else {
            return;
        };
        if let Err(error) = self.recorder.drain(recording) {
            self.recorder.discard();
            let (destination, _) = self.active.take().unwrap();
            match destination {
                Destination::Local(_) => self.local_failure = Some(error),
                Destination::Remote(id) => self.remote_result = Some((id, Err(error))),
            };
        }
    }
}

fn local_file(path: &Path) -> io::Result<NamedTempFile> {
    if path.file_name().is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "AIFF output path must include a file name",
        ));
    }
    match path.symlink_metadata() {
        Ok(metadata) if metadata.is_dir() => {
            return Err(io::Error::new(
                io::ErrorKind::IsADirectory,
                "AIFF output path points to a directory",
            ))
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    tempfile::Builder::new()
        .prefix(".remote-studio-")
        .tempfile_in(parent)
}

impl Recorder {
    fn new(sample_rate: NonZeroU32) -> (Capture, Self) {
        // Two seconds of interleaved samples to absorb delayed file writes.
        let (producer, consumer) = RingBuffer::new(sample_rate.get() as usize * 2 * 2);
        let state = Arc::new(State::default());
        (
            Capture {
                samples: producer,
                state: state.clone(),
            },
            Self {
                samples: consumer,
                state,
                sample_rate,
            },
        )
    }

    fn start(&mut self, mut file: NamedTempFile) -> io::Result<Recording> {
        file.write_all(&aiff_header(0, self.sample_rate))?;
        self.state.overrun.store(false, Ordering::Relaxed);
        *self.state.active.lock().unwrap() = true;
        Ok(Recording { file, frames: 0 })
    }

    fn drain(&mut self, recording: &mut Recording) -> io::Result<()> {
        if self.state.overrun.load(Ordering::Relaxed) {
            return Err(io::Error::other("AIFF recording buffer overran"));
        }
        let count = self.samples.slots();
        let frames = recording
            .frames
            .checked_add((count / 2) as u32)
            .filter(|&frames| frames <= MAX_FRAMES)
            .ok_or_else(|| io::Error::other("Recording exceeds the AIFF file size limit"))?;
        let chunk = self.samples.read_chunk(count).expect("samples available");
        let (first, second) = chunk.as_slices();
        write_samples(&mut recording.file, first)?;
        write_samples(&mut recording.file, second)?;
        chunk.commit_all();
        recording.frames = frames;
        Ok(())
    }

    fn discard(&mut self) {
        *self.state.active.lock().unwrap() = false;
        self.samples
            .read_chunk(self.samples.slots())
            .expect("samples available")
            .commit_all();
    }

    fn finish(&mut self, mut recording: Recording) -> io::Result<NamedTempFile> {
        *self.state.active.lock().unwrap() = false;
        if let Err(error) = self.drain(&mut recording) {
            self.discard();
            return Err(error);
        }
        recording.file.seek(SeekFrom::Start(0))?;
        recording
            .file
            .write_all(&aiff_header(recording.frames, self.sample_rate))?;
        recording.file.as_file().sync_all()?;
        Ok(recording.file)
    }
}

fn aiff_header(frames: u32, sample_rate: NonZeroU32) -> [u8; HEADER_BYTES as usize] {
    let data_bytes = frames * FRAME_BYTES;
    let rate = sample_rate.get();
    // AIFF stores the sample rate as an 80-bit extended float with an explicit
    // integer bit. The device rate is a positive integer, so it is exact.
    let leading_zeros = rate.leading_zeros();
    let exponent = (16_383 + 31 - leading_zeros) as u16;
    let significand = u64::from(rate) << (32 + leading_zeros);

    let mut header = [0; HEADER_BYTES as usize];
    header[..4].copy_from_slice(b"FORM");
    header[4..8].copy_from_slice(&(HEADER_BYTES - 8 + data_bytes).to_be_bytes());
    header[8..16].copy_from_slice(b"AIFFCOMM");
    header[16..20].copy_from_slice(&18_u32.to_be_bytes());
    header[20..22].copy_from_slice(&2_u16.to_be_bytes());
    header[22..26].copy_from_slice(&frames.to_be_bytes());
    header[26..28].copy_from_slice(&24_u16.to_be_bytes());
    header[28..30].copy_from_slice(&exponent.to_be_bytes());
    header[30..38].copy_from_slice(&significand.to_be_bytes());
    header[38..42].copy_from_slice(b"SSND");
    header[42..46].copy_from_slice(&(8 + data_bytes).to_be_bytes());
    // SSND offset and block size both remain zero.
    header
}

fn write_samples(file: &mut NamedTempFile, samples: &[f32]) -> io::Result<()> {
    let mut bytes = [0; 3 * 2048];
    for samples in samples.chunks(bytes.len() / 3) {
        let output = &mut bytes[..samples.len() * 3];
        for (sample, output) in samples.iter().zip(output.chunks_exact_mut(3)) {
            let value = (*sample * 8_388_608.0)
                .round()
                .clamp(-8_388_608.0, 8_388_607.0) as i32;
            output.copy_from_slice(&value.to_be_bytes()[1..]);
        }
        file.write_all(output)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saves_only_samples_between_start_and_stop() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("recorded.aif");
        let (mut capture, mut recordings) = Recordings::new(48_000.try_into().unwrap());
        capture.push(&[0.125, -0.125]);
        recordings.start_local(&path).unwrap();
        assert!(recordings.local_active());
        assert!(recordings.start_remote("take-01".into()).is_err());
        capture.push(&[0.5, -0.5]);
        recordings.drain();
        capture.push(&[1.0, -1.0]);
        assert_eq!(recordings.stop_local().unwrap(), Some(path.clone()));
        capture.push(&[0.25, -0.25]);
        let file = std::fs::read(&path).unwrap();
        assert_eq!(&file[..12], b"FORM\0\0\0\x3aAIFF");
        assert_eq!(&file[20..30], b"\0\x02\0\0\0\x02\0\x18\x40\x0e");
        assert_eq!(&file[30..38], &0xbb80_0000_0000_0000_u64.to_be_bytes());
        assert_eq!(&file[38..46], b"SSND\0\0\0\x14");
        assert_eq!(
            &file[54..],
            &[0x40, 0, 0, 0xc0, 0, 0, 0x7f, 0xff, 0xff, 0x80, 0, 0]
        );
        assert_eq!(recordings.recorder.samples.slots(), 0);

        recordings.start_local(&path).unwrap();
        capture.push(&[0.0, 0.0]);
        assert_eq!(std::fs::read(&path).unwrap(), file);
        assert_eq!(recordings.stop_local().unwrap(), Some(path.clone()));
        let replacement = std::fs::read(&path).unwrap();
        assert_eq!(&replacement[22..26], &1_u32.to_be_bytes());
        assert_eq!(&replacement[54..], &[0; 6]);
    }

    #[test]
    fn reports_local_overrun_and_releases_the_recorder() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("recorded.aif");
        let (mut capture, mut recordings) = Recordings::new(1.try_into().unwrap());
        recordings.start_local(&path).unwrap();
        capture.push(&[0.0; 6]);
        recordings.drain();
        assert!(recordings.take_local_failure().is_some());
        assert!(!recordings.local_active());
        assert!(!path.exists());
        recordings.start_remote("take-01".into()).unwrap();
        assert!(recordings.start_local(&path).is_err());
    }
}
