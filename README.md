# Remote Studio Technology (RST)

[日本語](#日本語)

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

## 日本語

[English](#remote-studio-technology-rst)

Remote Studio Technology（RST）は、別のマシンにある音源をサンプル単位の精度で鳴らすためのツールです。

受信側の `remote-studio` が VST3 音源をホストし、シーケンサーなどのクライアントがタイムスタンプ付きの演奏イベントを TCP で送ります。受信機はイベントをためてから、自分のオーディオクロックに合わせて音源に渡します。そのため、ネットワークの遅延が揺れても、同じサンプル位置で発音するはずの音がばらつきません。現在の通信プロトコルは 3 バイトの MIDI メッセージを運びます。受信側では VST3 音源を 1 つと、ステレオ出力デバイスを使います。

オーディオを出力する受信機は macOS で動作します。MIDI ファイルの送信とタイミング診断には macOS のオーディオ機能は不要です。

### インストール

最新の安定版 Rust で、次を実行します。

```sh
cargo install --locked --git https://github.com/ruimo/remote-studio-technology
```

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

#### Klavier や他のクライアントから接続する

[Klavier](https://github.com/ruimo/klavier) からは、楽譜を直接送って再生できます。**File → Preference → Remote DAW** に受信機の IP アドレスとポートを入力し、普段どおり再生・停止します。入力欄を空にするとローカル MIDI に戻ります。

他のシーケンサーから接続するには、[通信プロトコル仕様](PROTOCOL.md)を参照してください。Rust からは `remote_studio_technology::protocol` モジュールの通信処理やタイムスタンプ付きイベントの型を使えます。

### タイミング診断

同時刻の 2 つの MIDI イベントが、どのサンプル位置に配置されるかを確認できます。

```sh
printf '1000 144 60 96\n1000 144 64 96\n' | remote-studio timing-check 48000 128
```

どちらも最初のブロック内のフレーム 48（オフセット 48）に配置されます。入力は 1 行につき、再生開始からの相対時刻（マイクロ秒）と、10 進数で表した 3 バイトの MIDI メッセージです。受信機の起動時に `REMOTE_STUDIO_PLAYBACK_DIAGNOSTICS=1` を指定すると、再生ごとに予定のサンプル位置、音源に渡したブロック内のオフセット、出力レベルのピークが記録されます。

### ライセンス

[Apache License 2.0](LICENSE)。Copyright 2026 Shisei Hanai。受信機は [Klavier](https://github.com/ruimo/klavier/commit/5da58dc) から独立したものです。
