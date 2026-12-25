# Remote Studio Technology (RST)

[日本語](#日本語)

Remote instrument hosting with sample-accurate event scheduling.

`remote-studio` hosts a VST3 instrument on a receiving machine and plays timestamped performance events sent over TCP. The [wire protocol](PROTOCOL.md) uses Protocol Buffers and supports variable-length event payloads.

* **Write a sequencer in a language you know.** For example, generate a performance in Python, send the timed events before playback, and let RST handle when each note sounds. Taking longer to generate the events delays the start without changing the timing of chords and phrases.
* **Fast playback processing in Rust.** The Rust receiver uses the audio clock to pass each event to the instrument at its scheduled sample position.
* **Run the instrument on another Mac.** The receiving Mac runs the VST3 instrument and handles audio output. Try a different instrument or preset with the same performance, without setting up a DAW or a USB MIDI interface on the Mac.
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

## Install

Download the archive for your platform from [GitHub Releases](https://github.com/ruimo/remote-studio-technology/releases) and extract `remote-studio` (Windows: `remote-studio.exe`). Binaries are available for macOS (Apple Silicon and Intel), Linux (x86-64), and Windows (x86-64). The `serve` command requires macOS; `play` and `timing-check` work on all three platforms.

To build from source with a current stable Rust toolchain:

```sh
cargo install --locked --git https://github.com/ruimo/remote-studio-technology
```

### Publish a release

Push a tag starting with `v` (for example, `git tag v0.1.0 && git push origin v0.1.0`). GitHub Actions builds all four binaries and publishes the archives to GitHub Releases once all builds succeed.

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

### Connect another client

See [the wire protocol](PROTOCOL.md) and its Protobuf schema to integrate a sequencer. The `remote_studio_technology::protocol::binary` Rust module exposes the binary framing and message types.

## Diagnostics

Check the sample placement of two simultaneous MIDI events:

```sh
printf '1000 144 60 96\n1000 144 64 96\n' | remote-studio timing-check 48000 128
```

Both events land at frame 48, offset 48 within the first block. Each input line contains a relative timestamp in microseconds followed by three decimal MIDI bytes. Use `REMOTE_STUDIO_PLAYBACK_DIAGNOSTICS=1` when starting the receiver to log the planned frames, dispatched block offsets, and peak output level for each run.

## License

[Apache License 2.0](LICENSE). Copyright 2026 Shisei Hanai.

## 日本語

[English](#remote-studio-technology-rst)

Remote Studio Technology（RST）は、別のマシンにある音源をサンプル単位の精度で鳴らすためのツールです。

受信側の `remote-studio` が VST3 音源をホストし、TCP で受け取ったタイムスタンプ付きの演奏イベントを再生します。[通信プロトコル](PROTOCOL.md)は Protocol Buffers を使い、可変長のイベントデータを扱えます。

* **使い慣れた言語でシーケンサーを書ける。** たとえば Python で演奏データを作り、再生前にまとめて送れば、発音のタイミングは RST に任せられます。演奏データの生成に時間がかかっても、再生が始まれば、和音やフレーズは指定したタイミングで鳴ります。
* **Rust 製の受信機が演奏イベントを高速に処理する。** 受信側のオーディオクロックに合わせて、各イベントを指定のサンプル位置で音源に渡します。
* **音源の処理は別の Mac に任せられる。** VST3 音源の動作とオーディオ出力は受信側が担当します。Mac 側に DAW や USB-MIDI インターフェイスを用意せず、同じ演奏データで音源やプリセットを変えて試せます。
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

### インストール

[GitHub Releases](https://github.com/ruimo/remote-studio-technology/releases) からお使いの環境向けのアーカイブをダウンロードし、`remote-studio`（Windows では `remote-studio.exe`）を取り出します。macOS（Apple Silicon・Intel）、Linux（x86-64）、Windows（x86-64）向けのバイナリがあります。`serve` は macOS 専用です。`play` と `timing-check` はどの環境でも使えます。

ソースからインストールする場合は、最新の安定版 Rust で次を実行します。

```sh
cargo install --locked --git https://github.com/ruimo/remote-studio-technology
```

#### リリースする

`v` で始まるタグを push します（例: `git tag v0.1.0 && git push origin v0.1.0`）。GitHub Actions が 4 種類のバイナリをビルドし、すべて成功するとアーカイブを GitHub Releases に公開します。

### MIDI ファイルを再生する

1. Mac にインストール済みの VST3 音源を指定して、受信機を起動します。

   ```sh
   remote-studio serve 127.0.0.1:47131 '/Library/Audio/Plug-Ins/VST3/Your Instrument.vst3'
   ```

2. 別のターミナルから MIDI ファイルを送ります。

   ```sh
   remote-studio play 127.0.0.1:47131 /path/to/performance.mid
   ```

   送信側で Ctrl+C を押すと、接続が切れて再生が止まります。別のマシンから送る場合は、両方のコマンドの `127.0.0.1` を Mac の LAN 内 IP アドレスに置き換えます。通信は認証のない平文 TCP なので、信頼できる LAN 内で使ってください。

送信できるのは、時間分解能が拍あたりの tick 数で指定された Standard MIDI File のフォーマット 0 または 1（最大 16 MiB）です。テンポ変更に従い、Note On、Note Off、Control Change を送ります。プログラムチェンジやピッチベンド、SysEx などは送らず、省略した件数を表示します。音源と音色は Mac 側で選びます。Control Change が使えるかは、音源の VST3 MIDI マッピングによります。

#### 音色とオーディオ出力を選ぶ

- 起動時に音色を読み込むには、音源のパスの後ろに `.vstpreset` ファイルを指定します。
- 音源のウィンドウを開くには `serve --editor` を使います。ウィンドウを閉じると受信機も終了します。
- 既定では Mac のステレオ出力を使います。起動時に一覧から選ぶには `--choose-output`、名前で指定するには `--output-device '出力デバイスの正確な名前'` を使います。

#### 他のクライアントから接続する

他のシーケンサーから接続するには、[通信プロトコル仕様](PROTOCOL.md)と Protobuf スキーマを参照してください。Rust からは `remote_studio_technology::protocol::binary` モジュールのフレーム処理とメッセージ型を使えます。

### タイミング診断

同時刻の 2 つの MIDI イベントが、どのサンプル位置に配置されるかを確認できます。

```sh
printf '1000 144 60 96\n1000 144 64 96\n' | remote-studio timing-check 48000 128
```

どちらも最初のブロック内のフレーム 48（オフセット 48）に配置されます。入力は 1 行につき、再生開始からの相対時刻（マイクロ秒）と、10 進数で表した 3 バイトの MIDI メッセージです。受信機の起動時に `REMOTE_STUDIO_PLAYBACK_DIAGNOSTICS=1` を指定すると、再生ごとに予定のサンプル位置、音源に渡したブロック内のオフセット、出力レベルのピークが記録されます。

### ライセンス

[Apache License 2.0](LICENSE)。Copyright 2026 Shisei Hanai。
