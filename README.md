# rust-lean-starter

A dependency-free Rust CLI starter. The pure state machine handles events and returns effects; the CLI host writes those effects to stdout. Debug logs are off by default and go to stderr when enabled.

## Start from the local repository

Use a current stable Rust toolchain with Cargo, rustfmt, and Clippy.

```sh
git clone --local /path/to/rust-lean-starter my-app
cd my-app
cargo run
RUST_LEAN_DEBUG=1 cargo run
```

In PowerShell, enable logging with `$env:RUST_LEAN_DEBUG = '1'` before running and clear it afterward with `Remove-Item Env:RUST_LEAN_DEBUG`.

The local clone has an `origin` pointing to the starter. Run `git remote remove origin` to detach it, then rename the package in `Cargo.toml` and update the binary name in `tests/cli.rs` and CI. Keep both license files when reusing this code under the same dual license.

## Checks

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
```

The release binary is `target/release/rust-lean-starter` (add `.exe` on Windows).
The tests cover state transitions and verify that enabling debug logs changes stderr without changing stdout.

See [architecture patterns](docs/architecture-patterns.md) for the core/host boundary and Layer 2 design notes. Layer 2 is not implemented.

Licensed under either [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
