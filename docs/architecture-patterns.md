# Architecture patterns

## Layer 1: Separate decisions from I/O

Keep each file at or below 600 lines. Keep event handling in `src/core/`: `AppState::step` updates state and returns effects, without I/O or unsafe code. Keep OS interaction in `src/platform/`; pass a concrete host through `impl PlatformHost` and propagate I/O errors. Wire the core and host in `src/main.rs`.

Keep unsafe code out of the core. If platform code needs it, use a small explicit unsafe block with a preceding `// SAFETY:` comment that names the invariant and explains how the caller or surrounding code establishes it.

## OS-as-Runtime

On Windows, evaluate WinHTTP for HTTP and WIC for image decoding before bringing in `tokio`, `reqwest`, or `image`. Choose based on portability, supported formats, and required behavior; do not add a second runtime or codec stack just for symmetry. The Layer 1 CLI uses neither native Windows APIs nor third-party crates.

## Layer 2: Windows design notes only

- **Wait for work.** Use `MsgWaitForMultipleObjectsEx` to wait for messages and synchronization handles. When a precise deadline is necessary, include a high-resolution waitable timer in the wait set. Prefer that to polling or calling `timeBeginPeriod(1)`.
- **Release borrows before reentry.** Use `RefCell::try_borrow_mut` when UI callbacks may reenter. Plan for a failed borrow; do not treat it as impossible or silently drop work. End the borrow before entering a modal loop or invoking code that can pump messages.
- **Wake the main thread.** Notify it with an event or posted message when worker results are ready instead of polling a channel. Set the worker stack to 256 KB only when measurements show enough headroom on the target; retain the default otherwise.
- **Match UI technology to the task.** Prefer native UI for a small HUD. Evaluate Tauri v2, iced, or egui for form-heavy UI. Test Vietnamese IME composition and commit behavior on the target platform before choosing.
