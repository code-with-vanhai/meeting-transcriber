# Architecture patterns

## Layer 1: Separate decisions from I/O

Keep each file at or below 600 lines. Keep event handling in `src/core/`: `AppState::step` updates state and returns effects, without I/O or unsafe code. Keep OS interaction in `src/platform/`; pass a concrete host through `impl PlatformHost` and propagate I/O errors. Wire the core and host in `src/main.rs`.

Keep unsafe code out of the core. If platform code needs it, use a small explicit unsafe block with a preceding `// SAFETY:` comment that names the invariant and explains how the caller or surrounding code establishes it.

### Keep time outside the core

Never read the clock (`Instant::now`, `SystemTime::now`) or sleep in `src/core/`. The host owns timers and sends elapsed durations or timer notifications as explicit `Event`s. Tests inject those events in order and assert the resulting `Effect`s; they neither wait nor depend on wall-clock time. The example CLI sends `TimerElapsed` immediately; the core emits `Finished` only if a run has started.

### Tune debug dependencies, not the whole application

Use the commented `[profile.dev.package]` template in the root `Cargo.toml` only in downstream projects that actually use the named dependencies. Select the packages on a measured hot path (for example, ZIP/Deflate, XML or JSON) and keep application code at the default `opt-level = 0` for short incremental builds. Use the workspace-root manifest; qualify the package version when multiple versions resolve and only one is on the hot path. Compare a small representative debug/test workload and fresh build time: optimizing dependencies can make the first build and dependency rebuilds slower. Leave release settings independent.

## OS-as-Runtime

On Windows, evaluate WinHTTP for HTTP and WIC for image decoding before bringing in `tokio`, `reqwest`, or `image`. Choose based on portability, supported formats, and required behavior; do not add a second runtime or codec stack just for symmetry. The Layer 1 CLI uses neither native Windows APIs nor third-party crates.

## Layer 2: Choose a host

| Host | Choose it for | Validate before committing |
| --- | --- | --- |
| `CliHost` (default, zero dependencies) | CLI, daemon, worker, or MCP server; no graphical surface | Keep OS interaction in the host. |
| Tauri v2 + WebView2 | Document readers and HTML/CSS/Markdown/EPUB, complex forms, text selection, Vietnamese IME | Reuses the Windows runtime rather than bundling a browser; measure package size, combined WebView2 process memory, cold start, and IME on Windows. Check WSL2 cross-build and runtime separately. |
| egui / eframe | Compact internal inspector or engineering tool; ready-made tables, inputs, and plots in a single GPU-rendered app | Verify text input/IME, GPU behavior, WSL2 cross-build, and any required WASM features on the target. |
| Win32 + Direct2D | Windows-only overlay/HUD with a small footprint, few dependencies beyond system APIs, and no complex forms | Budget for native window and input handling; measure binary size and memory on the target. |
| GPUI 0.3.x or later | Pilot only for deeply customized GPU canvas or virtual lists with a high-refresh target (for example, 120 fps), or a requirement to share Rust view code between desktop and browser | Treat frame rate and full WASM view parity as pilot acceptance goals, not guarantees. Exercise text selection, IME, and the release build on the target. |

Four constraints to budget for in [GPUI 0.3.0](https://github.com/zed-industries/gpui/tree/531fd5df2f7fb9c6f8406f885c5254dfa5755ba9):

1. **Toolchain and dependency footprint.** Upstream uses Rust edition 2024 and does not promise an MSRV. Its workspace lockfile contains 731 package entries across versions and targets, not 731 dependencies in each app build. A consuming crate need not change its own edition.
2. **Controls.** Budget for a widget layer and selectable text: generic text rendering does not provide text selection or a complete set of form controls by default.
3. **Native embedding.** `NativeView` is macOS-only in this version; do not use it as a portable escape hatch.
4. **Windows release builds.** Plan for the supported MSVC toolchain and the Windows SDK's `fxc.exe` to produce D3D11 `.cso` shaders. Cross-host release builds need matching precompiled shaders via `GPUI_SHADERS_DIR`; debug placeholder shaders do not produce a usable renderer.

### Event-loop rules for every graphical host

- **Queue reentrant callbacks.** A Win32 window procedure or AppKit delegate can run while the host is applying an effect. Enqueue an `Event` rather than mutating app state synchronously from such callbacks. Release any mutable state borrow before applying effects or entering code that can pump messages. If a host uses `RefCell::try_borrow_mut`, defer work when the borrow fails rather than dropping it.
- **Use weak references in long-lived callbacks.** Listeners, closures, and timers that refer back to the state or window capture a `Weak` handle. Upgrade it only while handling the callback; if the owner is gone, stop.

### Windows event loop

- **Wait for work.** Use `MsgWaitForMultipleObjectsEx` to wait for messages and synchronization handles. When a precise deadline is necessary, include a high-resolution waitable timer in the wait set. Prefer that to polling or calling `timeBeginPeriod(1)`.
- **Wake the main thread.** Notify it with an event or posted message when worker results are ready instead of polling a channel. Set the worker stack to 256 KB only when measurements show enough headroom on the target; retain the default otherwise.
