# Windows desktop validation

Run on Windows using the packaged EXE and the three locally provisioned model files in `models` beside it (see [README](../README.md)). Use synthetic or personal test speech, not a real meeting. Start from a fresh folder. Record the package SHA-256, Windows build, output/mic device names, test language and result of each case. Do not send audio or transcripts out of the test machine.

1. **No call:** Quit Teams. Open the app and confirm Live starts on the selected output only after **Bắt đầu**, with mic off. Start with silence, play a short local spoken clip and then go silent again. Confirm elapsed advances through silence; first partial, final, and exported timestamps follow the actual audio. Check copy, TXT/SRT (no partial), stop on Esc, and the unsaved-close choices. Open/close detached subtitles without stopping capture; test always-on-top and font shortcuts. In File, open a WAV and an MP4, transcribe and export, and stop one job mid-file. Check Tab/Shift+Tab, keyboard shortcuts, and 100/125/150/200% DPI, including a monitor move and minimum window size.
2. **One Teams test call:** If available, route Teams to a non-default output, open Live and refresh while the call is audible. Verify the recommended endpoint and manually select a different endpoint, then switch back explicitly before starting. Use Echo or a consenting test caller. With mic off and monitoring on headphones, verify a local spoken phrase that is not played back is not transcribed; heard call audio is. Play speech in another app on the same device and check that it is transcribed; the app does not attempt to identify the audio owner. Confirm another app playing on a different output does not enter this transcript.
3. **Mic and device changes:** Start with **Lưu bản ghi âm** checked. Verify local speech is marked `Tôi:` and the speaker-echo warning appears on non-headphone output. Check an absent mic, denied microphone access, and removal or change of the default communications mic during a run. Verify the warning and that speaker transcription and the same `.m4a` continue, without switching mics. Separately change the default output or remove the selected output and verify its stop/notice and retained finals. Restart Teams without changing output: silence alone should not stop the session.
4. **30 minutes:** Use repeated speech plus silence, first with speaker only, then with mic if comparing both modes. Capture at least 20 clearly annotated speech intervals and note visible partial/final arrival using a screen recording or external stopwatch on the same time base. Measure first text from spoken onset and final from acoustic end. Report p95 for each, sample count, queue delay trend, errors, and speech omissions (include misses, not just successful timings). Targets: 1 s first text, 2 s final. Check the visible overload/source-loss state and exported finals if either occurs, and confirm no capture continues after stop/exit.

### Optional Live recording

In PowerShell, use the Documents known folder and take a baseline listing before
each case. Use synthetic speech only, no simultaneous app instances.

```powershell
$docs = [Environment]::GetFolderPath('MyDocuments')
$dir = Join-Path $docs 'Meeting Transcriber'
$before = @(Get-ChildItem -LiteralPath $dir -Filter *.m4a -ErrorAction SilentlyContinue).FullName
$app = Start-Process -FilePath .\MeetingTranscriber-Desktop.exe -PassThru
# After Stop or the abrupt-close case, list the files created by this run:
Get-ChildItem -LiteralPath $dir -Filter *.m4a | Where-Object FullName -NotIn $before
```

1. With a fresh preference, confirm **Lưu bản ghi âm** is unchecked. Start and
   stop Live; no new audio file or folder if absent. Repeat the same fixtures on
   an earlier baseline build and this build with the box off: three Live runs each;
   compare missed phrases and timestamps, not one differing line. For a disk
   audit, filter Process Monitor by the app PID and check that no audio or
   temporary recording is created.
2. Turn the box on and use headphones. Start, verify the checkbox is locked and
   the status says it is saving, speak/play distinct markers separated by at least 10 seconds
   of actual loopback idle, and repeat near the end of a 30-minute session.
   Stop, export SRT, and confirm the displayed audio names/folder and export
   basename. Open in the standard Windows Media Player, verify the displayed
   duration is finite and matches the audio through the end, and seek to the early
   and late SRT ranges. Record the audible marker position minus its SRT
   timestamp at each point and the change in offset; use source fixture marker
   times to distinguish recognition boundary error from recording drift.
   Restart twice within the same minute to verify exclusive naming. Reopen the
   app and check the preference was remembered.
3. Verify exactly one new `.m4a` includes both distinct markers, including a
   simultaneous section without audible clipping. In a Teams Desktop call, mute
   yourself and repeat the local marker. It must appear neither as `Tôi:` nor
   in the recording; the loopback marker must still be audible. Verify there
   is no separate microphone control, and **Dừng** spans the full action row.
   Repeat using a different device format (e.g. Bluetooth) and compare alignment
   again after 30 minutes. Suspend and resume during another run; confirm both
   sources recover if Windows keeps the endpoints. Repeat with Documents on a
   disposable slow volume and verify both source markers after recovery.
4. Start with recording on and continue playing distinct speech for at least
   20 seconds. While still recording, run `Stop-Process -Id $app.Id -Force`.
   Open the newly created file from the listing in Windows Media Player. Verify
   it plays and seeks, and measure the missing tail against the fixture clock.
   Repeat while the loopback endpoint is temporarily idle. Record player name
   and version, last playable marker, and whether seeking still works. An
   interrupted file retains its committed fragments but may show no duration
   or seek bar in Windows Media Player: the header is not rewritten during capture.
5. In an isolated test profile with no existing recording folder, deliberately
   block folder creation with `New-Item -ItemType File -Path $dir -ErrorAction Stop`.
   Start with recording checked; expect a warning, intelligible transcript and
   no claim of a saved file. Remove only that test file afterward. If a disposable
   restricted-volume Documents folder is available, also fill it after several
   seconds and verify the saved prefix plays, transcription continues, and the
   warning and saved path agree. Never fill a real user volume.

### Live recovery and controls

- **Khung chat:** Compare ready, recording-off/on, lost-mic/speaker, recording-error, stopped, missing-model and File states with the option C mockups. Skip C-05; use the full-width Stop row from C-04 in every running state. At minimum size and 100/150/200% DPI, verify the entire recording hint is visible, 16 DIP margin on both sides of the four-button row, disabled label contrast, dark/high-contrast text, and at least 120 DIP transcript room with a banner. Resize across monitors while capturing; verify long bubbles wrap and don't flicker. Scroll up during updates: content under the cursor stays put; **Về cuối** and End follow newest. Verify Tab, arrows, Home/End, PgUp/PgDn, Space, Shift+click/arrow, context copy, Ctrl+A/C, Ctrl+Shift+C and TXT share the same `Tôi:` attribution. Check repeated open/close and DPI moves for growth in GDI objects. Custom screen-reader list items are not implemented.
- **Chat geometry:** At 144 DPI repeat the 520×860, 420×620 and 900×860 DIP captures and the scrolled-up capture. The closed speaker/language controls have one outline containing the chevron; open each with the mouse and keyboard and verify normal selection. Check the centered refresh icon and the speaker hint descenders. Scroll up: only the round arrow should overlay the chat, above the footer line; click it and check End. Bubbles can reach the footer line while scrolling, with breathing room below the final bubble at the end.
- **Synthetic transcript (separate ChatFixture ZIP):** Unzip it and run `.\MeetingTranscriber-ChatFixture.exe` in PowerShell with `$env:MEETING_TRANSCRIBER_CHAT_FIXTURE='typical'` for 5,000 realistic-length cues or `'1'` for 5,000 stress cues. Set `$env:MEETING_TRANSCRIBER_CHAT_RESIZE_LOG=Join-Path $PWD 'resize-typical.log'` to a new filename per run. No audio or models are used. Test initial loading, 420→520 DIP resize, edge drag and DPI/text-scale change in both modes. Verify follow-latest and a scrolled-up anchor during the delayed reflow. Record the longest UI response time (target about 100 ms for typical), longest slice (`reflow_us`), and time to convergence (`remaining=0`) separately. No reflow is expected during a drag or for a height-only change after convergence. Clear both environment variables afterward. The release ZIP has no fixture.

### Teams microphone (Windows 11, new Teams, English)

1. Start transcription with **Lưu bản ghi âm** off. Speak into the mic and play computer audio. Confirm no mic is opened by Meeting Transcriber and only computer audio is transcribed.
2. With recording on, start outside a call (try Teams closed and Teams idling). Speak a unique phrase; check that it appears under `Tôi:` and in the recording. Join a solo Teams call with the mic muted. Keep different continuous test audio on the speaker; it should remain intact throughout.
3. Note the time of each actual click. Unmute, wait one second, say a distinct live phrase, mute, wait one second, say a different phrase, and repeat. The live phrases should be audible and transcribed; muted phrases must not appear in either output. Check that the card changes between recording the mic and withholding it, and that a sentence already admitted is finalized at mute. Check the resulting `.m4a` through the transitions for correct timing.
4. Repeat while Teams is minimized and during screen sharing (including starting and stopping the share). Close the main Teams window mid-call, if it can be closed without leaving; test with the taskbar in overflow if available. If no recognized mute indicator is readable while Teams still owns a capture session, the card should report the unreadable state and withhold the mic. Repeat with Teams in a non-English UI; only English labels are recognized.
5. Leave while muted. Say a distinct phrase after leaving; it must not be recorded or transcribed. Rejoin and unmute; only then should the mic resume. Stop while muted or unreadable; the application should stop without waiting for the accessibility provider.

6. Set the Windows communications mic to a different endpoint from the mic selected in Teams. Start with **Lưu bản ghi âm** on and verify the running card names the Teams microphone and both voice markers are present. Change the input device in Teams mid-call. Verify the name changes, only the mic is silent while switching, voice resumes on the new endpoint, and no interruption banner appears on a healthy switch. To diagnose unexpected interruptions, set `MEETING_TRANSCRIBER_METRICS` to a new filename and retain the speaker/mic gap reason and timestamp.
7. At 144 DPI and again with larger Windows text, verify the running card wraps a long mic name with both a recording error and a muted/unreadable mic. Verify the full Warning banner text, then stop and check that a green saved banner also fits. Test outside Teams with no microphone attached; expect a missing-mic message, not a Teams read error.
8. Unplug and reconnect the active microphone, or deny shared-mode access and restore it. Verify one loss marker per episode, recovery without restarting the session, and responsive **Dừng** during retries.

Call presence uses the Teams Desktop mic button, Windows' taskbar microphone indicator, and active WASAPI capture sessions owned by Teams Desktop processes or their descendants (excluding Meeting Transcriber's own session). The Consent Store and browser calls are out of scope. If Teams Desktop is running, an absence reading requires all three sources to succeed and be negative in the same poll. After a call is seen, absence does not reopen the microphone. A full mute/unmute cycle between polls may be missed; the two UI sources were observed about 200 ms apart. Absolute click-to-read latency, overflow, non-English UI and closing the main Teams window were not established by the probe.

The mic gate admits only packets bracketed by two matching conclusive readings on the same device. An isolated unreadable poll can be bridged; a reported mute, call end, or endpoint switch cannot. The nominal poll period is 100 ms. A mute/unmute completed between observations can be missed: the upper bound on an accepted bracket is 1,075 ms, not a click-to-detection guarantee. Stop uses only completed brackets; unresolved mic tail becomes silence. Test without a competing accessibility watcher. The metrics file lists each observation's QPC interval, state and reason when unknown, along with cumulative admitted and withheld audio durations. A nonzero `mic_trace_dropped` identifies an incomplete diagnostics trace.

With recording enabled, verify the `.m4a` uses the 48 kHz mono shared-mode inputs directly (96 kb/s AAC); 16 kHz low-pass conversion is only for recognition. Repeat with separate speaker and mic speech, simultaneous speech, and muted mic. Use a Windows endpoint with a 48 kHz or higher mix format for an extended-bandwidth test: requesting a 48 kHz stream cannot restore bandwidth absent from an endpoint or a Bluetooth profile.

**Routing limits:** If multiple Teams capture endpoints are active, the current endpoint stays selected while it is in that set. The dual-active join interval lasted about nine seconds on the test PC. An unrelated active capture endpoint that cannot be enumerated makes the scan incomplete; mic audio stays withheld until a complete reading is available, even if the current mic itself still works.

### Daily diagnostic log

Start the Desktop executable from another working directory. Run Live (mute/unmute, change mic, stop and save) and File (success and failure). Check `logs/YYYY-MM-DD.log` beside the EXE while both the app and a second instance are running: lines must be readable, complete, and grouped by instance/session, without transcript, filenames or paths. Run across local midnight; verify the same session continues in the next day's file. Before starting, seed valid log names 30 and 31 days old, lookalike names, and a reparse-point `logs` folder in a separate test copy. Verify only the 31-day regular file is removed and the reparse target is untouched. With an unwritable log location, verify one notice and uninterrupted transcription.

With recording enabled, close the main window during Live and let it close normally. Verify the recording outcome, final summary and job stop are present without waiting before closing. Normal exit allows up to 250 ms to drain queued diagnostics after the window closes; a stalled log writer or forced termination can leave final rows unwritten.

### Subtitle resize and capture startup
- **ChatFixture, no audio:** Run `typical` as above; do not click **Bắt đầu**. Open **Phụ đề tách rời**; close with X, reopen immediately, close with the toggle, and repeat. Press Ctrl+Plus/Minus/0 with subtitles open and closed. Switch to **Tệp** while subtitles are open; they should close. Return to **Trực tiếp** and reopen them. Shrink the subtitle window and let the fixture partial grow; expect whole visible lines with the newest tail at the bottom. While the subtitle text is unchanged, drag the detached window narrower and wider: expect a complete repaint without waiting for another caption. Minimize the main window, change Windows text size in Accessibility settings (or send `WM_SETTINGCHANGE`, `0x001A`, to the minimized main window), then restore; expect intact wrapping and usable scrolling. Restore the previous Windows text size after the test.
- **Speaker fails at Start (recording on):** Remove the selected output after refreshing the list but before pressing **Bắt đầu**. Check that the app reports the speaker error, does not activate the microphone, and does not create a recording folder or file.

- **Display regression:** Capture the subtitle window repeatedly while the fixture partial grows, at minimum and wider sizes. With text present, expect no background-only frames and whole visible lines. During live capture, check both lines of the running card at 144 DPI and at larger Windows text sizes; the status descenders must remain visible and the hint must sit below them.
- **UI not draining:** With speech playing to the selected output, hold the detached subtitle context menu open for 25 seconds. On dismissal, expect all finalized lines in order, only the current partial (if any), no overload, and recording still active. Repeat while dragging the main window. Compare export with the spoken fixture.
- **Quiet mic:** With the speaker idle, leave the mic enabled in a quiet room for several minutes. Check that memory does not rise steadily and idle CPU is lower than when speaking. Speak quietly after the pause; verify the first words, `Tôi:` and time alignment. Watch `mic_queued_ms` for growth with the speaker idle, and repeat with a Bluetooth mic if available.
- **Endpoint before Start:** With Live already open, change the Windows default without touching the output selector. Start only on the endpoint displayed; if that endpoint disappeared, expect an error, not silent fallback. After a source-loss error with unsaved text, cancel the discard prompt and verify the error and transcript remain.
- **Phụ đề tách rời:** Compare C-17/C-18. Try the pin button and existing **Luôn trên cùng** context action; verify the original preference persists after reopening. Check min size, accented `Tôi:` prefix, zoom shortcuts and ellipsis on all three lines.
- **Stop/close:** Stop normally during the last words and confirm they are finalized. Disconnect the output mid-sentence and check the stop warning and retained text. Disconnect just the mic in a separate run and check that speaker audio and text continue. Under overload or with a backlog on close, check prompt recovery and that finalized text is exportable. The grace period limits queued audio sent to ASR; an in-flight packet or final decode is not preempted.

For backlog evidence, launch from PowerShell with a new metrics path for each
session (leave the environment variable unset for ordinary use):

```powershell
$env:MEETING_TRANSCRIBER_METRICS = Join-Path $PWD "live-$([guid]::NewGuid()).log"
Start-Process -Wait .\MeetingTranscriber-Desktop.exe
Remove-Item Env:MEETING_TRANSCRIBER_METRICS
```

The metrics file contains timing and counters only. Watch `queued_ms`,
`mic_queued_ms`, and `capture_age_max_ms` for growth. The capture age is not the
time to a partial or final. `discontinuities` counts flagged timestamp jumps
between active packets (over 2 ms and at most 150 ms). A standalone WASAPI
flag or silence-to-sound boundary does not prove audio was lost. If there are no metrics samples,
do not report zero backlog. Test a new path and an existing path: the latter
must report an error rather than overwrite the file.

For the omission regression, run `vi.wav`, `en.wav`, `stress.wav` and the Echo
speaker WAV through File and Live. Count complete sentences, missing greetings
and substitutions, not just total cue count; watch the beginning after both
short and long silence. Include a video-only MP4: the error banner must show
one cross, with the decoder error in Details. Check Live after a silent pause
and with a second application playing: an idle restart should not show a loss
warning, and no owner-attribution notice should appear. Compare battery/AC and
idle/speaking CPU separately. A transient stall below the audio budget should
recover; a sustained stall should leave a visible overload error and keep
finals.

## Prior release comparison (WSL, not Windows acceptance)

On the same 14 s Echo excerpts, timed sequentially with release builds: the previous CLI's single-threaded streaming path took 13.81 s with speech and 7.66 s on the silent process stream. The offline path in `e6e0c357` took 0.73 s and 0.011 s respectively; one CPU with the new path took 1.52 s with speech. On the full ~90 s WAVs, that offline path took 1.60 s with speech (three cues) and 0.083 s on the process stream (no cues), excluding model load. TinyASR's live path runs its incremental decoder before deciding voice activity and re-decodes open speech for finals; the offline path gates speech decoding and uses the model's offline segmentation. Both builds optimized TinyASR; this is not evidence of a build-flag regression. Different inputs and paths prevent extrapolating to the earlier 10-minute result.

For the speech excerpt we compared the app's 44.1 kHz stereo downmix/resampling with independent windowed-sinc resampling to 16 kHz mono fed directly to the same TinyASR file model. Both produced identical word text and cue boundaries, including `3 ký 12` for `toa ba, ghế mười hai`. The old streaming path also made that substitution on both inputs; its other words varied. This points to recognition/segmentation rather than this resampling choice for the cited phrase. No correction dictionary is applied.

One paced WSL replay of the same independently resampled excerpt to the live model (up to four threads, low-CPU mode and measured clock, no WASAPI/UI) showed first partial ~0.41 s after model-estimated onset and final ~2.78 s after model-estimated end. Worst delivery lag was 0.82 s. The model may wait up to 3 s of silence when its end-of-utterance head does not confirm an end. This is one observation, not a p95; it misses the final target and does not establish live latency on Windows.
