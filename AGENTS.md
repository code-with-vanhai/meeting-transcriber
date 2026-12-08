# Repository rules

- Keep every file at or below 600 lines. Split by responsibility before hitting the limit.
- Keep Layer 1 runtime dependencies limited to `std`. Keep `src/core/` free of I/O and unsafe code. Apply effects in the host through static dispatch; propagate host errors.
- Place a `// SAFETY:` comment immediately before every unsafe block. Explain the invariant and why it holds at that call site, not just what the block does. An unsafe function does not exempt its operations from this rule.
- Use [OS-as-Runtime and Layer 2 guidance](docs/architecture-patterns.md) when selecting dependencies, waiting for events, moving work off the UI thread, or choosing a UI stack. Do not add Layer 2 implementation as part of the starter.
- Run the four checks in [README.md](README.md) before handing off a code change.
