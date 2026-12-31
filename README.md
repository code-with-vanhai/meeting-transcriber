# Meeting Transcriber

Local Vietnamese or English transcription to TXT and SubRip. The Windows desktop app transcribes WAV/MP4 files or the sound playing on a selected Windows output device. It does not join Teams meetings, detect language, or identify speakers; when recording, it reads the local Teams desktop microphone state. Live audio is never written to disk unless **Lưu bản ghi âm** is checked at Start.

## Provision TinyASR models once

Download the named `.gz` files from [the pinned TinyASR model revision](https://huggingface.co/TelegramMessenger/TinyASR/tree/0b8ad96c026b90e3d47e20fa2b3d7b0c87a68239/models) and decompress into a local directory. Keep the original names without `.gz`. Select the ASR model(s) you need and always provision Silero VAD. Verify the **decompressed** files (e.g. `sha256sum` or PowerShell `Get-FileHash -Algorithm SHA256`):

| File | Use | SHA-256 |
| --- | --- | --- |
| `vi.tzf` | Vietnamese | `6c4f2ad58ad6444bae8c636c98d0ed6ef8305f266bac5769d948dcb366ade31f` |
| `en-ru-uk.tzf` | English | `78ab8bfdf294829dcc804ec9403283bb9ce4e69483ea59812c49ea5934b7ee69` |
| `silero_vad.onnx` | Both | `f6f4407b41e05e277e7f5cfd9b9ae957b1dfe763c6076a934734c0b448e09b31` |

The CLI reads the provisioned files directly; it never downloads models or sends audio. Use only trusted model files. See the [upstream licenses and attribution](https://github.com/dkaraush/tinyasr/tree/c2e03f26442ab2e4b9e14c3919a85eede2f86d84#license).

## Run

Build once with current stable Rust. Invoke the resulting binary directly to avoid Cargo network access at runtime:

```sh
cargo build --locked --release
./target/release/meeting-transcriber input.wav new-output-dir --models /path/to/models
./target/release/meeting-transcriber input.wav new-english-output --models /path/to/models --lang en
```

The output directory must be new. It contains `transcript.txt` and `transcript.srt`; both are empty when there is no recognized speech. Stderr reports model loading and inference separately, excluding file decode and export from inference time. The Windows executable (`.exe`) uses Media Foundation for integer PCM WAV and the first audio track of MP4/AAC. It rejects timestamp gaps greater than 60 seconds. Other platforms accept integer PCM WAV only. Input PCM is mixed to mono and resampled to 16 kHz in bounded audio buffers.

## Windows desktop

Run `MeetingTranscriber-Desktop.exe` from the Windows package, or build with
`cargo build --locked --release --features desktop` on Windows. For a GNU
cross-build, target `x86_64-pc-windows-gnu` with MinGW installed (override
`WINDRES` if the resource compiler uses another name). The default build is
the file CLI.

Place the required decompressed files in `models` next to the EXE. The app
never downloads them.

- **Tệp:** Open or drop a PCM WAV or MP4/AAC file, choose Vietnamese or English,
  and select **Chép lời**.
- **Trực tiếp:** Select the output device and language, then select **Bắt đầu**.
  This captures **all sound playing on that device**, including alerts, media and
  other calls. Teams is not required. When Teams is active on one distinct
  endpoint the app recommends it; otherwise it recommends the default output.
  You can override the recommendation before recording.
- **Lưu bản ghi âm** is off by default and remembers your choice. Check it
  before **Bắt đầu** to save the selected output and your microphone
  together under
  `Documents\Meeting Transcriber\live-YYYYMMDD-HHMM.m4a`. There is one file
  on the transcript's timeline. With the box off, the microphone is not opened.
  Existing files are never overwritten; transcript export uses the same session
  name. Audio uses Windows AAC (96 kbps, about 43 MB/hour plus container overhead).
  Complete fragments are flushed about every two seconds of audio; an abrupt
  shutdown can lose the in-progress tail. The player may not show a duration
  or seek bar after a crash; duration is written when the app finishes saving.
  Closing or discarding the transcript does not delete saved audio. An
  audio-write error does not stop transcription.
- With recording enabled, microphone speech is transcribed as **Tôi**.
  In a Teams desktop call (English UI), the app uses the microphone Teams is
  using and keeps your voice only while Teams shows it unmuted. If the state
  cannot be confirmed, your voice is left out. A mute shorter than about 1.1
  seconds may be missed. After you leave the call, the microphone stays closed
  until the next call. Without a Teams call, the Windows default communications
  microphone is captured until **Dừng**. Teams in a browser is not detected.
  A missing or disconnected mic is reported
  without stopping the selected output. Headphones reduce echo in the
  recording and duplicate speech in the transcript; there is no echo cancellation.
- **Dừng** or **Esc** stops; model loading or a current inference operation may
  have to finish first. A lost output or overload stops the session rather than
  switching inputs or silently skipping audio. Live sessions stop at eight
  hours or about 2 MiB of transcript, whichever is first. Copy final text or
  save TXT (UTF-8 with BOM) or SRT.
- Scroll up to pause following the newest lines in the chat transcript. Press
  **End** in the transcript or select **Về cuối** to resume. Ctrl+C copies
  selected bubbles (or the whole transcript without a selection); Ctrl+Shift+C
  always copies the whole transcript.
- Use **Phụ đề tách rời** for a separate subtitle window; closing it does not
  stop capture. Toggle **Luôn trên cùng** in that window.

See [the Windows validation protocol](docs/windows-validation.md).

## Checks

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
```

Both modes use TinyASR’s streaming recognizer; file mode saves only final text
and uses a fixed decoding schedule. Live also displays partial text and adjusts
the re-decode schedule to the CPU. Long stretches of exact digital silence
retain their timestamps without continuously running inference. Speaker and
mic each have a 15-second sample budget and a fixed packet limit.
SRT uses model-reported times; concurrent speaker output and mic cues may
overlap because they have independent timelines.

Licensed under either [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
