# Remote Studio Technology wire protocol

The receiver accepts one client at a time and one playback run per TCP connection. Connect to a receiver on a trusted network. The receiver chooses the instrument and audio device locally.

## Version 3: Protocol Buffers

[The proto3 schema](protocol/remote_studio_v3.proto) is the wire contract. Use it to generate bindings for your language, for example `protoc -I protocol --python_out=. protocol/remote_studio_v3.proto` for Python. Protocol Buffers also has bindings for Go, Java, C++, and other languages, and field numbers let messages gain optional fields without changing their existing encoding. The Rust module is `remote_studio_technology::protocol::binary`.

### Connection and framing

1. The client sends the five-byte preface `00 52 53 54 0a` (hex) and waits for the receiver to send the same preface.
2. The client sends a `Frame` containing `hello` with `protocol_version = 3`. The receiver replies with its own `hello`, or with `error` and closes the connection. `app_version` is a nonempty token without ASCII whitespace and can differ between the peers.
3. The client sends a `Frame` containing `play` and waits for `playing` or `error`.

After the preface, each frame is a four-byte unsigned big-endian length followed by exactly that many bytes of serialized `remote_studio.v3.Frame`. The length excludes the prefix and must be nonzero. A `play` frame can contain up to 2 MiB of serialized data; other frames are limited to 4 KiB. No line delimiters are used. A frame must contain a recognized `message` variant. Each peer has five seconds to send its greeting; the client has five seconds to upload the play request after the greeting.

### Playback

`Play` contains a 64-bit unsigned `run_id` and 1–100,000 `events`. Each event contains a timestamp in microseconds relative to playback start, an unsigned `type_id`, and a variable-length byte `payload`. Timestamps must be nondecreasing and at most 24 hours from playback start. Equal timestamps retain their input order and land on the same sample. The receiver rounds timestamps to the nearest sample frame, with halfway values rounded up.

| Event type | Payload |
| --- | --- |
| `1`: MIDI 1.0 channel message | Three bytes: status, data 1, and data 2. Send Note Off (`0x8n`), Note On (`0x9n`), or Control Change (`0xBn`) on any channel, with two 7-bit data bytes. |

Type `0` is invalid. Additional types can define payloads of different sizes and formats, such as MIDI 2.0 UMP or instrument parameter changes. The current receiver plays only type `1`; it rejects a request containing an unsupported type or invalid payload before scheduling any events. Keep existing Protobuf field numbers and type IDs when extending the schema; assign new IDs for new event semantics.

The receiver sends `playing` with the run ID after validating and enqueueing the full request. During playback the client sends `ping` with the same ID about once per second; the receiver replies `pong`. A matching `stop` discards pending events and releases active notes and pedals. Five seconds without a matching heartbeat or a disconnected client also ends the run and releases notes and pedals. The receiver sends `finished` after natural completion or a successful stop. It may send `error` with a diagnostic on failure. The connection closes after the run.

## Version 2: legacy MIDI framing

The receiver also accepts the version 2 text greeting. The CLI retries version 2 on a new connection if an older receiver explicitly rejects the binary preface as an invalid text handshake.

The client sends `REMOTE-STUDIO 2 <app-version>\n` and waits for the receiver's greeting in the same format. The receiver and client must agree on protocol version `2`. The app release is one whitespace-free token and can differ between peers. All control lines are UTF-8 and LF-terminated, with a maximum of 256 bytes including the LF. Numbers in control lines are decimal.

The client sends `PLAY <run-id> <count>\n` followed immediately by `count` binary records, each exactly 11 bytes:

| Field | Encoding |
| --- | --- |
| Timestamp | Unsigned 64-bit big-endian microseconds relative to playback start |
| MIDI | Three bytes: status, data 1, and data 2 |

The run ID is an unsigned 64-bit integer. The count must be between 1 and 100,000. Timestamps must be nondecreasing and no more than 24 hours from playback start. Send Note Off (`0x8n`), Note On (`0x9n`), or Control Change (`0xBn`) on any MIDI channel, with two 7-bit data bytes. Equal timestamps retain their input order and land on the same sample. The receiver rounds timestamps to the nearest sample frame, with halfway values rounded up.

The receiver validates the run before enqueueing it, then sends `PLAYING <run-id>\n`. During playback, send `PING <run-id>\n` about once per second; the receiver replies `PONG <run-id>\n`. A matching `STOP <run-id>\n` discards pending events and releases active notes and pedals. Five seconds without a matching heartbeat or a disconnected client also ends the run and releases notes and pedals. The receiver sends `FINISHED <run-id>\n` after natural completion or a successful stop. It may send `ERROR <message>\n` on failure. The connection closes after the run.
