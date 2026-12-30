# Meeting Transcriber

Local transcription to timestamped UTF-8 TXT and SubRip. The CLI uses one language per run (Vietnamese by default, `--lang en` for English). The Windows developer probe can capture an explicitly selected process tree. It does not contact Teams, detect language, capture the microphone, or label speakers.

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

## Windows desktop: file transcription

Run `MeetingTranscriber-Desktop.exe` from the Windows package, or build with
`cargo build --locked --release --features desktop` on Windows. For a GNU
cross-build, target `x86_64-pc-windows-gnu` with MinGW installed (override
`WINDRES` if the resource compiler uses another name). The default build remains
the CLI and process-loopback probe.

Place the required decompressed files in `models` next to the EXE. The app
never downloads them. Open or drop a PCM WAV or MP4/AAC, choose Vietnamese or
English, and select **Chép lời**. **Esc** requests a stop; model loading or
the current inference/decoder operation must finish before stopping. Committed
text remains available. Copy or save TXT (UTF-8 with BOM) or SRT. The app does
not record live audio.

## Windows process-loopback probe

```powershell
.\meeting-transcriber.exe probe 1234 60 new-output-dir --models .\models --lang en
```

Requires Windows build 20348 or later. Supply the root PID of the process tree that renders the test audio; the probe does not discover Teams or fall back to system loopback. It stops on Ctrl+C, the duration limit, root exit, or capture failure. After capture starts, it exports recognized finals even on source loss or capture error and exits nonzero for those failures. Silence alone is not source loss. Diagnostics contain timings/counts, not recognized text. See [the Windows test runbook](docs/windows-probe.md).

## Checks

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
```

The file decoder and process loopback supply normalized PCM to the ASR adapter. The std-only transcript core keeps provisional text out of final exports. SRT uses the word time boundaries reported by the model, clamped to observed audio and to avoid overlaps; it does not extend a cue to the start of the next one.

Licensed under either [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
