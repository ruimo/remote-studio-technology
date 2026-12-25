# Remote Studio Technology (RST)

Remote instrument hosting with sample-accurate event scheduling.

`remote-studio` hosts a VST3 instrument on a receiving machine. A sequencer or other client sends timestamped performance events over TCP. The receiver buffers the run and schedules the events on its own audio clock, so network jitter does not spread notes intended for the same sample. The current wire protocol carries three-byte MIDI messages. Playback needs one local VST3 instrument and a stereo output device on the receiver.

The audio receiver runs on macOS. The MIDI file sender and timing diagnostic work without macOS audio dependencies.

## Install

With a current stable Rust toolchain:

```sh
cargo install --locked --git https://github.com/ruimo/remote-studio-technology
```

## Play a MIDI file

1. On the Mac, start `remote-studio` with a VST3 instrument installed on that machine:

   ```sh
   remote-studio serve 127.0.0.1:47131 '/Library/Audio/Plug-Ins/VST3/Your Instrument.vst3'
   ```

2. In another terminal, send a MIDI file:

   ```sh
   remote-studio play 127.0.0.1:47131 /path/to/performance.mid
   ```

   Press Ctrl+C in the sender to disconnect and stop playback. To send from another machine, use the Mac's LAN IP in both commands instead of `127.0.0.1`. Use a trusted LAN: the receiver accepts plain TCP connections without authentication.

The sender reads Standard MIDI File format 0 or 1 with ticks-per-beat timing (up to 16 MiB). It follows tempo changes and sends Note On, Note Off, and Control Change. Other MIDI messages, including program changes, pitch bends, and SysEx, are skipped with a count. The instrument and its sound are selected on the Mac; Control Change depends on the instrument's VST3 MIDI mappings.

### Instrument sound and output

- Append a `.vstpreset` file after the instrument path to load a sound at startup.
- Use `serve --editor` to open the instrument's native window. Closing it stops the receiver.
- The Mac's default stereo device is used unless you pass `--choose-output` to pick one interactively, or `--output-device 'Exact Device Name'` to select one by name.

### Klavier and other clients

[Klavier](https://github.com/ruimo/klavier) can send scores directly. In **File → Preference → Remote DAW**, enter the receiver's IP and port, then use Play and Stop as usual. Clear the address to return to local MIDI.

See [the wire protocol](PROTOCOL.md) to integrate another sequencer. The `remote_studio_technology::protocol` Rust module exposes the framing and timed-event types.

## Diagnostics

Check the sample placement of two simultaneous MIDI events:

```sh
printf '1000 144 60 96\n1000 144 64 96\n' | remote-studio timing-check 48000 128
```

Both events land at frame 48, offset 48 within the first block. Each input line contains a relative timestamp in microseconds followed by three decimal MIDI bytes. Use `REMOTE_STUDIO_PLAYBACK_DIAGNOSTICS=1` when starting the receiver to log the planned frames, dispatched block offsets, and peak output level for each run.

## License

[Apache License 2.0](LICENSE). Copyright 2026 Shisei Hanai. The receiver originated in [Klavier](https://github.com/ruimo/klavier/commit/5da58dc).
