## Summary

<!-- Describe what this PR changes and why. -->

## Verification

- [ ] `cargo fmt --all -- --check`
- [ ] `cargo clippy --workspace --all-targets --all-features -- -D warnings`
- [ ] `cargo test --workspace` (including `workspace_policy`: zero blind sleeps, `unsafe` confined to FFI modules with `// SAFETY:` comments)
- [ ] Cross-target check (`scripts/xcheck.sh x86_64-unknown-linux-gnu` / `x86_64-pc-windows-msvc`) if touching shared crates or platform traits
- [ ] Updated docs (`README.md`, `PLATFORMS.md`, `PROTOCOL.md`, or regenerated `BENCHMARKS.md`) where applicable
