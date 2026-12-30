# Windows x64 developer probe — test runbook

Cross-built in WSL for `x86_64-pc-windows-gnu`. This is not a Windows runtime result or release candidate. Use Windows 11 build 22000+ (the process activation API requires at least build 20348), with Media Foundation installed. Do not run the executable through WSL interop. Use a consented personal Teams test call and only synthetic speech. Do not share transcript files or PID listings outside the test group.

## Prepare and test file import

Unzip locally. Open PowerShell in the extracted folder. Verify each `SHA256SUMS` entry before running; provision models separately per `README.md` and verify their uncompressed checksums. Models and accounts are not in the ZIP. `REVISION.txt` identifies the packaged commit and pinned runtime revisions.

```powershell
Get-Content .\SHA256SUMS | ForEach-Object {
    $expected, $file = $_ -split '  ', 2
    if ((Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash -ne $expected) { throw "Hash mismatch: $file" }
}
.\meeting-transcriber.exe .\fixtures\vi.wav out-wav --models .\models --lang vi
.\meeting-transcriber.exe .\fixtures\en-aac.mp4 out-mp4 --models .\models --lang en
.\meeting-transcriber.exe .\fixtures\video-only.mp4 out-no-audio --models .\models --lang en
```

The first two must exit 0 and export nonempty TXT/SRT. Compare recognized language and timestamps with the played fixtures; verify no SRT cue extends through silence to the next cue. The last must fail nonzero and create no output directory. Use a fresh output directory per run. Try an absent nonzero PID (confirm with `Get-Process`); expect `process not found`, nonzero exit, no output directory, and no fallback capture. If Windows denies permission to open or activate an existing PID, expect `access denied`, not `process not found`.

To diagnose a crash before `status=capturing`, set `$env:MEETING_TRANSCRIBER_WASAPI_TRACE = '1'` in the probe console and rerun from a local Windows folder. Save full stderr and `$LASTEXITCODE`; report the last `wasapi_stage` lines in order (the activation callback and wait markers can interleave). The markers identify the operation in flight, not necessarily the operation that corrupted the heap. Remove the variable after collecting the trace with `Remove-Item Env:MEETING_TRANSCRIBER_WASAPI_TRACE`.

## Short live probe

1. Open Teams Desktop, enter a personal test call and identify the rendering tree. In Task Manager → Details, or with the commands below, record the Teams image/PID and parent PID. Pick the topmost **Teams instance** owning the relevant renderer descendants (often `ms-teams.exe` with WebView2 descendants), not Explorer, a launcher shared by other apps, or an unrelated `msedgewebview2` instance. If the root remains alive but its renderer is replaced, verify whether its new process remains in the tree; this probe cannot infer call or renderer health from silence.
2. Before Teams, prove isolation with two independent PowerShell processes using different synthetic English phrases (or the same English fixture in non-overlapping playback phases). Note each `$PID`. Start an English diagnostic probe in a third console targeting only the target PID. Have the decoy play alone for at least 5 s with the target paused, then stop the decoy and play the target alone for at least 5 s. The first phase must have quiet measured signal and no transcription; the second must have signal and target transcription. For an additional simultaneous check, use distinct phrases. Different-language transcription alone is not evidence of isolation. Keep the mic off and do not route the decoy into the call.

```powershell
Get-CimInstance Win32_Process | Where-Object {
    $_.Name -match '^(ms-teams|teams|msedgewebview2)\.exe$'
} | Select-Object Name, ProcessId, ParentProcessId
# In a separate PowerShell console (target or decoy):
$PID; Read-Host 'Wait for status=capturing, then press Enter'
$sample = [System.Media.SoundPlayer]::new((Resolve-Path .\fixtures\en.wav).Path)
$sample.PlayLooping(); Read-Host 'Press Enter to stop playback'; $sample.Stop()
# In the probe console (enter the PID actually chosen):
$target = [uint32](Read-Host 'Target PID')
$env:MEETING_TRANSCRIBER_PROBE_DIAGNOSTICS = '1'
.\meeting-transcriber.exe probe $target 60 out-short --models .\models --lang en
Remove-Item Env:MEETING_TRANSCRIBER_PROBE_DIAGNOSTICS
```

3. Test duration expiry, Ctrl+C after hearing speech, and exit of the isolated target process while playing, as separate runs. Expect `status=stopped` with `reason=duration` or `reason=ctrl_c` (exit 0), or `status=source_lost` (nonzero) with accepted finals preserved. Start against a live but silent root to distinguish idle from lost source. A discontinuity/overflow is a distinct `status=capture_error` (nonzero); only the contiguous prefix is exported. For Teams, close the root process only in the isolated test session; leaving the call without exiting the root is not guaranteed to signal loss. There is no automatic restart.

## Diagnose source, signal and ASR in one Teams call

Keep the call and endpoint unchanged, mute the local mic and use only synthetic test phrases. First validate the isolated PowerShell control above. Then use two successive 60 s runs in the same call (one ASR per run); the remote reader repeats the same script on both runs after `status=capturing`:

- 0–8 s: remote quiet, play the local English decoy only; stop it at 8 s.
- 12–24 s: remote repeats “Hôm nay trời đẹp. Đây là cuộc gọi thử nghiệm.”
- 32–44 s: remote repeats “The red bicycle is beside the blue door.”
- Leave the remaining intervals quiet. Note actual phase changes relative to `status=capturing`; compare the appropriate language segment for each run.

```powershell
$target = [uint32](Read-Host 'Teams root PID')
$env:MEETING_TRANSCRIBER_PROBE_DIAGNOSTICS = '1'
foreach ($lang in 'vi', 'en') {
    Read-Host "Ready to repeat the same call script ($lang)? Press Enter"
    $run = Start-Process .\meeting-transcriber.exe `
        -ArgumentList "probe $target 60 out-teams-$lang --models .\models --lang $lang" `
        -RedirectStandardError "probe-teams-$lang.log" -NoNewWindow -Wait -PassThru
    "lang=$lang exit=$($run.ExitCode)"
}
Remove-Item Env:MEETING_TRANSCRIBER_PROBE_DIAGNOSTICS
```

Watch live stderr in a second console with `Get-Content .\probe-teams-vi.log -Wait` once the file appears (then use the EN log for the second run). Use fresh output directories. Do not run both probes at once. This compares repeated speech, not identical PCM. No waveform is written; TXT/SRT may contain recognized test speech and should stay local.

- `render_snapshot_ms` is monitor-relative. About four times per second, rows list each active session's endpoint ID, snapshot-local `session_index`, PID, `scope` and normalized `meter_peak`. `unknown` covers ambiguous multiprocess/system sessions and snapshot races. `meter_error` means no reading, not zero. The meter is sampled, so use sustained, repeated speech rather than a single short burst.
- `signal_start_ms` is captured-audio-relative. `rms_fs` and `peak_fs` are normalized mono PCM levels before resampling/ASR, in 1 s windows plus any trailing partial window. Quiet means peak ≤ 0.001 (−60 dBFS); `signal_quiet_frames` counts frames in quiet windows. Zero total frames means no packets, not measured silence. A decoy-only window should be quiet.
- During remote speech, active sessions only outside the tree plus quiet signal suggest checking the selected root. Active target-tree sessions plus quiet signal point to routing/capture or mute/downmix, not ASR. Clear signal following the remote script but no matching-language text points to ASR/model or input quality. If results conflict, compare with the PowerShell control; do not infer a root cause from active-session presence alone.
- Treat diagnostic timing as instrumentation, not baseline latency; unset the flag for latency measurement.
+
+### Teams playback is audible but root capture is quiet
+
+In the same personal call or Teams test call, keep the endpoint unchanged and run a short diagnostic probe against the Teams root. Alternate quiet and at least 5 s of audible synthetic remote speech or Teams test-call playback; log when playback was actually heard. With echo playback, distinguish the microphone recording phase from the later playback phase. Do not play the local decoy during this comparison.
+
+Use the `pid` whose session meter repeatedly rises during audible playback and falls during quiet. While still in the call, confirm the PID still exists and probe that PID directly with the same diagnostic flag, language and playback pattern (use a fresh output directory and log). Select only a verified Teams process; skip `pid=0` and treat `scope=unknown` as ambiguous. If several verified Teams PIDs track playback, probe them one at a time.
+
+- An active session whose meter stays flat has not shown render signal. If no verified Teams meter tracks playback, check all endpoint rows and scan errors; do not conclude Teams was silent when playback was heard.
+- A metered descendant with matching direct-probe PCM, but quiet root PCM in the repeated pattern, narrows the issue to the root selection or process-tree capture. A metered PID outside the tree with matching direct-probe PCM points to the wrong root.
+- A meter that follows playback while both root and direct-probe PCM stay quiet shows a mismatch between session activity and captured mono PCM; it does not by itself identify routing, multiprocess attribution or downmix as the cause. Do not investigate ASR before confirming PCM signal.
+
+## Measure latency and backlog

Use separated speech bursts (leave ≥3 s quiet after each), at least 20 per language where practicable. Save only timing diagnostics if reporting results. `first_partial_n` / `first_partial_p95_ms` measure model-estimated first word onset to first nonempty partial; `natural_final_n` / `natural_final_p95_ms` measure model-estimated last word end to a spontaneous commit. Timing includes capture, queue and inference; boundaries use the captured audio clock (WASAPI QPC) and TinyASR word estimates, not a human stopwatch or remote send time. Report count and nearest-rank p95 together for both metrics; `None` means no usable sample. Report forced final count separately (stop/source loss flush, excluded from p95), missing-clock chunks and negative-delay samples. If independent timing matters, compare recognized boundaries against known speech on/off markers in the original fixture; do not treat these estimates as exact acoustic boundaries.

`backlog_window_max_ms` every ~5 s is the largest age of packet end at ASR consumption completion (not time since last user speech); `backlog_max_ms` is the maximum for the run. Capture and inference use separate threads and a queue bounded to 128 packets. Overflow and WASAPI discontinuity terminate capture rather than silently cutting the timeline. Record whether window maxima stabilize or trend upward, and any overflow/loss detail. Do not report zero latency from an empty run.

After all short runs pass, use a fresh output directory and `probe $target 1800 out-30m --models .\models --lang en` in the same personal test setup. Alternate known speech and silence; play unrelated audio at the beginning, midpoint and end. Record Windows build, Teams version, device type, chosen process tree, first-partial and natural-final count/p95, forced final count, backlog series/max, expected decoy exclusion, exit reason/code, and transcript timing anomalies. Do not call it a pass if no target speech was recognized, decoy speech leaks, backlog grows throughout, or capture abnormally terminates.
