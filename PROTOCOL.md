# Remote Studio Technology wire protocol

[日本語](#日本語)

The receiver accepts one request per TCP connection. Playback, instrument, and recording requests run one at a time, including AIFF transfers. The receiver can answer `get_output_level` on a separate connection while another request is active. Other requests can wait in a bounded queue and get an `error` if that queue is full or the request waits too long. Connect to a receiver on a trusted network. The receiver chooses the instrument and audio device locally.

## Version 3: Protocol Buffers

[The proto3 schema](protocol/remote_studio_v3.proto) is the wire contract. Use it to generate bindings for your language, for example `protoc -I protocol --python_out=. protocol/remote_studio_v3.proto` for Python. Protocol Buffers also has bindings for Go, Java, C++, and other languages, and field numbers let messages gain optional fields without changing their existing encoding. The Rust module is `remote_studio_technology::protocol::binary`.

### From connection to playback completion

A playback connection carries the preface exchange, the `hello` exchange, and one playback run, in that order. Until the receiver accepts playback, the client sends first at each step and waits for the receiver's reply. A parameter connection uses the same handshake and closes after its single reply.

```mermaid
stateDiagram-v2
    state "Awaiting preface reply" as Preface
    state "Awaiting hello reply" as Hello
    state "Awaiting play reply" as Play
    state "Playing" as Playing
    state "Connection closed" as Closed

    [*] --> Preface: Send preface
    Preface --> Hello: Send hello
    Hello --> Play: Send play
    Play --> Playing: Reply with playing
    Playing --> Closed: Reply with finished
    Playing --> Closed: Timeout or disconnect
    Preface --> Closed: Mismatch or read failure
    Hello --> Closed: Reply with error
    Play --> Closed: Reply with error
    Closed --> [*]
```

- **Connection**: The client opens a TCP connection and sends the preface. Once the receiver echoes the preface, the client sends `hello`. After receiving the receiver's `hello`, the client sends `play`.
- **Playback start**: The receiver validates and queues the request, then replies with `playing`.
- **Playback end**: The receiver sends `finished` after natural completion or a successful `stop` with the same run ID. On a `ping` timeout or disconnect, the receiver ends playback and performs MIDI cleanup.
- **Closure before playback**: A preface mismatch or read failure closes the connection. If the receiver encounters an unsupported version or rejects the play request, for example, it replies with `error` and closes the connection.

#### Run ID (`run_id`)

`run_id` is an unsigned 64-bit integer that identifies the playback request an operation or reply belongs to. If a client process sends multiple playback requests, assign a unique ID to each request. Starting at `1` and incrementing by `1` for each new request is sufficient. Keep incrementing across TCP reconnects. Client processes do not need to coordinate their IDs.

Use the same ID as in `play` for the corresponding `playing`, `ping`, `pong`, `stop`, and `finished` messages. The receiver only acts on `ping` and `stop` messages whose ID matches the current run.

#### What the client can do during playback

After receiving `playing`, the client can send the following messages with the same `run_id` as the playback request:

- **`ping`: Keep the connection alive.** The receiver replies with `pong` and playback continues. The current client sends `ping` about once per second. If no matching `ping` arrives for five seconds, the receiver ends playback. See [Heartbeat](#heartbeat).
- **`stop`: End playback early.** The receiver discards pending events, performs MIDI cleanup, and, if successful, sends `finished` and closes the connection. See [Stopping and completion](#stopping-and-completion).

### Connection and framing

1. The client sends the five-byte preface `00 52 53 54 0a` (hex) and waits for the receiver to send the same preface.
2. The client sends a `Frame` containing `hello` with `protocol_version = 3` and its client name. The receiver replies with its own `hello` and receiver name, or with `error` and closes the connection. Both use the `name` field, a nonempty string that may contain spaces. Names identify the sender and do not need to match. The protocol version must match.
3. The client sends a `Frame` containing `play`, `get_parameters`, `set_parameters`, `get_preset`, `set_preset`, `start_recording`, `stop_recording`, or `get_output_level` and waits for the corresponding reply or `error`.

The `protocol_version` field identifies the RST wire protocol version. The `.proto` file's `syntax = "proto3"` selects the Protocol Buffers schema syntax and is independent of the version sent in `hello`.

`remote-studio serve --name <name>` sends the configured name in the receiver's `hello.name`. When LAN discovery is enabled, it also uses that name as the DNS-SD service instance name and the `name` TXT value for `_remote-studio._tcp`. The CLI limits `--name` to 63 UTF-8 bytes for DNS-SD. If `--name` is omitted, the receiver sends `remote-studio-receiver` in `hello.name`. The Protobuf schema and protocol version are unchanged.

For a nonzero unsupported protocol version in `hello`, the receiver sends `Frame.error` instead of its own `hello`, then closes the connection:

| Condition | `Frame.error` string (examples for a receiver at version 3) |
| --- | --- |
| Client version is lower | `CLIENT_PROTOCOL_TOO_OLD client=2 receiver=3` |
| Client version is higher | `CLIENT_PROTOCOL_TOO_NEW client=4 receiver=3` |

The first token is the error code. The `client` and `receiver` values are decimal protocol versions. A missing or zero `protocol_version` is an invalid greeting.

After the preface, each frame is a four-byte unsigned big-endian length followed by exactly that many bytes of serialized `remote_studio.v3.Frame`. The length excludes the prefix and must be nonzero. `preset_snapshot` and `set_preset` frames are limited to 32 MiB; `play`, `parameters`, and `set_parameters` to 2 MiB; `recording_chunk` to 64 KiB + 16 bytes; other frames to 4 KiB. No line delimiters are used. A frame must contain a recognized `message` variant. Each peer has five seconds to send its greeting; the client has five seconds to upload the request after the greeting.

#### Wire examples

Each dump shows the byte offset, transmitted bytes, and ASCII representation, from left to right. Offsets are hexadecimal and start at `00` in each dump.

**Preface, in both directions**

```text
00000000: 00 52 53 54 0a                                   .RST.
```

At offset `00` is a NUL byte, at `01`–`03` is ASCII `RST`, and at `04` is a line feed (LF).

**Unsupported versions, receiver to client**

`CLIENT_PROTOCOL_TOO_OLD` (client at version 2):

```text
00000000: 00 00 00 2d 42 2b 43 4c 49 45 4e 54 5f 50 52 4f  ...-B+CLIENT_PRO
00000010: 54 4f 43 4f 4c 5f 54 4f 4f 5f 4f 4c 44 20 63 6c  TOCOL_TOO_OLD cl
00000020: 69 65 6e 74 3d 32 20 72 65 63 65 69 76 65 72 3d  ient=2 receiver=
00000030: 33                                               3
```

`CLIENT_PROTOCOL_TOO_NEW` (client at version 4):

```text
00000000: 00 00 00 2d 42 2b 43 4c 49 45 4e 54 5f 50 52 4f  ...-B+CLIENT_PRO
00000010: 54 4f 43 4f 4c 5f 54 4f 4f 5f 4e 45 57 20 63 6c  TOCOL_TOO_NEW cl
00000020: 69 65 6e 74 3d 34 20 72 65 63 65 69 76 65 72 3d  ient=4 receiver=
00000030: 33                                               3
```

In both frames, `00`–`03` is the 45-byte body length. At `04`–`05`, `42` is the tag for `Frame.error` (field 8) and `2b` is the 43-byte string length. The UTF-8 error string occupies `06`–`30`.

**`hello`, client to receiver (`name = "remote-studio-client"`)**

```text
00000000: 00 00 00 1a 0a 18 08 03 12 14 72 65 6d 6f 74 65  ..........remote
00000010: 2d 73 74 75 64 69 6f 2d 63 6c 69 65 6e 74        -studio-client
```

**`hello`, receiver to client without the optional preset capability (`name = "remote-studio-receiver"`)**

```text
00000000: 00 00 00 1c 0a 1a 08 03 12 16 72 65 6d 6f 74 65  ..........remote
00000010: 2d 73 74 75 64 69 6f 2d 72 65 63 65 69 76 65 72  -studio-receiver
```

| Offset | Meaning |
| --- | --- |
| `00`–`03` | Frame body length: 26 bytes for the client, 28 for the receiver. |
| `04`–`05` | `0a` is the tag for `Frame.hello` (field 1). The embedded `Hello` is 24 bytes (`18`) for the client, 26 (`1a`) for the receiver. |
| `06`–`07` | `08` is the tag for `Hello.protocol_version` (field 1), followed by the varint `03`. |
| `08`–`09` | `12` is the tag for `Hello.name` (field 2). The UTF-8 name is 20 bytes (`14`) for the client, 22 (`16`) for the receiver. |
| `0a` onward | The UTF-8 name. |

**`play`, client to receiver (`run_id = 42`)**

This example starts MIDI note 60 on channel 1 at playback start and stops it two seconds later.

```text
00000000: 00 00 00 1a 12 18 08 2a 12 07 10 01 1a 03 90 3c  .......*.......<
00000010: 40 12 0b 08 80 89 7a 10 01 1a 03 80 3c 00        @.....z.....<.
```

| Offset | Meaning |
| --- | --- |
| `00`–`03` | Frame body length: 26 bytes, excluding the four-byte prefix. |
| `04`–`05` | `12` is the tag for `Frame.play` (field 2); `18` is the 24-byte length of the embedded `Play`. |
| `06`–`07` | `08` is the tag for `Play.run_id` (field 1); `2a` is the varint for 42. |
| `08`–`09` | `12` is the tag for `Play.events` (field 2); `07` is the length of the first `Event`. `timestamp_us = 0` is omitted because it is the default value. |
| `0a`–`0d` | `10 01` sets `Event.type_id` (field 2) to 1, a MIDI 1.0 channel message. `1a 03` marks a three-byte `Event.payload` (field 3). |
| `0e`–`10` | `90 3c 40`: channel 1 Note On, note 60, velocity 64. |
| `11`–`12` | `12` is the next `events` tag; `0b` is the 11-byte length of the second `Event`. |
| `13`–`16` | `08` is the tag for `Event.timestamp_us` (field 1). The high bit signals continuation in `80` and `89`; `7a` ends the varint. Its value is `0 + 9 × 128 + 122 × 128² = 2,000,000` microseconds (two seconds). |
| `17`–`1a` | `10 01` again sets `type_id` to 1; `1a 03` marks a three-byte payload. |
| `1b`–`1d` | `80 3c 00`: channel 1 Note Off, note 60, release velocity 0. |

**`playing`, receiver to client (`run_id = 42`)**

```text
00000000: 00 00 00 04 1a 02 08 2a                          .......*
```

At `00`–`03` is the four-byte body length. At `04`–`05`, `1a` is the tag for `Frame.playing` (field 3) and `02` is the length of the embedded `RunId`. At `06`–`07`, `08` is the tag for `RunId.run_id` (field 1) and `2a` is the varint for 42.

**`error`, receiver to client (if the first event uses `type_id = 2`)**

```text
00000000: 00 00 00 1b 42 19 55 6e 73 75 70 70 6f 72 74 65  ....B.Unsupporte
00000010: 64 20 65 76 65 6e 74 20 74 79 70 65 3a 20 32     d event type: 2
```

At `00`–`03` is the 27-byte body length. At `04`–`05`, `42` is the tag for `Frame.error` (field 8) and `19` is the 25-byte string length. The UTF-8 string `Unsupported event type: 2` occupies `06`–`1e`.

### Playback

`Play` contains a 64-bit unsigned `run_id` and 1–100,000 `events`. Each event contains a timestamp in microseconds relative to playback start, an unsigned `type_id`, and a variable-length byte `payload`. Timestamps must be nondecreasing and at most 24 hours from playback start. Equal timestamps retain their input order and land on the same sample. The receiver rounds timestamps to the nearest sample frame, with halfway values rounded up.

| Event type | Payload |
| --- | --- |
| `1`: MIDI 1.0 channel message | Three bytes: status, data 1, and data 2. Send Note Off (`0x8n`), Note On (`0x9n`), or Control Change (`0xBn`) on any channel, with two 7-bit data bytes. |

Type `0` is invalid. Additional types can define payloads of different sizes and formats, such as MIDI 2.0 UMP or instrument parameter changes. The current receiver plays only type `1`; it rejects a request containing an unsupported type or invalid payload before scheduling any events. Keep existing Protobuf field numbers and type IDs when extending the schema; assign new IDs for new event semantics.

The receiver sends `playing` with the run ID after validating and enqueueing the full request.

### Stereo output levels

Receivers that advertise `hello.output_levels = true` support these optional protocol 3 requests:

- Send `get_output_level` on a new connection to read one `output_level`. This works before, during, and after playback, whether or not a recording is in progress.
- Set `play.report_output_levels = true` to receive `output_level` updates on the playback connection between `playing` and `finished`. The receiver sends the latest newly completed window as available, about every 100 ms. A level update does not replace `ping` or `pong`.

`left_peak` and `right_peak` are absolute sample peaks in the stereo signal sent to the output device. `1.0` is full scale; higher values are possible. Each window spans `max(1, floor(sample_rate / 10))` stereo frames. `end_frame` is the number of frames observed through that window since the receiver started its audio stream; a zero value means no window has completed. A repeated `end_frame` indicates the same window. The receiver keeps only the latest window and does not stop playback or recording based on level.

### VST3 parameters

- Send `get_parameters` to receive `parameters`: the instrument's class ID and name, and its exposed parameter IDs, names, current normalized values, units, step counts, and read-only and automation flags. A step count of zero means continuous; `n > 0` means `n + 1` discrete positions.
- Send `set_parameters` with the same `class_id` and 1–2,048 `{id, normalized_value}` pairs. Each value must be a finite number in `[0, 1]`, independent of its display unit. The receiver rejects a class ID mismatch, unknown or read-only IDs, duplicate IDs and invalid values before applying any changes. Omitted IDs keep their current values. The receiver sends `parameters_set` after an audio block has processed the update. Plug-ins can quantize values; query again to read their current values.

Open a new connection for each request. A sequencer can save the class ID and desired values in the song file, restore them before playback, and wait for `parameters_set` before sending `play` on a new connection. The parameter commands do not transfer a `.vstpreset` or change the instrument; the receiver's loaded preset supplies the starting sound. The new messages are optional in protocol version 3; receivers that predate them return an error, and MIDI playback requests are unchanged.

### VST3 preset transfer

- `get_preset` returns `preset_snapshot` with the current instrument's complete `.vstpreset` data, display name, and current writable automation values.
- `set_preset` accepts `.vstpreset` data with a basename (for example `Piano-1.vstpreset`) and optional parameter values. The receiver rejects an invalid preset, a name containing a path, or a class ID different from the loaded plug-in. Optional values are applied after the state restore to synchronize the controller and processor. `preset_set` is sent after audio processing resumes. External resources such as samples are resolved by the plug-in on the receiver.

Supporting receivers advertise `hello.vst3_presets = true`. A client can set `play.expected_class_id` to the class ID it prepared; a supporting receiver replies with `VST3_CLASS_MISMATCH` instead of playing if the instrument has changed. Open a new connection for each operation. Paths on the sequencer do not need to exist on the receiver.

Receivers that advertise `hello.vst3_preset_changes = true` accept `get_preset.after`. Send an empty `PresetRevision` to establish a baseline for the open song, then pass the revision from each successful `preset_revision` or `preset_snapshot` reply on the next check. The receiver returns `preset_revision` without writing a file when the sound is unchanged, still being edited, or the receiver instance changed. After a reported plug-in edit settles, it returns `preset_snapshot` with the new revision. An unconditional `get_preset` still works and can also return a revision with its snapshot. A `preset_set` reply can supply the baseline for the restored sound.

### AIFF recording

Receivers that advertise `hello.aiff_recording = true` support recording the stereo output at the device sample rate as 24-bit PCM AIFF. Open one connection to start recording, a new connection for each playback, and a final connection to stop and download. Recording continues after playback finishes until stopped. The receiver shares one recorder between its terminal and network clients.

- Send `start_recording` with a unique client-chosen `id` of 1–128 ASCII letters, digits, underscores, or hyphens. The receiver replies with `recording_started` and the same ID. While that ID is active, a duplicate start returns the same acknowledgement without restarting capture. A competing start gets an error.
- Send `stop_recording` with the same ID. The receiver finalizes the AIFF, replies with `recording_stopped.byte_len`, then sends `recording_chunk` frames until their concatenated `data` reaches that byte count. Each chunk carries 1–65,536 bytes. An `error` or premature disconnect means the client did not receive the complete recording.
- The latest remote result stays available by ID until another remote recording finishes or fails, or the receiver restarts. Repeat `stop_recording` to download it again. An unknown ID cannot stop another recording; the ID identifies a take and is not a credential.

#### Automated recording from a sequencer

1. Check that the receiver advertises `hello.aiff_recording = true`. Send `start_recording` with a new recording ID and wait for `recording_started`.
2. Send `play` on a new connection and wait for `finished` with the matching `run_id`.
3. If the receiver also advertises `hello.output_levels = true`, use [`get_output_level`](#stereo-output-levels) on a new connection for each reading after playback to capture the decay. For example, the sequencer can wait until both channel peaks remain below a threshold for a chosen interval. Skip readings with `end_frame = 0` and don't count the same `end_frame` twice. The sequencer decides when to stop.
4. Send `stop_recording` with the recording ID on a new connection and save the AIFF. For unattended batch recording, repeat these steps for each song with a new recording ID, waiting for the complete AIFF transfer before starting the next take.

### Heartbeat

During playback the client sends `ping` with the same run ID, and the receiver replies `pong`. If the receiver goes five seconds without a matching `ping`, or the client disconnects, the receiver ends the run and performs the MIDI cleanup described below. The current client sends `ping` about once per second.

### Stopping and completion

When the receiver gets a `stop` with the same run ID, it discards pending events and performs MIDI cleanup: on each channel, it sends Note Off for active notes and sends Control Change with value 0 for controllers 64, 66, and 67 whose last value was nonzero. The receiver sends `finished` after natural completion or a successful stop. It may send `error` with a diagnostic on failure. The connection closes after the run.

## 日本語

[English](#remote-studio-technology-wire-protocol)

受信機は TCP 接続ごとに要求を 1 件受け付けます。再生・音源設定・録音の要求（AIFF 転送を含む）は 1 件ずつ処理します。他の要求を処理中でも、別接続の `get_output_level` には応答できます。それ以外の要求は順番を待ち、待ち行列に空きがない場合や待機時間を超えた場合は `error` が返ります。信頼できるネットワーク内で接続してください。音源とオーディオデバイスは受信側で選びます。

### バージョン 3：Protocol Buffers

通信メッセージの定義は [proto3 スキーマ](protocol/remote_studio_v3.proto)にあります。このスキーマから使用する言語向けのコードを生成できます。たとえば Python の場合は `protoc -I protocol --python_out=. protocol/remote_studio_v3.proto` を実行します。Go、Java、C++ などにも対応しています。Protocol Buffers ではフィールド番号で各フィールドを識別するため、既存フィールドのエンコードを変えずに任意項目を追加できます。Rust では `remote_studio_technology::protocol::binary` モジュールを使えます。

#### 接続から再生終了までの流れ

再生用の TCP 接続では、プリアンブルと `hello` をこの順に交換し、1 回の再生を行います。再生が受理されるまでは、各段階でクライアントが先に送り、受信機の応答を待ちます。パラメータの取得・設定でも同じ手順で接続し、要求 1 件への返信後に接続を閉じます。

```mermaid
stateDiagram-v2
    state "プリアンブル応答待ち" as Preface
    state "hello 応答待ち" as Hello
    state "再生要求の応答待ち" as Play
    state "再生中" as Playing
    state "接続終了" as Closed

    [*] --> Preface: プリアンブル送信
    Preface --> Hello: hello 送信
    Hello --> Play: play 送信
    Play --> Playing: playing 返信
    Playing --> Closed: finished 返信
    Playing --> Closed: タイムアウト・切断
    Preface --> Closed: 不一致・受信失敗
    Hello --> Closed: error 返信
    Play --> Closed: error 返信
    Closed --> [*]
```

- **接続**：TCP 接続後、クライアントがプリアンブルを送ります。受信機が同じプリアンブルを返すとクライアントは `hello` を送り、受信機の `hello` を受け取ると `play` を送ります。
- **再生開始**：受信機は要求を検証し、再生キューに入れて `playing` を返します。
- **再生終了**：自然終了した場合、または同じ再生 ID の `stop` による停止が成功した場合、受信機は `finished` を返します。`ping` のタイムアウトや切断の場合は、再生を終了して MIDI の終了処理を行います。
- **再生前の接続終了**：プリアンブルが一致しないか受信に失敗すると、接続を閉じます。未対応バージョンや再生要求の拒否などの場合は、受信機が `error` を返して接続を閉じます。

##### 再生 ID（`run_id`）

`run_id` は、どの再生要求に対する応答や操作かを識別するための符号なし 64 ビット整数です。同じクライアントプロセスから複数の再生要求を送る場合は、要求ごとに一意の ID を割り当てます。通常は起動時に `1` から始め、TCP 接続を張り直しても、新しい再生要求ごとに `1` ずつ増やせば十分です。クライアントプロセス間で ID を調整する必要はありません。

同じ再生に対する `playing`、`ping`、`pong`、`stop`、`finished` には、`play` と同じ ID を使います。受信機は現在の再生と ID が一致する `ping` と `stop` だけを処理します。

##### 再生中にできること

`playing` を受け取った後、クライアントは再生要求と同じ `run_id` を付けて次のメッセージを送れます。

- **`ping`：接続を維持する。** 受信機は `pong` を返し、再生はそのまま続きます。現行クライアントは約 1 秒間隔で送ります。同じ `run_id` の `ping` が 5 秒間届かないと、受信機は再生を終了します。詳しくは[接続の維持](#接続の維持)を参照してください。
- **`stop`：再生を途中で止める。** 受信機は未処理のイベントを破棄し、MIDI の終了処理に成功したら `finished` を返して接続を閉じます。詳しくは[停止と終了](#停止と終了)を参照してください。

#### 接続とフレーム形式

以下の 16 進ダンプは、左からオフセット、送信バイト列、ASCII 表示です。表のオフセットは各ダンプの先頭を `00` とします。

1. クライアントは接続の先頭に 5 バイトのプリアンブル `00 52 53 54 0a`（16 進数）を送り、受信機から同じプリアンブルが返るのを待ちます。

   クライアント → 受信機：

   ```text
   00000000: 00 52 53 54 0a                                   .RST.
   ```

   受信機 → クライアント：

   ```text
   00000000: 00 52 53 54 0a                                   .RST.
   ```

   両方向とも同じバイト列です。

   | オフセット（16 進） | バイト列 | 意味 |
   | --- | --- | --- |
   | `00` | `00` | 先頭の NUL バイト。 |
   | `01`–`03` | `52 53 54` | ASCII の `R`、`S`、`T`。 |
   | `04` | `0a` | 改行（LF）。 |

2. クライアントは `protocol_version = 3` とクライアント名を `hello` に入れて送ります。受信機は同じプロトコルバージョンと受信機名を自身の `hello` に入れて返します。エラー時は `error` を返して接続を閉じます。

   - `protocol_version` は **RST の通信プロトコルのバージョン**です。メッセージの形式や通信の手順を双方が同じように解釈できるよう、この接続では双方が `3` を送ります。
   - `name` は **送信側の名前**です。クライアントはクライアント名（例：`Klavier Client`）、受信機は受信機名を送ります。名前は空でない文字列で、空白を含めて構いません。双方で一致させる必要はありません。
   - `remote-studio serve --name <name>` で指定した名前は、受信機の `hello.name` に入ります。LAN 広告が有効な場合は、同じ名前を DNS-SD サービス（`_remote-studio._tcp`）のインスタンス名と TXT レコードの `name` にも使います。DNS-SD に合わせて `--name` は UTF-8 で最大 63 バイトです。省略時は `hello.name` に `remote-studio-receiver` を送ります。Protobuf スキーマとプロトコルバージョンは変わりません。
   - `.proto` ファイルの `syntax = "proto3"` は **Protocol Buffers のスキーマ構文**の指定です。これは `hello` で送るバージョン番号とは無関係です。

   クライアントが `hello` で未対応のプロトコルバージョンを指定した場合、受信機は自身の `hello` の代わりに `Frame.error` を返し、接続を閉じます。以下は受信機がバージョン 3 の場合の例です。

   | 条件 | `Frame.error` の文字列 |
   | --- | --- |
   | クライアントのバージョンが古すぎる | `CLIENT_PROTOCOL_TOO_OLD client=2 receiver=3` |
   | クライアントのバージョンが新しすぎる | `CLIENT_PROTOCOL_TOO_NEW client=4 receiver=3` |

   最初のトークンがエラーコードです。`client` と `receiver` の値は 10 進数のプロトコルバージョンです。`protocol_version` が省略された場合や `0` の場合は、不正な `hello` として扱います。

   受信機 → クライアント：`CLIENT_PROTOCOL_TOO_OLD`（クライアントはバージョン 2）

   ```text
   00000000: 00 00 00 2d 42 2b 43 4c 49 45 4e 54 5f 50 52 4f  ...-B+CLIENT_PRO
   00000010: 54 4f 43 4f 4c 5f 54 4f 4f 5f 4f 4c 44 20 63 6c  TOCOL_TOO_OLD cl
   00000020: 69 65 6e 74 3d 32 20 72 65 63 65 69 76 65 72 3d  ient=2 receiver=
   00000030: 33                                               3
   ```

   | オフセット（16 進） | バイト列 | 意味 |
   | --- | --- | --- |
   | `00`–`03` | `00 00 00 2d` | 4 バイトのビッグエンディアン長。Protobuf 本体は 45 バイト。 |
   | `04`–`05` | `42 2b` | `42` は `Frame` のフィールド 8（`error`）のタグ。`2b` は UTF-8 文字列の長さ（43 バイト）。 |
   | `06`–`30` | `43 4c 49 45 4e 54 5f 50 52 4f 54 4f 43 4f 4c 5f 54 4f 4f 5f 4f 4c 44 20 63 6c 69 65 6e 74 3d 32 20 72 65 63 65 69 76 65 72 3d 33` | `CLIENT_PROTOCOL_TOO_OLD client=2 receiver=3` の UTF-8 バイト列。 |

   受信機 → クライアント：`CLIENT_PROTOCOL_TOO_NEW`（クライアントはバージョン 4）

   ```text
   00000000: 00 00 00 2d 42 2b 43 4c 49 45 4e 54 5f 50 52 4f  ...-B+CLIENT_PRO
   00000010: 54 4f 43 4f 4c 5f 54 4f 4f 5f 4e 45 57 20 63 6c  TOCOL_TOO_NEW cl
   00000020: 69 65 6e 74 3d 34 20 72 65 63 65 69 76 65 72 3d  ient=4 receiver=
   00000030: 33                                               3
   ```

   | オフセット（16 進） | バイト列 | 意味 |
   | --- | --- | --- |
   | `00`–`03` | `00 00 00 2d` | 4 バイトのビッグエンディアン長。Protobuf 本体は 45 バイト。 |
   | `04`–`05` | `42 2b` | `42` は `Frame` のフィールド 8（`error`）のタグ。`2b` は UTF-8 文字列の長さ（43 バイト）。 |
   | `06`–`30` | `43 4c 49 45 4e 54 5f 50 52 4f 54 4f 43 4f 4c 5f 54 4f 4f 5f 4e 45 57 20 63 6c 69 65 6e 74 3d 34 20 72 65 63 65 69 76 65 72 3d 33` | `CLIENT_PROTOCOL_TOO_NEW client=4 receiver=3` の UTF-8 バイト列。 |

   クライアント → 受信機：`hello`（`name = "remote-studio-client"`）

   ```text
   00000000: 00 00 00 1a 0a 18 08 03 12 14 72 65 6d 6f 74 65  ..........remote
   00000010: 2d 73 74 75 64 69 6f 2d 63 6c 69 65 6e 74        -studio-client
   ```

   | オフセット（16 進） | バイト列 | 意味 |
   | --- | --- | --- |
   | `00`–`03` | `00 00 00 1a` | 4 バイトのビッグエンディアン長。Protobuf 本体は 26 バイト。 |
   | `04`–`05` | `0a 18` | `0a` は `Frame` のフィールド 1（`hello`）のタグ。`18` は内側の `Hello` の長さ（24 バイト）。 |
   | `06`–`07` | `08 03` | `08` は `Hello` のフィールド 1（`protocol_version`）のタグ。`03` は varint で 3。 |
   | `08`–`09` | `12 14` | `12` は `Hello` のフィールド 2（`name`）のタグ。`14` は名前の UTF-8 バイト数（20 バイト）。 |
   | `0a`–`1d` | `72 65 6d 6f 74 65 2d 73 74 75 64 69 6f 2d 63 6c 69 65 6e 74` | `remote-studio-client` の UTF-8 バイト列。 |

   受信機 → クライアント：プリセット対応フラグを省略した `hello`（`name = "remote-studio-receiver"`）

   ```text
   00000000: 00 00 00 1c 0a 1a 08 03 12 16 72 65 6d 6f 74 65  ..........remote
   00000010: 2d 73 74 75 64 69 6f 2d 72 65 63 65 69 76 65 72  -studio-receiver
   ```

   | オフセット（16 進） | バイト列 | 意味 |
   | --- | --- | --- |
   | `00`–`03` | `00 00 00 1c` | 4 バイトのビッグエンディアン長。Protobuf 本体は 28 バイト。 |
   | `04`–`05` | `0a 1a` | `0a` は `Frame` のフィールド 1（`hello`）のタグ。`1a` は内側の `Hello` の長さ（26 バイト）。 |
   | `06`–`07` | `08 03` | `08` は `Hello` のフィールド 1（`protocol_version`）のタグ。`03` は varint で 3。 |
   | `08`–`09` | `12 16` | `12` は `Hello` のフィールド 2（`name`）のタグ。`16` は名前の UTF-8 バイト数（22 バイト）。 |
   | `0a`–`1f` | `72 65 6d 6f 74 65 2d 73 74 75 64 69 6f 2d 72 65 63 65 69 76 65 72` | `remote-studio-receiver` の UTF-8 バイト列。 |

3. クライアントは `play`、`get_parameters`、`set_parameters`、`get_preset`、`set_preset`、`start_recording`、`stop_recording`、`get_output_level` のいずれかを含む `Frame` を送り、対応する返信または `error` を待ちます。以下は `play` の場合です。

   クライアント → 受信機：`play`（`run_id = 42`）。MIDI チャンネル 1 のノート番号 60 を開始時に鳴らし、2 秒後に止める例です。

   ```text
   00000000: 00 00 00 1a 12 18 08 2a 12 07 10 01 1a 03 90 3c  .......*.......<
   00000010: 40 12 0b 08 80 89 7a 10 01 1a 03 80 3c 00        @.....z.....<.
   ```

   | オフセット（16 進） | バイト列 | 意味 |
   | --- | --- | --- |
   | `00`–`03` | `00 00 00 1a` | 4 バイトのビッグエンディアン長。Protobuf 本体は 26 バイトで、この長さ欄自体は含みません。 |
   | `04`–`05` | `12 18` | `12` は `Frame` のフィールド 2（`play`）のタグ。`18` は内側の `Play` の長さ（24 バイト）。 |
   | `06`–`07` | `08 2a` | `08` は `Play` のフィールド 1（`run_id`）のタグ。`2a` は varint で 42。 |
   | `08`–`09` | `12 07` | `12` は `Play` のフィールド 2（`events`）のタグ。`07` は最初の `Event` の長さ（7 バイト）。`timestamp_us = 0` は Protobuf の既定値なので省略されています。 |
   | `0a`–`0b` | `10 01` | `10` は `Event` のフィールド 2（`type_id`）のタグ。`01` は varint で 1（MIDI 1.0 チャンネルメッセージ）。 |
   | `0c`–`0d` | `1a 03` | `1a` は `Event` のフィールド 3（`payload`）のタグ。`03` はペイロードの長さ（3 バイト）。 |
   | `0e`–`10` | `90 3c 40` | `90` は MIDI チャンネル 1 の Note On、`3c` はノート番号 60、`40` はベロシティ 64。 |
   | `11`–`12` | `12 0b` | `12` は再び `events` のタグ。`0b` は 2 件目の `Event` の長さ（11 バイト）。 |
   | `13`–`16` | `08 80 89 7a` | `08` は `Event` のフィールド 1（`timestamp_us`）のタグ。続く varint は下位 7 ビットずつを下位桁から並べたものです。`80` と `89` は最上位ビットが 1 なので後続バイトがあり、`7a` で終わります。値は `0 + 9 × 128 + 122 × 128² = 2,000,000` マイクロ秒（2 秒）。 |
   | `17`–`18` | `10 01` | `10` は `type_id` のタグ。`01` は 1（MIDI 1.0 チャンネルメッセージ）。 |
   | `19`–`1a` | `1a 03` | `1a` は `payload` のタグ。`03` はペイロードの長さ（3 バイト）。 |
   | `1b`–`1d` | `80 3c 00` | `80` は MIDI チャンネル 1 の Note Off、`3c` はノート番号 60、`00` はリリースベロシティ 0。 |

   受信機 → クライアント：`playing`（再生要求を受理し、同じ `run_id = 42` を返す場合）

   ```text
   00000000: 00 00 00 04 1a 02 08 2a                          .......*
   ```

   | オフセット（16 進） | バイト列 | 意味 |
   | --- | --- | --- |
   | `00`–`03` | `00 00 00 04` | 4 バイトのビッグエンディアン長。Protobuf 本体は 4 バイト。 |
   | `04`–`05` | `1a 02` | `1a` は `Frame` のフィールド 3（`playing`）のタグ。`02` は内側の `RunId` の長さ（2 バイト）。 |
   | `06`–`07` | `08 2a` | `08` は `RunId` のフィールド 1（`run_id`）のタグ。`2a` は varint で 42。 |

   受信機 → クライアント：`error`（たとえば、上の `play` の最初のイベントを `type_id = 2` に変更した場合）

   ```text
   00000000: 00 00 00 1b 42 19 55 6e 73 75 70 70 6f 72 74 65  ....B.Unsupporte
   00000010: 64 20 65 76 65 6e 74 20 74 79 70 65 3a 20 32     d event type: 2
   ```

   | オフセット（16 進） | バイト列 | 意味 |
   | --- | --- | --- |
   | `00`–`03` | `00 00 00 1b` | 4 バイトのビッグエンディアン長。Protobuf 本体は 27 バイト。 |
   | `04`–`05` | `42 19` | `42` は `Frame` のフィールド 8（`error`）のタグ。`19` は UTF-8 文字列の長さ（25 バイト）。 |
   | `06`–`1e` | `55 6e 73 75 70 70 6f 72 74 65 64 20 65 76 65 6e 74 20 74 79 70 65 3a 20 32` | `Unsupported event type: 2` の UTF-8 バイト列。 |

プリアンブル以降は、4 バイトの符号なしビッグエンディアン整数でフレーム本体のバイト数を示し、直後にその長さの `remote_studio.v3.Frame` のシリアライズデータを送ります。長さに先頭の 4 バイトは含めず、0 は無効です。本体の上限は `preset_snapshot` と `set_preset` が 32 MiB、`play`、`parameters`、`set_parameters` が 2 MiB、`recording_chunk` が 64 KiB + 16 バイト、それ以外が 4 KiB です。改行による区切りはありません。`Frame` の `message` には受信側が認識できる項目を設定してください。クライアントと受信機はそれぞれ 5 秒以内に `hello` を送り、クライアントは握手後 5 秒以内に要求を送り終える必要があります。

#### 再生

`Play` は符号なし 64 ビットの `run_id` と、1〜100,000 件の `events` を含みます。各イベントには、再生開始からの相対時刻（マイクロ秒）、符号なしの `type_id`、可変長のバイト列 `payload` が含まれます。タイムスタンプは昇順（同時刻可）で、再生開始から最大 24 時間です。同じタイムスタンプのイベントは送信順を保ち、同じサンプル位置に配置されます。受信機はタイムスタンプを最も近いサンプルフレームに丸め、ちょうど中間なら後ろのフレームに配置します。

| イベント種別 | ペイロード |
| --- | --- |
| `1`：MIDI 1.0 チャンネルメッセージ | ステータス、データ 1、データ 2 の 3 バイト。任意のチャンネルの Note Off（`0x8n`）、Note On（`0x9n`）、Control Change（`0xBn`）を送れます。各データバイトの値は 7 ビットです。 |

種別 `0` は無効です。MIDI 2.0 UMP や音源のパラメータ変更など、種別ごとに異なる長さや形式のペイロードを定義できます。現在の受信機が再生できるのは種別 `1` のみです。未対応の種別や不正なペイロードを含む要求は、イベントを一つも再生キューに入れずに拒否します。スキーマを拡張するときは、既存の Protobuf フィールド番号と種別 ID を維持し、新しい意味を持つイベントには新しい種別 ID を割り当ててください。

受信機は要求全体を検証して再生キューに入れた後、再生 ID 付きの `playing` を返します。

#### ステレオ出力レベル

`hello.output_levels = true` を返す受信機では、プロトコル 3 のオプション機能として出力レベルを取得できます。

- 新しい接続で `get_output_level` を送ると、`output_level` を 1 件受け取れます。録音中かどうかにかかわらず、再生中も再生前後も取得できます。
- `play.report_output_levels = true` を指定すると、再生用の接続で `playing` から `finished` まで、最新の測定結果が約 100 ms ごとに `output_level` で届きます。レベル通知は `ping` や `pong` の代わりにはなりません。

`left_peak` と `right_peak` は、デバイスに送るステレオ出力の左右それぞれのサンプル絶対値の最大値です。`1.0` がフルスケールで、それを超える値もあります。測定区間は `max(1, floor(sample_rate / 10))` ステレオフレームです。`end_frame` は音声ストリーム開始から測定区間の末尾までのフレーム数で、`0` はまだ測定区間が完了していないことを示します。同じ `end_frame` は同じ測定結果です。受信機は最新の測定結果だけを保持し、レベルを基に再生や録音を停止することはありません。

#### VST3 パラメータ

- `get_parameters` に対して、受信機は `parameters` を返します。音源のクラス ID・名前と、公開パラメータの ID・名前・現在の正規化値・表示単位・ステップ数・読み取り専用とオートメーション可否のフラグが含まれます。ステップ数が `0` なら連続値、`n > 0` なら `n + 1` 段階です。
- `set_parameters` には、取得した `class_id` と 1〜2,048 件の `{id, normalized_value}` を指定します。値は表示単位にかかわらず、`0` 以上 `1` 以下の有限値です。クラス ID の不一致、未知または読み取り専用の ID、重複 ID、範囲外の値は、どの値も変更せずに拒否します。省略した ID の値はそのままです。変更を含むオーディオブロックの処理後に `parameters_set` を返します。プラグインが値を丸める場合は、再取得で現在値を確認できます。

要求ごとに新しく接続します。シーケンサーはクラス ID と設定値を曲ファイルに保存し、再生前に設定を送り、`parameters_set` を受け取ってから別接続で `play` を送れます。この操作は `.vstpreset` の転送やプラグインの切り替えを行いません。受信側で読み込んだプリセットが音色の出発点です。パラメータ用メッセージはバージョン 3 の追加機能です。未対応の受信機はエラーを返し、従来の MIDI 再生要求は変わりません。

#### VST3 プリセットの転送

- `get_preset` に対して、受信機は現在の音源の `.vstpreset` 全データ、表示名、書き込み可能なオートメーションパラメータの現在値を `preset_snapshot` で返します。
- `set_preset` は `.vstpreset` のデータ、ディレクトリを含まないファイル名（例 `Piano-1.vstpreset`）、任意のパラメータ値を受け取ります。不正なプリセットやファイル名、接続中の音源と異なるクラス ID は拒否します。パラメータ値が指定されていれば、プリセット復元後に適用して画面と音源の値を揃えます。オーディオ処理の再開後に `preset_set` が返ります。サンプルなどの外部リソースは受信側のプラグインが読み込みます。

対応受信機は `hello.vst3_presets = true` を返します。`play.expected_class_id` を指定すると、準備した音源と受信機の音源が異なる場合は再生せず `VST3_CLASS_MISMATCH` を返します。どちらも要求ごとに接続します。シーケンサー側のファイルパスを受信側と共有する必要はありません。

`hello.vst3_preset_changes = true` を返す受信機には `get_preset.after` を指定できます。開いている曲の監視を始めるには空の `PresetRevision` を送り、その後は `preset_revision` または `preset_snapshot` に含まれるリビジョンを次回の確認に使います。変更なし・編集中・受信機が再起動した場合は、ファイルを書き出さずに `preset_revision` を返します。プラグインが通知した変更が落ち着くと、新しいリビジョン付きの `preset_snapshot` を返します。条件なしの `get_preset` でも従来どおり取得でき、`preset_set` がリビジョンを返した場合は復元直後の基準として使えます。

#### AIFF 録音

`hello.aiff_recording = true` を返す受信機は、出力デバイスと同じサンプルレートでステレオ出力を 24 ビット PCM AIFF に録音できます。録音開始、再生、録音停止とダウンロードは、それぞれ TCP 接続を順に開いて行います。再生が終了しても停止するまで録音は続きます。受信機側のターミナル操作とネットワーク操作を合わせて同時に 1 件を録音できます。

- `start_recording` に、ASCII の英数字・アンダースコア・ハイフンからなる 1〜128 文字の一意な `id` を付けます。受信機は同じ ID で `recording_started` を返します。録音中の ID で開始を再送した場合は録音をやり直さず同じ応答を返し、別の ID で開始した場合はエラーを返します。
- `stop_recording` に同じ ID を付けると、受信機は AIFF を確定し、`recording_stopped.byte_len` に続いて `recording_chunk` を送ります。各 `data` は 1〜65,536 バイトで、連結すると指定バイト数の AIFF になります。`error` や途中切断の場合は転送失敗として扱います。
- 次のリモート録音が完了・失敗するか、受信機が再起動するまでは、同じ ID の `stop_recording` を再送してダウンロードし直せます。存在しない ID では別の録音を停止できません。ID は録音の識別子であり、認証情報ではありません。

##### シーケンサーからの自動録音

1. 受信機が `hello.aiff_recording = true` を返すことを確認します。新しい録音 ID を付けて `start_recording` を送り、`recording_started` を待ちます。
2. 新しい接続で `play` を送り、同じ `run_id` の `finished` を待ちます。
3. 受信機が `hello.output_levels = true` も返す場合は、再生後も余韻を録音するために [`get_output_level`](#ステレオ出力レベル) で出力レベルを取得できます。取得のたびに新しい接続を使います。たとえば左右両方のピークが一定時間しきい値を下回るまで待ちます。`end_frame = 0` の値は使わず、同じ `end_frame` の測定結果は重複して数えません。停止するタイミングはシーケンサーが決めます。
4. 新しい接続で録音 ID を付けた `stop_recording` を送り、AIFF を保存します。複数の曲を無人で録音するには、AIFF の転送が完了するたびに、新しい録音 ID で次の曲の録音を開始します。

#### 接続の維持

再生中はクライアントが同じ再生 ID の `ping` を送り、受信機が `pong` を返します。同じ ID の `ping` が 5 秒間届かない場合やクライアントが切断した場合は、受信機が再生を終了し、次節に記載する MIDI の終了処理を行います。現行クライアントは約 1 秒間隔で `ping` を送ります。

#### 停止と終了

受信機は同じ再生 ID の `stop` を受け取ると、未処理のイベントを破棄し、MIDI の終了処理を行います。チャンネルごとに、発音中のノートには Note Off を送り、コントローラー番号 64・66・67 のうち最後の値が 0 以外のものには値 0 のコントロールチェンジを送ります。自然に再生が終わった場合や停止が成功した場合は `finished` を返します。失敗時には詳細を含む `error` を返すことがあります。再生終了後は接続を閉じます。
