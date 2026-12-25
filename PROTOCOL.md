# Remote Studio Technology wire protocol

The receiver accepts one client at a time and one playback run per TCP connection. Connect to a receiver on a trusted network. The receiver chooses the instrument and audio device locally.

## Greeting

The client sends `REMOTE-STUDIO 2 <app-version>\n` and waits for the receiver's greeting in the same format. The receiver and client must agree on protocol version `2`. The app release is one whitespace-free token and can differ between peers. For compatibility with Klavier the receiver also accepts `KLAVIER-DAW 1 0.1.0\n` and replies with that exact greeting. Both modes use the same playback framing below.

All control lines are UTF-8 and LF-terminated, with a maximum of 256 bytes including the LF. Numbers in control lines are decimal.

## Playback

The client sends `PLAY <run-id> <count>\n` followed immediately by `count` binary records, each exactly 11 bytes:

| Field | Encoding |
| --- | --- |
| Timestamp | Unsigned 64-bit big-endian microseconds relative to playback start |
| MIDI | Three bytes: status, data 1, and data 2 |

The run ID is an unsigned 64-bit integer. The count must be between 1 and 100,000. Timestamps must be nondecreasing and no more than 24 hours from playback start. Send Note Off (`0x8n`), Note On (`0x9n`), or Control Change (`0xBn`) on any MIDI channel, with two 7-bit data bytes. Equal timestamps retain their input order and land on the same sample. The receiver rounds timestamps to the nearest sample frame, with halfway values rounded up.

The receiver validates the run before enqueueing it, then sends `PLAYING <run-id>\n`. During playback, send `PING <run-id>\n` about once per second; the receiver replies `PONG <run-id>\n`. A matching `STOP <run-id>\n` discards pending events and releases active notes and pedals. Five seconds without a matching heartbeat or a disconnected client also ends the run and releases notes and pedals. The receiver sends `FINISHED <run-id>\n` after natural completion or a successful stop. It may send `ERROR <message>\n` on failure. The connection closes after the run.
