# Development

## Publish a release

Open **Actions → release → Run workflow** on the default branch. Choose `patch`, `minor`, or `major` to bump the version in `Cargo.toml` and `Cargo.lock`, or choose `current` to use the version already in `Cargo.toml`.

The workflow creates the matching `v<version>` tag, builds the four binaries, publishes the crate to crates.io using the `CRATES_IO_TOKEN` Actions secret, and uploads the archives to GitHub Releases. An existing tag can also trigger the workflow when pushed; it must match the Cargo package version.

After publishing the latest GitHub release, the workflow updates the dependency examples on the default branch. The release and crates.io badges track the published versions automatically.

## Diagnostics

Check the sample placement of two simultaneous MIDI events:

```sh
printf '1000 144 60 96\n1000 144 64 96\n' | remote-studio timing-check 48000 128
```

Both events land at frame 48, offset 48 within the first block. Each input line contains a relative timestamp in microseconds followed by three decimal MIDI bytes. Use `REMOTE_STUDIO_PLAYBACK_DIAGNOSTICS=1` when starting the receiver to log the planned frames, dispatched block offsets, and peak output level for each run.


## 日本語

### リリースする

既定ブランチで **Actions → release → Run workflow** を開きます。`patch`、`minor`、`major` のいずれかを選ぶと `Cargo.toml` と `Cargo.lock` のバージョンが更新されます。`Cargo.toml` に記載済みのバージョンを使う場合は `current` を選びます。

ワークフローは対応する `v<バージョン>` タグの作成、4 種類のバイナリのビルド、Actions シークレット `CRATES_IO_TOKEN` を使った crates.io へのクレート公開、GitHub Releases へのアーカイブ公開を行います。タグを手動で push して起動する場合は、タグを Cargo パッケージのバージョンと一致させてください。

GitHub で最新リリースを公開すると、ワークフローは既定ブランチの依存関係の記述例を更新します。GitHub Releases と crates.io のバッジは、それぞれの公開バージョンに自動で追従します。

### タイミング診断

同時刻の 2 つの MIDI イベントが、どのサンプル位置に配置されるかを確認できます。

```sh
printf '1000 144 60 96\n1000 144 64 96\n' | remote-studio timing-check 48000 128
```

どちらも最初のブロック内のフレーム 48（オフセット 48）に配置されます。入力は 1 行につき、再生開始からの相対時刻（マイクロ秒）と、10 進数で表した 3 バイトの MIDI メッセージです。受信機の起動時に `REMOTE_STUDIO_PLAYBACK_DIAGNOSTICS=1` を指定すると、再生ごとに予定のサンプル位置、音源に渡したブロック内のオフセット、出力レベルのピークが記録されます。

