use std::collections::BTreeSet;
use std::error::Error;
use std::io::{self, BufRead, Write};
use std::num::NonZeroU32;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use remote_studio_technology::protocol::{binary::OutputLevel, TimedEvent, TRANSFER_TIMEOUT};
use rtrb::{Consumer, Producer, RingBuffer};
use vst3_host::audio::{AudioBuffers, BusDirection, MediaType};
use vst3_host::midi::{MidiChannel, MidiController, MidiEvent};
use vst3_host::{Plugin, Vst3Host};

use super::{
    editor::Editor, output_meter::OutputMeter, recording::Recordings, schedule::Schedule,
    settings::Settings, ServeOptions,
};

const BLOCK_FRAMES: usize = 128;
const MAX_EVENTS_PER_BLOCK: usize = 1024;
const PEDALS: [u8; 3] = [64, 66, 67];
const CLIP_GAP: Duration = Duration::from_millis(300);

pub(super) struct Audio {
    _stream: cpal::Stream,
    class_id: String,
    sample_rate: NonZeroU32,
    mapped_ccs: BTreeSet<(u8, u8)>,
    pending: Producer<Run>,
    completed: Consumer<Run>,
    processed_blocks: Arc<AtomicU64>,
    output_level: Arc<Mutex<OutputLevel>>,
    failed: Arc<AtomicBool>,
    errors: Receiver<AudioError>,
    failure: Option<String>,
    playing: Arc<Mutex<bool>>,
    diagnostics: bool,
}

pub(super) struct OpenedAudio {
    pub(super) audio: Audio,
    pub(super) editor: Option<Editor>,
    pub(super) plugin: Arc<Mutex<Plugin>>,
    pub(super) recordings: Recordings,
    pub(super) clip_episodes: Arc<AtomicU64>,
}

#[derive(Default)]
struct ClipMonitor {
    last_clip: Option<Instant>,
    episodes: Arc<AtomicU64>,
}

impl ClipMonitor {
    fn observe(&mut self, output: &[f32]) {
        if output.iter().any(|sample| sample.abs() >= 1.0) {
            self.note_clip_at(Instant::now());
        }
    }

    fn note_clip_at(&mut self, now: Instant) {
        if self.last_clip.is_none_or(|last| now - last >= CLIP_GAP) {
            self.episodes.fetch_add(1, Ordering::Relaxed);
        }
        self.last_clip = Some(now);
    }
}

enum AudioError {
    Plugin(vst3_host::Error),
    Device(cpal::Error),
}

impl AudioError {
    fn message(self) -> String {
        match self {
            Self::Plugin(error) => format!("VST3 processing failed: {error}"),
            Self::Device(error) => format!("Audio output failed: {error}"),
        }
    }
}

struct Run {
    schedule: Schedule,
    cancel: Arc<AtomicBool>,
    frame: u64,
    diagnostics: Option<Diagnostics>,
}

struct Diagnostics {
    id: u64,
    dispatched: Vec<(u64, u64, i32, [u8; 3])>,
    peak: f32,
}

impl Audio {
    pub(super) fn open(
        path: &Path,
        preset: Option<&Path>,
        options: &ServeOptions<'_>,
        output: &mut impl Write,
    ) -> Result<OpenedAudio, Box<dyn Error>> {
        let device = if options.choose_output {
            let device = choose_output_device(output)?;
            Settings::load()?.save_output_device(&device.id()?)?;
            device
        } else {
            select_output_device(options.output_device)?
        };
        let output_name = device
            .description()
            .map(|desc| desc.name().to_owned())
            .unwrap_or_else(|_| {
                options
                    .output_device
                    .unwrap_or("default output device")
                    .to_owned()
            });
        let config = device.default_output_config()?.config();
        if config.channels != 2 {
            return Err(
                format!("Audio output '{output_name}' must have two output channels").into(),
            );
        }
        let app = options.show_editor.then(Editor::application).transpose()?;
        let sample_rate =
            NonZeroU32::new(config.sample_rate).ok_or("Invalid device sample rate")?;
        let rate = f64::from(sample_rate.get());
        let mut host = Vst3Host::builder()
            .sample_rate(rate)
            .block_size(BLOCK_FRAMES)
            .input_channels(0)
            .output_channels(2)
            .build()?;
        let mut plugin = host
            .load_plugin(path)
            .map_err(|error| format!("Cannot load {}: {error}", path.display()))?;
        if let Some(path) = preset {
            plugin.load_vstpreset(path).map_err(|error| {
                let message = format!(
                    "Cannot load preset {} as a .vstpreset: {error}",
                    path.display()
                );
                if path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("ivdesign"))
                {
                    format!(
                        "{message}\nStart with --editor and select the Ivory Design preset on Ivory's Home page. Omit the preset argument or specify a new .vstpreset path to save to."
                    )
                } else {
                    message
                }
            })?;
        }
        configure_instrument_buses(&mut plugin)?;
        let mapped_ccs = plugin
            .midi_controller_assignments(BusDirection::Input)?
            .into_iter()
            .filter_map(|mapping| match mapping.controller {
                MidiController::Midi1(cc) if mapping.bus == 0 && cc < 128 => {
                    Some((mapping.channel.as_index(), cc as u8))
                }
                _ => None,
            })
            .collect();
        let name = plugin.info().name.clone();
        let class_id = plugin.info().uid.clone();
        plugin.start_processing()?;

        let playing = Arc::new(Mutex::new(false));
        let plugin = Arc::new(Mutex::new(plugin));
        let editor = app
            .map(|app| Editor::open(app, plugin.clone(), playing.clone()))
            .transpose()?;
        let (pending, mut incoming) = RingBuffer::new(1);
        let (mut outgoing, completed) = RingBuffer::new(1);
        let failed = Arc::new(AtomicBool::new(false));
        let (device_errors, errors) = mpsc::sync_channel(1);
        let process_errors = device_errors.clone();
        let processed_blocks = Arc::new(AtomicU64::new(0));
        let process_failed = failed.clone();
        let stream_failed = failed.clone();
        let process_count = processed_blocks.clone();
        let render_plugin = plugin.clone();
        let mut buffers = AudioBuffers::new(0, 2, BLOCK_FRAMES, rate);
        let mut run = None;
        let mut held = HeldMidi::default();
        let (mut capture, recordings) = Recordings::new(sample_rate);
        let (mut meter, output_level) = OutputMeter::new(sample_rate);
        let mut output_clip = ClipMonitor::default();
        let clip_episodes = output_clip.episodes.clone();
        let mut render = move |output: &mut [f32]| {
            output.fill(0.0);
            if process_failed.load(Ordering::Relaxed) {
                return;
            }
            let Ok(mut plugin) = render_plugin.try_lock() else {
                return;
            };
            for block in output.chunks_mut(BLOCK_FRAMES * 2) {
                if run.is_none() {
                    run = incoming.pop().ok();
                }
                match process_block(&mut plugin, &mut buffers, run.as_mut(), &mut held, block) {
                    Ok(true) => {
                        // One run in flight: the server cannot enqueue another until it
                        // takes this run back, so the return queue always has space.
                        let result = outgoing.push(run.take().unwrap());
                        debug_assert!(result.is_ok());
                    }
                    Ok(false) => {}
                    Err(error) => {
                        let _ = process_errors.try_send(AudioError::Plugin(error));
                        process_failed.store(true, Ordering::Release);
                        output.fill(0.0);
                        return;
                    }
                }
            }
            process_count.fetch_add(1, Ordering::Release);
        };
        let stream = device.build_output_stream(
            config,
            move |output: &mut [f32], _| {
                render(output);
                output_clip.observe(output);
                meter.observe(output);
                capture.push(output);
            },
            move |error| {
                // CPAL reports underruns and real-time/route notifications without
                // stopping the stream. A costly plug-in editor launch can cause an underrun.
                if !matches!(
                    error.kind(),
                    cpal::ErrorKind::Xrun
                        | cpal::ErrorKind::RealtimeDenied
                        | cpal::ErrorKind::DeviceChanged
                ) {
                    let _ = device_errors.try_send(AudioError::Device(error));
                    stream_failed.store(true, Ordering::Release);
                }
            },
            Some(TRANSFER_TIMEOUT),
        )?;
        stream.play()?;
        wait_for_first_block(&processed_blocks, &failed, &errors)?;
        println!("Loaded {name}; stereo output '{output_name}' at {sample_rate} Hz");
        writeln!(
            output,
            "Audio output: {} ({sample_rate} Hz)",
            output_name.trim().escape_debug()
        )?;
        output.flush()?;
        let diagnostics = std::env::var_os("REMOTE_STUDIO_PLAYBACK_DIAGNOSTICS")
            .or_else(|| std::env::var_os("KLAVIER_PLAYBACK_DIAGNOSTICS"))
            .as_deref()
            == Some(std::ffi::OsStr::new("1"));
        Ok(OpenedAudio {
            audio: Self {
                _stream: stream,
                class_id,
                sample_rate,
                mapped_ccs,
                pending,
                completed,
                processed_blocks,
                output_level,
                failed,
                errors,
                failure: None,
                playing,
                diagnostics,
            },
            editor,
            plugin,
            recordings,
            clip_episodes,
        })
    }

    pub(super) fn class_id(&self) -> &str {
        &self.class_id
    }

    pub(super) fn output_level(&self) -> OutputLevel {
        *self.output_level.lock().unwrap()
    }

    pub(super) fn output_level_reader(&self) -> Arc<Mutex<OutputLevel>> {
        self.output_level.clone()
    }

    pub(super) fn start(
        &mut self,
        id: u64,
        events: Vec<TimedEvent>,
    ) -> io::Result<Arc<AtomicBool>> {
        self.check()?;
        let schedule = Schedule::new(events, self.sample_rate).map_err(io::Error::other)?;

        // Device block boundaries can vary. Validate every window of BLOCK_FRAMES frames
        // against the VST3 host's bounded event buffers before queueing the run.
        let mut first = 0;
        let mut unmapped = BTreeSet::new();
        for (index, event) in schedule.events().iter().enumerate() {
            while event.frame - schedule.events()[first].frame >= BLOCK_FRAMES as u64 {
                first += 1;
            }
            if index - first >= MAX_EVENTS_PER_BLOCK {
                return Err(io::Error::other("Too many MIDI events in one audio block"));
            }
            let [status, cc, _] = event.midi;
            if status & 0xf0 == 0xb0 && !self.mapped_ccs.contains(&(status & 15, cc)) {
                unmapped.insert((status & 15, cc));
            }
        }
        for (channel, cc) in unmapped {
            eprintln!(
                "remote-studio: plug-in has no mapping for CC {cc} on MIDI channel {}",
                channel + 1
            );
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let diagnostics = self.diagnostics.then(|| Diagnostics {
            id,
            dispatched: Vec::with_capacity(16),
            peak: 0.0,
        });
        let mut playing = self
            .playing
            .lock()
            .map_err(|_| io::Error::other("VST3 editor failed"))?;
        self.pending
            .push(Run {
                schedule,
                cancel: cancel.clone(),
                frame: 0,
                diagnostics,
            })
            .map_err(|_| io::Error::other("Audio queue is busy"))?;
        *playing = true;
        Ok(cancel)
    }

    pub(super) fn finished(&mut self) -> io::Result<bool> {
        self.check()?;
        let Ok(run) = self.completed.pop() else {
            return Ok(false);
        };
        *self
            .playing
            .lock()
            .map_err(|_| io::Error::other("VST3 editor failed"))? = false;
        if let Some(diagnostics) = run.diagnostics {
            for (planned, block, offset, [status, data1, data2]) in diagnostics.dispatched {
                eprintln!(
                    "run={} planned_frame={planned} block_start={block} offset={offset} midi={status:02x} {data1:02x} {data2:02x}",
                    diagnostics.id
                );
            }
            eprintln!("run={} output_peak={:.6}", diagnostics.id, diagnostics.peak);
        }
        Ok(true)
    }

    pub(super) fn check(&mut self) -> io::Result<()> {
        if self.failed.load(Ordering::Acquire) {
            let message = self.failure.get_or_insert_with(|| {
                self.errors.try_recv().map_or_else(
                    |_| "VST3 processing or the audio output failed".into(),
                    AudioError::message,
                )
            });
            return Err(io::Error::other(message.clone()));
        }
        Ok(())
    }

    pub(super) fn wait_for_next_block(&mut self, stopping: &AtomicBool) -> io::Result<()> {
        let current = self.processed_blocks.load(Ordering::Acquire);
        let deadline = Instant::now() + TRANSFER_TIMEOUT;
        while self.processed_blocks.load(Ordering::Acquire) == current {
            self.check()?;
            if stopping.load(Ordering::Relaxed) {
                return Err(io::Error::other("Receiver is closing"));
            }
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Audio did not process the instrument update",
                ));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        self.check()
    }

    pub(super) fn fail(&self) {
        self.failed.store(true, Ordering::Relaxed);
    }
}

fn configure_instrument_buses(plugin: &mut Plugin) -> Result<(), Box<dyn Error>> {
    let layout = plugin.audio_bus_layout()?;
    if !plugin.info().has_midi_input
        || layout.outputs.first().map(|bus| bus.channel_count) != Some(2)
    {
        return Err(format!(
            "{} needs VST3 MIDI input and a stereo first audio output (MIDI input: {}, output buses: {:?})",
            plugin.info().name, plugin.info().has_midi_input, layout.outputs
        ).into());
    }
    for (index, bus) in layout.inputs.iter().enumerate() {
        if bus.active {
            plugin.set_bus_active(MediaType::Audio, BusDirection::Input, index as i32, false)?;
        }
    }
    for (index, bus) in layout.outputs.iter().enumerate() {
        if bus.active != (index == 0) {
            plugin.set_bus_active(
                MediaType::Audio,
                BusDirection::Output,
                index as i32,
                index == 0,
            )?;
        }
    }
    Ok(())
}

fn wait_for_first_block(
    processed_blocks: &AtomicU64,
    failed: &AtomicBool,
    errors: &Receiver<AudioError>,
) -> Result<(), Box<dyn Error>> {
    let deadline = Instant::now() + TRANSFER_TIMEOUT;
    while processed_blocks.load(Ordering::Acquire) == 0 {
        if failed.load(Ordering::Acquire) {
            return Err(errors
                .try_recv()
                .map_or_else(
                    |_| "VST3 or audio output failed to start processing".into(),
                    AudioError::message,
                )
                .into());
        }
        if Instant::now() >= deadline {
            return Err("VST3 or audio output did not start processing in time".into());
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    Ok(())
}

fn select_output_device(name: Option<&str>) -> Result<cpal::Device, Box<dyn Error>> {
    let host = cpal::default_host();
    let Some(name) = name else {
        if let Some(id) = Settings::load()?.output_device_id()? {
            if let Some(device) = host.device_by_id(&id) {
                if device
                    .default_output_config()
                    .is_ok_and(|config| config.channels() == 2)
                {
                    return Ok(device);
                }
            }
            eprintln!(
                "remote-studio: saved stereo output '{id}' is unavailable; using the system default"
            );
        }
        return host
            .default_output_device()
            .ok_or_else(|| "No default audio output device".into());
    };
    let mut devices = host.output_devices()?.filter(|device| {
        device
            .description()
            .is_ok_and(|description| description.name() == name)
    });
    let device = devices
        .next()
        .ok_or_else(|| format!("Audio output device '{name}' was not found"))?;
    if devices.next().is_some() {
        return Err(format!("More than one audio output device is named '{name}'").into());
    }
    Ok(device)
}

fn choose_output_device(output: &mut impl Write) -> Result<cpal::Device, Box<dyn Error>> {
    let mut devices: Vec<_> = cpal::default_host()
        .output_devices()?
        .filter_map(|device| {
            let config = device.default_output_config().ok()?;
            if config.channels() != 2 {
                return None;
            }
            let description = device.description().ok()?;
            Some((device, description, config.sample_rate()))
        })
        .collect();
    if devices.is_empty() {
        return Err("No stereo output devices are available".into());
    }

    let mut input = io::stdin().lock();
    writeln!(output, "Stereo output devices:")?;
    for (index, (_, description, rate)) in devices.iter().enumerate() {
        writeln!(
            output,
            "  {}. {} ({rate} Hz)",
            index + 1,
            description.name().trim()
        )?;
    }
    let mut line = String::new();
    loop {
        write!(output, "Choose output [1–{}]: ", devices.len())?;
        output.flush()?;
        line.clear();
        if input.read_line(&mut line)? == 0 {
            return Err("No audio output device was selected".into());
        }
        if let Ok(number) = line.trim().parse::<usize>() {
            if (1..=devices.len()).contains(&number) {
                return Ok(devices.swap_remove(number - 1).0);
            }
        }
        writeln!(output, "Enter a number from the list.")?;
    }
}

fn process_block(
    plugin: &mut Plugin,
    buffers: &mut AudioBuffers,
    mut run: Option<&mut Run>,
    held: &mut HeldMidi,
    output: &mut [f32],
) -> vst3_host::Result<bool> {
    let Some(frames) = NonZeroU32::new((output.len() / 2) as u32) else {
        return Ok(false);
    };
    let mut finished = false;
    if let Some(run) = run.as_deref_mut() {
        if run.cancel.load(Ordering::Relaxed)
            || run.frame > run.schedule.events().last().unwrap().frame
        {
            held.release(plugin)?;
            finished = true;
        } else {
            for event in run.schedule.block(run.frame, frames) {
                let midi = MidiEvent::from_midi_bytes(&event.midi).expect("validated MIDI");
                let offset = (event.frame - run.frame) as i32;
                plugin.send_midi_event_at(midi, offset)?;
                held.update(event.midi);
                if let Some(diagnostics) = &mut run.diagnostics {
                    if diagnostics.dispatched.len() < diagnostics.dispatched.capacity() {
                        diagnostics
                            .dispatched
                            .push((event.frame, run.frame, offset, event.midi));
                    }
                }
            }
            run.frame += u64::from(frames.get());
        }
    }
    buffers.block_size = frames.get() as usize;
    for channel in &mut buffers.outputs {
        // vst3-host uses the vector length as the process frame count. The capacity
        // was reserved for a full block, including when the device requests fewer frames.
        channel.resize(buffers.block_size, 0.0);
    }
    buffers.clear();
    plugin.process_audio(buffers)?;
    for (index, frame) in output.chunks_exact_mut(2).enumerate() {
        frame[0] = buffers.outputs[0][index];
        frame[1] = buffers.outputs[1][index];
    }
    if let Some(diagnostics) = run.and_then(|run| run.diagnostics.as_mut()) {
        diagnostics.peak = output
            .iter()
            .fold(diagnostics.peak, |peak, sample| peak.max(sample.abs()));
    }
    Ok(finished)
}

struct HeldMidi {
    notes: [[u32; 128]; 16],
    pedals: [[bool; 3]; 16],
}

impl Default for HeldMidi {
    fn default() -> Self {
        Self {
            notes: [[0; 128]; 16],
            pedals: [[false; 3]; 16],
        }
    }
}

impl HeldMidi {
    fn update(&mut self, [status, number, value]: [u8; 3]) {
        let channel = usize::from(status & 15);
        match status & 0xf0 {
            0x90 if value != 0 => self.notes[channel][usize::from(number)] += 1,
            0x80 | 0x90 => {
                let count = &mut self.notes[channel][usize::from(number)];
                *count = count.saturating_sub(1);
            }
            0xb0 => {
                if let Some(index) = PEDALS.iter().position(|cc| *cc == number) {
                    self.pedals[channel][index] = value != 0;
                }
            }
            _ => unreachable!("validated MIDI"),
        }
    }

    fn release(&mut self, plugin: &mut Plugin) -> vst3_host::Result<()> {
        for (index, (notes, pedals)) in self.notes.iter_mut().zip(&mut self.pedals).enumerate() {
            let channel = MidiChannel::from_index(index as u8).unwrap();
            for (note, count) in notes.iter_mut().enumerate() {
                if *count != 0 {
                    plugin.send_midi_note_off(note as u8, channel)?;
                    *count = 0;
                }
            }
            for (pedal, controller) in pedals.iter_mut().zip(PEDALS) {
                if *pedal {
                    plugin.send_midi_cc(controller, 0, channel)?;
                    *pedal = false;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_each_clip_episode_once_even_without_console_polling() {
        let mut clip = ClipMonitor::default();
        clip.observe(&[0.999, -0.999]);
        assert_eq!(clip.episodes.load(Ordering::Relaxed), 0);

        clip.observe(&[0.0, -1.0]);
        let first_clip = clip.last_clip.unwrap();
        clip.note_clip_at(first_clip + Duration::from_millis(200));
        clip.note_clip_at(first_clip + Duration::from_millis(400));
        clip.observe(&[0.0, 0.0]);
        assert_eq!(clip.episodes.load(Ordering::Relaxed), 1);

        clip.note_clip_at(first_clip + Duration::from_millis(700));
        assert_eq!(clip.episodes.load(Ordering::Relaxed), 2);
    }
}
