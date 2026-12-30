# Remote Studio Technology (RST)

[![GitHub Release](https://img.shields.io/github/v/release/ruimo/remote-studio-technology)](https://github.com/ruimo/remote-studio-technology/releases/latest)
[![crates.io](https://img.shields.io/crates/v/remote-studio-technology)](https://crates.io/crates/remote-studio-technology)
[![docs.rs](https://img.shields.io/docsrs/remote-studio-technology)](https://docs.rs/remote-studio-technology)
[![License](https://img.shields.io/crates/l/remote-studio-technology)](LICENSE)

[日本語](#日本語)

Remote instrument hosting with sample-accurate event scheduling.

`remote-studio` hosts a VST3 instrument on a receiving machine and plays timestamped performance events sent over TCP. The [wire protocol](PROTOCOL.md) uses Protocol Buffers and supports variable-length event payloads.

* **Write a sequencer in a language you know.** For example, generate a performance in Python, send the timed events before playback, and let RST handle when each note sounds. Taking longer to generate the events delays the start without changing the timing of chords and phrases.
* **Fast playback processing in Rust.** The Rust receiver uses the audio clock to pass each event to the instrument at its scheduled sample position.
* **Run the instrument on another Mac.** The receiving Mac runs the VST3 instrument and handles audio output. Try a different instrument or preset with the same performance, without setting up a DAW or a USB MIDI interface on the Mac.
* **[Record remotely from your sequencer.](#record-remotely-from-your-sequencer)** Automate recording, playback, and saving the resulting AIFF without switching to a DAW.
* **[Save the instrument sound with the song.](#save-the-instrument-sound-with-the-song)** A sequencer can store the remote instrument's `.vstpreset` alongside the performance data and restore it before playback.
* **Start with a MIDI file.** Use the included `remote-studio play` command to try your setup with a MIDI file before connecting your own sequencer.

What the receiver currently supports:

* MIDI 1.0 Note On, Note Off, and Control Change messages only. The receiver uses one VST3 instrument and a stereo output device.
* Audio playback on macOS.

## Why RST?

One way to connect a sequencer on a PC to a DAW on a Mac is to join two USB MIDI interfaces with a MIDI cable:

![The sequencer and the DAW each connect by USB to a MIDI interface. A MIDI cable links the two interfaces.](images/midi-cable.svg)

The MIDI cable carries data at 31,250 bits per second. USB has more bandwidth, but that does not necessarily mean lower latency. The MIDI messages in this setup carry no timestamps indicating when to play each note. Even when notes are meant to sound together, their messages are sent one after another and arrive at slightly different times. That timing difference can be hard to notice with a single note but audible in a chord.

In live performance, it's important to hear each note as soon as you play it. A sequencer, on the other hand, knows when the next note should sound, so it can send timestamped performance events ahead of time. A short wait before playback starts, say half a second to a second, is often acceptable if the notes keep their intended timing relative to one another.

![A sequencer sends timestamped events over the network to RST, which runs the instrument plug-in.](images/rst-network.svg)

The RST receiver takes in timestamped performance events over the network and schedules them using its own audio clock. Even if network arrival times vary, events with the same timestamp are passed to the instrument at the same sample position. The receiver hosts the instrument plug-in and plays audio through its own output device, so you don't need a separate DAW, USB MIDI interfaces, or any MIDI routing within the same PC or Mac.

### Record remotely from your sequencer

With a VST3 instrument loaded in a DAW, you start recording in the DAW, switch to the sequencer to start playback, then return to the DAW to stop recording when the performance ends.

![Before: Start recording in the DAW, start playback in the sequencer, then return to the DAW to stop recording.](images/daw-recording.svg)

Once the RST receiver is running, your sequencer can automate the whole take. It starts recording on the receiving Mac, plays the performance and waits for playback to finish, then stops recording and saves the returned stereo AIFF on the sequencer's machine.

![With RST: The sequencer starts the remote recording, plays and waits, then stops recording and saves the AIFF returned by the receiver.](images/rst-remote-recording.svg)

RST also provides an API to read the receiver's audio output levels. The sequencer can monitor those levels and stop recording automatically—for example, once playback has finished and the output has stayed below a threshold long enough for the sound to decay.

A non-interactive sequencer can repeat this process for a list of songs, recording and saving each one unattended.

See [Record the receiver's output](#record-the-receivers-output) for CLI commands and the Rust API, or [Automated recording from a sequencer](PROTOCOL.md#automated-recording-from-a-sequencer) for the wire-protocol sequence.

### Save the instrument sound with the song

When you save a song, your sequencer can capture the sound of the VST3 instrument running on the receiving Mac and keep its `.vstpreset` data with the performance. When you reopen the song, the sequencer can send the stored preset back before playback, so you don't have to select and tweak the sound again on the Mac.

![The sequencer captures the preset from the RST receiver and saves it with the song. When the song is reopened, the sequencer sends the preset back to the receiver before playback.](images/rst-song-preset.svg)

The receiver must have the same VST3 instrument loaded, with any external resources it needs, such as sample libraries. See [Connect another client](#connect-another-client) for the Rust API.

## Install

Download the archive for your platform from [GitHub Releases](https://github.com/ruimo/remote-studio-technology/releases) and extract `remote-studio` (Windows: `remote-studio.exe`). Binaries are available for macOS (Apple Silicon and Intel), Linux (x86-64), and Windows (x86-64). The `serve` command requires macOS; `discover`, `play`, and `timing-check` work on all three platforms.

To build from source with a current stable Rust toolchain:

```sh
cargo install --locked --git https://github.com/ruimo/remote-studio-technology
```

### If macOS can't verify `remote-studio`

macOS may block the downloaded binary with a warning such as “Apple could not verify ‘remote-studio’ is free of malware that may harm your Mac or compromise your privacy.” If you downloaded it from the official GitHub Releases page, run these commands in the directory containing the extracted `remote-studio` binary:

```sh
xattr -d com.apple.quarantine ./remote-studio
./remote-studio --help
```

This removes the quarantine attribute from that file only. Alternatively, after trying to run the binary, go to **System Settings → Privacy & Security** and choose **Open Anyway** if it appears. If macOS reports that it detected malware or that the file is damaged, leave it blocked.

## Play a MIDI file

You can send a MIDI file from another machine on the same LAN without looking up the receiver's IP address.

1. On the Mac, start `remote-studio` with a VST3 instrument installed on that machine:

   ```sh
   remote-studio serve '/Library/Audio/Plug-Ins/VST3/Your Instrument.vst3'
   ```

2. On the sending machine, send a MIDI file:

   ```sh
   remote-studio play /path/to/performance.mid
   ```

   Press Ctrl+C in the sender to disconnect and stop playback. Use a trusted LAN: the receiver accepts plain TCP connections without authentication.

The sender reads Standard MIDI File format 0 or 1 with ticks-per-beat timing (up to 16 MiB). It follows tempo changes and sends Note On, Note Off, and Control Change. Other MIDI messages, including program changes, pitch bends, and SysEx, are skipped with a count. The instrument and its sound are selected on the Mac; Control Change depends on the instrument's VST3 MIDI mappings.

### Find a receiver on the LAN

With no address, `serve` listens on all IPv4 interfaces (`0.0.0.0:47131`) and advertises via mDNS/DNS-SD (`_remote-studio._tcp`). With no address, `play` connects when exactly one receiver is discovered. If none are found or several are found, check the list on the sending machine:

```text
$ remote-studio discover
192.168.1.20:47131    Remote Studio (studio-mac:47131)
```

The first column is the address to pass to `play`. For the example above, run `remote-studio play 192.168.1.20:47131 /path/to/performance.mid`. With Avahi, you can also browse using `avahi-browse -rt _remote-studio._tcp`. If the sender can resolve `.local` names, you can pass the Mac's local hostname and port directly, for example `remote-studio play studio-mac.local:47131 /path/to/performance.mid`.

Set a receiver name with `remote-studio serve --name 'Studio Piano' /path/to/instrument.vst3`. The name appears in `discover` and Avahi as the advertised service name. Avahi preserves non-ASCII characters as escaped bytes in the `name` TXT field. The receiver also sends the name in `hello`, and `play` displays it on connection. Names can contain spaces and are limited to 63 UTF-8 bytes.

To choose the receiver's bind address, put it before the instrument path in `serve`. A specific LAN address is also advertised. For playback on the same Mac only, specify `127.0.0.1:47131` in both `serve` and `play`; the receiver will not advertise.

### Instrument sound and output

To start with a saved sound, pass the path to a `.vstpreset` file as a separate argument after the `.vst3` path. The `.vst3` is the instrument itself; the `.vstpreset` stores the sound settings for that instrument.

```sh
remote-studio serve \
  '/Library/Audio/Plug-Ins/VST3/Your Instrument.vst3' \
  "$HOME/Documents/Warm Piano.vstpreset"
```

Replace both paths with the actual paths on the Mac running `serve`. Quote any path that contains spaces. Use a `.vstpreset` made for that instrument. You do not need a DAW to make one: RST itself can save it, as described below. A `.vstpreset` exported from a DAW also works. If you omit the preset path, the instrument starts with its initial settings.

With `serve --editor`, the preset argument is also the save path when you close the instrument window or press **Ctrl+C** in the receiver terminal. The file is created if it does not yet exist. If it already contains the same settings, it is left alone. If the settings differ, type `y` at the terminal prompt to replace it. Without confirmation, the existing file is kept. A confirmed replacement first saves the old file with `.bak` appended to its name (or `.bak.1`, `.bak.2`, etc. if a backup already exists). Without `--editor`, the preset is only read.

You can also save a sound you select inside the instrument. Start with `--editor` and a new `.vstpreset` path, choose the sound in the instrument's window, and close the editor; that state is saved to the `.vstpreset`. With Ivory, for example, this means selecting a Design preset on its Home page:

```sh
remote-studio serve --editor \
  '/Library/Audio/Plug-Ins/VST3/Ivory.vst3' \
  "$HOME/Documents/ruimo.vstpreset"
```

The same command loads the saved `.vstpreset` on later starts.

- Use `serve --editor` to open the instrument's native window. Closing it stops the receiver.
- Use `--choose-output` to pick a stereo device interactively. The choice is saved to `~/.config/remote-studio/settings.toml` and used on subsequent starts. If no device is saved or the saved stereo output is unavailable, the Mac's default output is used. `--output-device 'Exact Device Name'` overrides the saved choice for one run.

#### Record the receiver's output

When `serve` is running in a terminal, press **R** at `Record: 'R'`. If you opened the plug-in editor, switch back to the receiver terminal first. Type a file name on the receiver and press Enter, or press Enter without typing to use `recorded.aif` in the current directory. Press **S** at `Stop recording: 'S'` to save the file. You can then press **R** to start another recording.

Recording captures the stereo audio sent to the output device, at that device's sample rate, as 24-bit PCM AIFF. It continues across playback requests until you stop it. If a file already exists at the chosen path, saving the recording replaces it.

To record from a client, use the same recording ID for start and stop. The stop command downloads the AIFF to the client and does not overwrite an existing file.

```sh
remote-studio record-start studio-mac.local:47131 take-01
remote-studio play studio-mac.local:47131 performance.mid
remote-studio record-stop studio-mac.local:47131 take-01 performance.aif
```

Remote recording works when the receiver runs without a terminal. Playback and recording requests are processed one at a time. Wait for playback to finish before sending `record-stop`, and wait for the download before starting another recording. If the download is interrupted, repeat `record-stop` with the same ID while the receiver still holds that result. It retains only the latest remote result and clears it on restart. Rust clients can use `Client::start_recording` and `Client::stop_recording` on successive connections.

Use `remote-studio output-level [host:port]` or `Client::get_output_level()` on a separate connection to read the latest left and right output peaks during and after playback. If you want updates on the playback connection itself, use `Client::play_with_output_levels()`. The peaks are measured over about 100 ms, with `1.0` representing full scale. The client decides when to send `record-stop`.

Receiver logs, including output from the VST3 plug-in, are appended to `remote-studio.log` in the current directory. Use `serve --log-file <path>` to change the location. Recording controls stay in the terminal even if you redirect standard output.

### Connect another client

For a Rust sequencer, add `remote-studio-technology` as a dependency from crates.io. Use `default-features = false` because instrument hosting runs on the receiver.

```toml
[dependencies]
remote-studio-technology = { version = "0.8.0", default-features = false }
```

To use a local checkout, replace the `version` field with `path = "../remote-studio-technology"`, adjusted relative to your `Cargo.toml`.

```rust
use remote_studio_technology::client::{Client, TimedEvent};

let client = Client::connect("studio-mac.local:47131", "My Sequencer")?;
client.play(&[
    TimedEvent { timestamp_us: 0, midi: [0x90, 60, 96] },
    TimedEvent { timestamp_us: 500_000, midi: [0x80, 60, 0] },
])?;
```

`Client::connect` exchanges greetings. `Client::play` sends the events, keeps the connection alive, and blocks until playback finishes or an error occurs. Connect again for each run.

To store instrument settings with a song, use `Client::get_parameters()` to obtain the loaded VST3 instrument's `class_id` and current parameter values. Save the class ID and the writable parameter IDs and `normalized_value`s the song should restore. After opening the song, send those values through `Client::set_parameters(SetParameters { class_id, values })`. Wait for success before opening a new connection for `play`. Each query or update also uses its own connection.

The receiver applies these values to its current instrument and base preset. Only parameters exposed by the plug-in can be controlled this way; use a `.vstpreset` to preserve its private state as part of the base sound.

For a complete project sound, use `Client::get_preset()` and `Client::set_preset(...)`. The client can keep the `.vstpreset` bytes with the song and send them back with the captured parameter values. The receiver keeps choosing which plug-in to load.

For autosave, check `Client::supports_vst3_preset_changes()` and use `Client::poll_preset(...)` between playback runs. The receiver tracks VST3 editor parameter edits, dirty notifications, and parameter-value invalidation. It only writes a `.vstpreset` when a change is pending and at least one second has passed since the latest edit. Use `get_preset()` to capture manually when a plug-in does not report a change.

For low-level access, `remote_studio_technology::protocol::binary` exposes framing and message types. For other languages, see [the wire protocol](PROTOCOL.md) and its Protobuf schema.

`serve` reports `*** CLIP detected ***` when the audio output reaches or exceeds full scale, even when recording is off.

For releasing and timing diagnostics, see [DEVELOPMENT.md](DEVELOPMENT.md).

## License

[Apache License 2.0](LICENSE). Copyright 2026 Shisei Hanai.

## 日本語

[English](#remote-studio-technology-rst)

Remote Studio Technology（RST）は、別のマシンにある音源をサンプル単位の精度で鳴らすためのツールです。

受信側の `remote-studio` が VST3 音源をホストし、TCP で受け取ったタイムスタンプ付きの演奏イベントを再生します。[通信プロトコル](PROTOCOL.md)は Protocol Buffers を使い、可変長のイベントデータを扱えます。

* **使い慣れた言語でシーケンサーを書ける。** たとえば Python で演奏データを作り、再生前にまとめて送れば、発音のタイミングは RST に任せられます。演奏データの生成に時間がかかっても、再生が始まれば、和音やフレーズは指定したタイミングで鳴ります。
* **Rust 製の受信機が演奏イベントを高速に処理する。** 受信側のオーディオクロックに合わせて、各イベントを指定のサンプル位置で音源に渡します。
* **音源の処理は別の Mac に任せられる。** VST3 音源の動作とオーディオ出力は受信側が担当します。Mac 側に DAW や USB-MIDI インターフェイスを用意せず、同じ演奏データで音源やプリセットを変えて試せます。
* **[シーケンサーだけでリモート録音できる。](#シーケンサーだけでリモート録音)** DAW に切り替えることなく、録音開始から再生、録音停止、AIFF の保存まで自動化できます。
* **[音色を曲と一緒に保存できる。](#音色を曲と一緒に保存)** シーケンサーで、受信側の音色を `.vstpreset` として演奏データと一緒に保存し、再生前に復元できます。
* **手持ちの MIDI ファイルですぐに試せる。** 付属の `remote-studio play` コマンドで、自作シーケンサーをつなぐ前に、別の Mac の音源で再生を試せます。

現在の受信機は以下を実装しています。

* MIDI 1.0 の Note On、Note Off、Control Change のみを扱えます。受信側では VST3 音源を 1 つと、ステレオ出力デバイスを使います。
* オーディオを出力する受信機は macOS で動作します。

### RST の仕組み

PC 上のシーケンサーと Mac 上の DAW をつなぐ方法のひとつは、両方に USB-MIDI インターフェイスをつなぎ、その間を MIDI ケーブルで結ぶ構成です。

![PC のシーケンサーと Mac の DAW がそれぞれ USB-MIDI インターフェイスにつながり、その間を MIDI ケーブルで結ぶ。](images/midi-cable.svg)

MIDI ケーブルの通信速度は 31,250 bps です。USB にはより広い帯域がありますが、応答速度は必ずしも高速とは言えません。この構成で届く MIDI メッセージには、いつ鳴らすかを示すタイムスタンプがありません。同時に鳴らしたい音のメッセージも順番に送るので、届く時刻が少しずれます。単音では気づきにくい差でも、和音だとズレに気付くことがあります。

生演奏では、弾いた音がすぐに鳴ることが大切です。一方、シーケンサーは次の音をいつ鳴らせばいいかを知っているので、事前に演奏イベントとしてタイムスタンプ付きで送っておくことが可能です。音どうしの間隔が正確なら、再生が始まるまでにたとえば 0.5〜1 秒待つことは、多くの場合問題になりません。

![シーケンサーがタイムスタンプ付きのイベントをネットワークで RST に送り、RST が音源プラグインを動かす。](images/rst-network.svg)

RST の受信機はタイムスタンプが付いた演奏イベントをネットワーク経由で受け取って、受信側のオーディオクロックに合わせて再生します。ネットワークでの到着時刻にゆらぎがあっても、同じタイムスタンプのイベントは同じサンプル位置で音源に渡します。RST 受信機自身が音源プラグインを動かし、受信側のオーディオデバイスから音を出すので、外部 DAW や USB-MIDI インターフェイスは不要ですし、面倒な同一PC/Mac内でのMIDIのルーティングすら不要です。

#### シーケンサーだけでリモート録音

従来は、VST3 音源を読み込んだ DAW で録音を開始し、シーケンサーに切り替えて演奏を再生し、演奏が終わったら DAW に戻って録音を停止していました。

![従来の操作：DAW で録音開始 → シーケンサーで再生開始 → DAW で録音停止。](images/daw-recording.svg)

RST 受信機を起動しておけば、録音の一連の操作をシーケンサー側だけで自動化できます。シーケンサーが受信側の Mac で録音を開始し、演奏を再生して終了を待ちます。その後、録音を停止し、受信機から返ってきたステレオ AIFF を手元に保存します。

![RST での操作：シーケンサーが録音開始 → 再生して終了を待つ → 録音を停止して受信機から届いた AIFF を保存。](images/rst-remote-recording.svg)

RST には、受信側のオーディオ出力レベルを取得する API もあります。シーケンサーはそのレベルを監視し、たとえば再生終了後、余韻が収まって出力レベルが一定時間しきい値を下回り続けたら、自動で録音を停止できます。

非対話式のシーケンサーを用意すれば、曲リストに沿ってこの手順を繰り返し、人手を介さずに多くの曲を順番に録音して保存できます。

コマンド例と Rust API は「[受信側の出力を録音する](#受信側の出力を録音する)」、通信手順は「[シーケンサーからの自動録音](PROTOCOL.md#シーケンサーからの自動録音)」を参照してください。

#### 音色を曲と一緒に保存

曲を保存するときに、シーケンサーは受信側の Mac で動いている VST3 音源の音色を `.vstpreset` として取得し、演奏データと一緒に保存できます。曲を開き直したら、再生前に保存したプリセットを受信機へ送り返せるので、Mac 側で音色を選び直したり、設定をやり直したりする手間が省けます。

![シーケンサーが RST 受信機からプリセットを取得して曲と一緒に保存し、曲を開き直したときに再生前に受信機へ送り返す。](images/rst-song-preset.svg)

受信側では同じ VST3 音源を読み込んでおき、サンプルライブラリなど、その音源が使う外部リソースも用意してください。Rust API は「[他のクライアントから接続する](#他のクライアントから接続する)」を参照してください。

### インストール

[GitHub Releases](https://github.com/ruimo/remote-studio-technology/releases) からお使いの環境向けのアーカイブをダウンロードし、`remote-studio`（Windows では `remote-studio.exe`）を取り出します。macOS（Apple Silicon・Intel）、Linux（x86-64）、Windows（x86-64）向けのバイナリがあります。`serve` は macOS 専用です。`discover`、`play`、`timing-check` はどの環境でも使えます。

ソースからインストールする場合は、最新の安定版 Rust で次を実行します。

```sh
cargo install --locked --git https://github.com/ruimo/remote-studio-technology
```

#### macOS で「remote-studio を確認できない」と表示される場合

「Apple が `remote-studio` にマルウェアが含まれていないことを確認できませんでした」といった警告が表示される場合があります。公式の GitHub Releases からダウンロードしたことを確認し、展開した `remote-studio` があるフォルダで次を実行します。

```sh
xattr -d com.apple.quarantine ./remote-studio
./remote-studio --help
```

削除されるのは、このファイルの隔離属性だけです。起動を試したあと、**システム設定 → プライバシーとセキュリティ** に **このまま開く** が表示されていれば、そこから許可することもできます。マルウェアが検出された場合や、ファイルが壊れていると表示された場合は、この手順で開かないでください。

### MIDI ファイルを再生する

Avahiに対応しているので、同じ LAN 上の別のマシンから、受信側の IP アドレスを調べずに MIDI ファイルを送れます。

1. Mac にインストール済みの VST3 音源を指定して、受信機を起動します。

   ```sh
   remote-studio serve '/Library/Audio/Plug-Ins/VST3/Your Instrument.vst3'
   ```

2. 送信側のマシンで MIDI ファイルを送ります。

   ```sh
   remote-studio play /path/to/performance.mid
   ```

   送信側で Ctrl+C を押すと、接続が切れて再生が止まります。通信は認証のない平文 TCP なので、信頼できる LAN 内で使ってください。

送信できるのは、時間分解能が拍あたりの tick 数で指定された Standard MIDI File のフォーマット 0 または 1（最大 16 MiB）です。テンポ変更に従い、Note On、Note Off、Control Change を送ります。プログラムチェンジやピッチベンド、SysEx などは送らず、省略した件数を表示します。音源と音色は Mac 側で選びます。Control Change が使えるかは、音源の VST3 MIDI マッピングによります。

#### LAN 上の受信機を探す

アドレスを省略すると、`serve` はすべての IPv4 インターフェイス（`0.0.0.0:47131`）で待ち受け、mDNS/DNS-SD でサービス（`_remote-studio._tcp`）を広告します。`play` は、アドレスを省略したときに受信機が 1 台だけ見つかれば自動で接続します。見つからない場合や複数台ある場合は、送信側で一覧を確認できます。

```text
$ remote-studio discover
192.168.1.20:47131    Remote Studio (studio-mac:47131)
```

左端のアドレスを `play` に指定します。上の表示例なら、`remote-studio play 192.168.1.20:47131 /path/to/performance.mid` です。Avahi でも `avahi-browse -rt _remote-studio._tcp` で確認できます。送信側で `.local` の名前を解決できる場合は、`remote-studio play studio-mac.local:47131 /path/to/performance.mid` のように、Mac のローカルホスト名とポートを直接指定できます。

`remote-studio serve --name '第1スタジオ Piano' /path/to/instrument.vst3` のように受信機の名前を指定できます。指定した名前は `discover` と Avahi にサービス名として表示されます。Avahi の詳細出力では、TXT レコードの `name` に日本語などの文字がエスケープされた形で表示されます。受信機は同じ名前を [`hello`](PROTOCOL.md#接続とフレーム形式) で返し、`play` は接続時にその名前を表示します。名前には空白を含められ、UTF-8 で最大 63 バイトです。

待ち受けアドレスを指定するには、`serve` の音源パスの前に追加します。LAN 内 IP アドレスを指定した場合も広告します。同じ Mac の中だけで再生する場合は、`serve` と `play` の両方に `127.0.0.1:47131` を指定します。この場合は広告しません。

#### 音色とオーディオ出力を選ぶ

保存済みの音色で起動するには、`serve` コマンドの `.vst3` のパスに続けて、`.vstpreset` のパスを別の引数として指定します。`.vst3` は音源プラグイン本体、`.vstpreset` はその音源の音色設定を保存したファイルです。

```sh
remote-studio serve \
  '/Library/Audio/Plug-Ins/VST3/Your Instrument.vst3' \
  "$HOME/Documents/Warm Piano.vstpreset"
```

上の 2 つのパスは、`serve` を実行する Mac 上の実際のパスに置き換えてください。空白を含むパスは、例のように引用符で囲みます。プリセットは指定した音源用のものを使ってください。作るのに DAW は不要で、後述のように RST 自身で保存できます。DAW で書き出した `.vstpreset` も使えます。プリセットのパスを省略すると、音源は初期状態で起動します。

`serve --editor` では、末尾に指定したプリセットのパスが保存先も兼ねます。音源のウィンドウを閉じるか、受信側ターミナルで **Ctrl+C** を押すと、ファイルがなければ新規作成します。同じ設定が保存されていれば何も書き換えず、設定が異なれば、ターミナルで `y` と入力したときだけ上書きします。上書き前のファイルは末尾に `.bak` を付けて残します。同名のバックアップがあれば `.bak.1`、`.bak.2` と連番を付けます。`--editor` を付けない場合は読み込みだけ行います。

音源内部のプリセットを選んだ状態を保存することもできます。新しい `.vstpreset` のパスを指定して `--editor` で起動し、音源の画面で音色を選んでウィンドウを閉じると、その状態が `.vstpreset` に保存されます。Ivory の場合は、Home 画面で Design プリセットを選ぶのがこれに当たります。

```sh
remote-studio serve --editor \
  '/Library/Audio/Plug-Ins/VST3/Ivory.vst3' \
  "$HOME/Documents/ruimo.vstpreset"
```

次回以降も同じコマンドで、保存した `.vstpreset` を読み込んで起動できます。

- 音源のウィンドウを開くには `serve --editor` を使います。ウィンドウを閉じると受信機も終了します。
- `--choose-output` で一覧から選んだステレオ出力は `~/.config/remote-studio/settings.toml` に保存され、次回以降も使われます。設定がない場合や保存したステレオ出力が利用できない場合は、Mac の既定の出力を使います。`--output-device '出力デバイスの正確な名前'` は、その起動時だけ保存済みの設定に優先します。

##### 受信側の出力を録音する

`serve` を実行しているターミナルに `Record: 'R'` と表示されたら **R** を押します。プラグインのウィンドウを開いている場合は、先に受信側のターミナルに切り替えてください。受信側での保存先を入力して Enter を押すと録音を開始します。何も入力せずに Enter を押すと、カレントディレクトリの `recorded.aif` が保存先になります。`Stop recording: 'S'` と表示されている間に **S** を押すと、録音を停止してファイルを保存します。その後は **R** で次の録音を始められます。

デバイスへ送るステレオ音声を、出力デバイスと同じサンプルレートの 24 ビット PCM AIFF として記録します。演奏の再生が終わっても、停止するまで録音は続きます。保存先に既存のファイルがある場合は、録音の保存時に上書きします。

クライアントから録音するには、開始と停止で同じ録音 ID を指定します。停止コマンドはクライアント側に `.aif` を保存し、既存ファイルは上書きしません。

```sh
remote-studio record-start studio-mac.local:47131 take-01
remote-studio play studio-mac.local:47131 performance.mid
remote-studio record-stop studio-mac.local:47131 take-01 performance.aif
```

受信機がターミナルなしで動いているときも録音できます。再生や録音の要求は 1 件ずつ処理されます。再生終了後に `record-stop` を送り、ダウンロードが終わってから次の録音を始めてください。転送が途中で切れた場合は、同じ ID で `record-stop` を再実行できます。受信機が保持するのは直近のリモート録音の結果 1 件で、再起動すると消えます。Rust API では `Client::start_recording` と `Client::stop_recording` をそれぞれ順に開いた接続で呼び出します。

`remote-studio output-level [host:port]` または `Client::get_output_level()` を使えば、再生中も再生後も別接続から直近約 100 ms の左右の出力ピークを取得できます。再生用の接続で受け取る場合は `Client::play_with_output_levels()` を使います。`1.0` がフルスケールで、`record-stop` を送るタイミングはクライアントが決めます。

VST3 プラグインの出力を含む受信側のログは、カレントディレクトリの `remote-studio.log` に追記されます。保存先は `serve --log-file <パス>` で変更できます。標準出力をリダイレクトしても、録音はターミナルで操作できます。

#### 他のクライアントから接続する

Rust 製シーケンサーからは、crates.io の `remote-studio-technology` を依存関係に追加します。音源のホスト機能は受信側で使うため、クライアント側では `default-features = false` を指定します。

```toml
[dependencies]
remote-studio-technology = { version = "0.8.0", default-features = false }
```

ローカルのチェックアウトを使う場合は、`version` の指定を `path = "../remote-studio-technology"` に置き換えます。パスは利用側の `Cargo.toml` からの相対パスです。

```rust
use remote_studio_technology::client::{Client, TimedEvent};

let client = Client::connect("studio-mac.local:47131", "My Sequencer")?;
client.play(&[
    TimedEvent { timestamp_us: 0, midi: [0x90, 60, 96] },
    TimedEvent { timestamp_us: 500_000, midi: [0x80, 60, 0] },
])?;
```

`Client::connect` が接続と挨拶の交換を行い、`Client::play` がイベントを送信して接続を維持し、再生が完了するかエラーになるまで待ちます。次の演奏には新しい接続を使います。

音源の設定を曲と一緒に保存するには、`Client::get_parameters()` で起動中の VST3 音源の `class_id` と現在値を取得します。曲ファイルにはクラス ID と、復元したい書き込み可能なパラメータの ID・正規化値 `normalized_value` を保存します。曲を開いたときに `Client::set_parameters(SetParameters { class_id, values })` で送り、成功を待ってから別の接続で `play` を実行します。取得と設定もそれぞれ新しい接続を使います。

設定値は受信側で読み込み済みの音源とプリセットに適用されます。操作できるのはプラグインが VST3 に公開したパラメータです。公開されていない設定を含むベース音色の保存には `.vstpreset` を使います。

音色全体を曲に保存するには `Client::get_preset()` と `Client::set_preset(...)` を使えます。シーケンサー側で `.vstpreset` のデータと取得時の公開パラメータ値を保存し、復元時に送信します。使用するプラグインは受信側で選びます。

自動保存には `Client::supports_vst3_preset_changes()` で対応を確認し、再生停止中に `Client::poll_preset(...)` を使います。受信機は VST3 のエディターによるパラメータ編集、状態の変更通知、パラメータ値の再取得要求を監視します。最後の変更から 1 秒以上経過した場合に限り、変更された `.vstpreset` を書き出します。通知を出さない変更は `get_preset()` で取得できます。

フレーム処理やメッセージ型を直接使う場合は `remote_studio_technology::protocol::binary` を、他の言語から接続する場合は [通信プロトコル仕様](PROTOCOL.md)と Protobuf スキーマを参照してください。

`serve` は、録音中かどうかにかかわらず、オーディオ出力がフルスケールに達するか超えたときに `*** CLIP detected ***` と表示します。

リリース手順とタイミング診断は [DEVELOPMENT.md](DEVELOPMENT.md) を参照してください。

### ライセンス

[Apache License 2.0](LICENSE)。Copyright 2026 Shisei Hanai。
