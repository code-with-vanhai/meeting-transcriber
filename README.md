# Meeting Transcriber

**Live meeting transcription on your own Windows PC, in Vietnamese or English. Works offline; audio never leaves your machine.**

**English** · [Tiếng Việt](README.vi.md)

> [!NOTE]
> **Experimental.** The app interface is in Vietnamese only. There is no prebuilt download yet, so you need to [build it yourself](#for-developers). The app is not code-signed, so Windows SmartScreen may warn you the first time you open it.

<table>
  <tr>
    <td align="center" width="50%"><img src="docs/images/live.png" alt="Live transcription: your speech on the right, computer audio on the left" width="340"></td>
    <td align="center" width="50%"><img src="docs/images/saved.png" alt="A stopped session showing the name of the saved recording" width="340"></td>
  </tr>
  <tr>
    <td align="center"><b>Live:</b> you on the right, computer audio on the left</td>
    <td align="center"><b>Stopped:</b> copy, export TXT/SRT, recording saved</td>
  </tr>
</table>

<p align="center">
  <img src="docs/images/subtitles.png" alt="Detached subtitle window" width="620"><br>
  <b>Detached subtitles:</b> keep them next to the meeting, optionally always on top
</p>

## Features

| | Feature | Details |
| --- | --- | --- |
| 💬 | **Live transcription** | Transcribes everything played on the speaker or headphones you choose, as a timestamped chat |
| 🎙️ | **Optional recording** | One checkbox; computer audio and your mic go into a single `.m4a` file |
| 🔇 | **Follows the Teams mute button** | Mute yourself in Teams and the app stops recording and transcribing your voice |
| 🪟 | **Detached subtitles** | A small window with the current sentence and adjustable text size |
| 📄 | **File transcription** | Open or drag in a WAV or MP4 file |
| ⬇️ | **Export** | Copy, `TXT` or `SRT` subtitles |

## Quick start

Tested on Windows 11.

**1. Set up the folder.** [Build the app](#for-developers), rename it if you like, and put the [speech models](#download-the-speech-models) in a `models` folder beside it:

```text
MeetingTranscriber/
├── MeetingTranscriber-Desktop.exe
└── models/
    ├── vi.tzf            Vietnamese
    ├── en-ru-uk.tzf      English
    └── silero_vad.onnx   always required
```

**2. Join your meeting first**, then open the app.

**3. On the Trực tiếp (Live) tab**, choose the speaker or headphones you are listening on, and the language.

**4. Want a recording?** Tick **Lưu bản ghi âm** (Save recording). The app remembers this choice.

**5. Press Bắt đầu (Start).** When you are done, press **Dừng** (Stop), then copy or export the transcript.

> [!TIP]
> Use headphones. There is no echo cancellation yet, so with loudspeakers your mic may pick up other people and their words may appear twice.

> [!IMPORTANT]
> Tell everyone in the meeting before you record or transcribe it.

## When is my mic used?

The app opens your mic only when **Lưu bản ghi âm** (Save recording) is ticked.

| Situation | Your voice | Computer audio |
| --- | --- | --- |
| Recording not ticked | Mic never opened | Transcribed only |
| In a Teams call, **unmuted** | ✅ Recorded and transcribed | ✅ Recorded and transcribed |
| In a Teams call, **muted** | ❌ No | ✅ Recorded and transcribed |
| Teams mic state cannot be read | ❌ No | ✅ Recorded and transcribed |
| After leaving the Teams call | ❌ No, until the next call | ✅ Recorded and transcribed |
| No Teams call since the start | ✅ Windows default communications mic | ✅ Recorded and transcribed |

During a call, the app uses the same mic as Teams and shows its name on screen.

> [!WARNING]
> - Mute detection works only with the **Teams desktop app set to English**. The app does not recognise Teams in a browser, Zoom or Google Meet, so your mic is recorded until you press **Dừng** (Stop).
> - A mute shorter than about 1.1 seconds can be missed. To say something privately, stay muted for at least 2 seconds.

## Privacy and files

```mermaid
flowchart LR
    S["🔊 Computer audio"] --> R["Recognition<br>on your PC"]
    M["🎙️ Your mic"] --> G{"Unmuted<br>in Teams?"}
    G -- "Muted / unknown" --> X["🚫 Discarded"]
    G -- "Unmuted" --> V["Your voice"]
    V --> R
    R --> T["💬 Transcript<br>TXT, SRT"]
    S --> A["🎧 One .m4a file"]
    V --> A
```

*Shown for a Teams call with recording ticked. Without it, only computer audio goes to recognition.*

- **Nothing is uploaded:** the app does not download models or send audio or transcripts anywhere.
- **Audio is saved only when you tick recording**, to `Documents\Meeting Transcriber\live-YYYYMMDD-HHMM.m4a`. Existing files are never overwritten.
- **Size:** about 43 MB per hour (AAC 96 kb/s, 48 kHz, mono).
- **If the app is closed abruptly:** what was recorded is kept, though the last few seconds may be lost. Players may not show the total length.
- **Transcripts are not saved automatically.** Export TXT or SRT before closing. Discarding a transcript does not delete the recording.

### Diagnostic logs

The desktop app appends local diagnostics to `logs/YYYY-MM-DD.log` beside the executable, by local calendar day. Logs include job status, device names, timing and errors, but never audio, transcript text, meeting or participant names, or input/output paths. Nothing is uploaded. On startup, the app removes dated logs older than 30 days. You can safely delete these logs; transcription and recordings are unaffected.
Check the log before sharing it: it contains speaker and microphone device names, which may include personal names.

## Keyboard shortcuts

| Keys | Action |
| --- | --- |
| `Ctrl+Enter` | Start or stop |
| `Esc` | Stop |
| `Ctrl+1` / `Ctrl+2` | File tab / Live tab |
| `Ctrl+O` | Open a WAV or MP4 file |
| `Ctrl+S` / `Ctrl+Shift+S` | Export TXT / export SRT |
| `Ctrl+C` | Copy the selection, or everything if nothing is selected |
| `Ctrl+Shift+C` | Copy everything |
| `End` | Jump to the latest line (in the chat) |
| `Ctrl` and `+` / `-` / `0` | Detached subtitle text: larger / smaller / default |

## Limitations

- It can mishear or miss words, especially at the start of a sentence. Check anything important.
- It does not identify speakers. It only separates **Tôi** (Me, your mic) from **Âm thanh máy** (Computer audio).
- It transcribes everything on the chosen device, including notifications and videos.
- A session lasts up to 8 hours or about 2 MiB of text. It stops if the output device disappears or the PC cannot keep up.
- Losing the mic does not stop a session; the app tells you and continues with computer audio.
- Tested with real speech in a one-person Teams meeting. Not yet tested with large meetings, 30-minute sessions, Bluetooth headsets or switching mics mid-call.

<details>
<summary><b>Troubleshooting</b></summary>

| What you see | What to do |
| --- | --- |
| No text appears | Check that you chose the speaker or headphones that are playing sound; press the refresh button beside the list |
| "Không đọc được trạng thái micro Teams" (cannot read the Teams mic state) | Set Teams to English and use the desktop app |
| "Không tìm thấy micro" (no microphone found) | Plug in a mic and check microphone permission in Windows settings |
| Words appear twice | Use headphones so the mic does not pick up the speakers |
| "Thu âm gián đoạn" (audio capture interrupted) | The PC may be overloaded; close heavy apps. The transcript may be missing a part |

</details>

## Download the speech models

You only need to do this once:

1. Download the matching `.gz` files from the [pinned TinyASR revision](https://huggingface.co/TelegramMessenger/TinyASR/tree/0b8ad96c026b90e3d47e20fa2b3d7b0c87a68239/models).
2. Extract them into the `models` folder, keeping the names without `.gz`.
3. Check the **extracted** files in PowerShell: `Get-FileHash -Algorithm SHA256 .\models\*`

| File | Used for | SHA-256 |
| --- | --- | --- |
| `vi.tzf` | Vietnamese | `6c4f2ad58ad6444bae8c636c98d0ed6ef8305f266bac5769d948dcb366ade31f` |
| `en-ru-uk.tzf` | English | `78ab8bfdf294829dcc804ec9403283bb9ce4e69483ea59812c49ea5934b7ee69` |
| `silero_vad.onnx` | Both | `f6f4407b41e05e277e7f5cfd9b9ae957b1dfe763c6076a934734c0b448e09b31` |

If you use one language, you can skip the other `.tzf` file. See [TinyASR's license and attribution](https://github.com/dkaraush/tinyasr/tree/c2e03f26442ab2e4b9e14c3919a85eede2f86d84#license).

## For developers

Written in Rust directly on Win32, WASAPI and Media Foundation; speech recognition by [TinyASR](https://github.com/dkaraush/tinyasr).

**Build the Windows app** (stable Rust):

```sh
cargo build --locked --release --features desktop
```

The result is `target\release\meeting-transcriber.exe`. To cross-compile from Linux, install MinGW and add `--target x86_64-pc-windows-gnu`; set `WINDRES` if your resource compiler has a different name.

**Command line** (the default build, also runs on Linux and macOS):

```sh
cargo build --locked --release
./target/release/meeting-transcriber input.wav new-folder --models /path/to/models --lang en
```

- `--lang` takes `vi` (default) or `en`.
- The output folder must not exist yet; it will contain `transcript.txt` and `transcript.srt`.
- Windows accepts PCM WAV and MP4/AAC; other systems accept PCM WAV only.

**Before submitting a change:**

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
```

| Where | What |
| --- | --- |
| `src/core/` | Pure logic, no I/O: chat, timestamps, Teams mic rules, MP4 writing |
| `src/platform/` | File reading, audio capture, recognition and the Windows interface |
| [`docs/windows-validation.md`](docs/windows-validation.md) | Windows test procedure and how to enable diagnostics |
| [`docs/architecture-patterns.md`](docs/architecture-patterns.md) | Architecture principles |
| [`AGENTS.md`](AGENTS.md) | Source conventions |

## License

[MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option. The speech models have their own licenses.
