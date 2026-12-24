# Security Policy

Because `deskmage` observes the screen and dispatches desktop input, we treat safety, privacy, and sandboxing as first-class security boundaries enforced in compiled Rust and OS FFI code—never by model prompts alone.

## Security invariants in scope

Please report any bypass or weakness affecting:

- **Risk Firewall (`crates/core/src/firewall/`):** bypassing `Red` human confirmation for sends, deletes, payments, credential operations, outside-workspace writes, or destructive terminal commands (including Unicode normalization, control-character, or shortcut tricks).
- **Privacy Masking (`SecureFieldMask`):** unmasked password fields (`AXSecureTextField`, `input[type=password]`, `IsPassword`, `ROLE_PASSWORD_TEXT`) or credential-manager windows leaking into screenshots, OCR, or model payloads.
- **Secret Handling (`crates/core/src/secret.rs` & OS keystores):** API keys leaking into logs, error strings, serialized JSON, playbooks, or remaining unzeroized in buffers.
- **Shadow Tool Confinement (`crates/core/src/shadow/`):** escaping the workspace directory handle (`cap-std` path traversal / symlink / TOCTOU), or escaping macOS Seatbelt / Linux `bubblewrap` shell confinement.
- **Local IPC & Browser DevTools (`crates/cli/`, `crates/cdp/`):** unauthorized local user access to Unix sockets or Windows Named Pipes, non-loopback CDP attachment, or synthetic clicks approving review cards / re-arming `Esc×2`.

## Reporting a vulnerability

**Please do not open a public GitHub issue for security vulnerabilities.**

Instead, report privately via [GitHub Security Advisories](https://github.com/SiluPanda/deskmage/security/advisories/new) on this repository with:

1. A clear description of the vulnerability and the affected crate/OS.
2. Minimal reproduction steps or a failing test case.
3. Any suggested fix or mitigation (optional).

We aim to acknowledge reports within 48 hours and coordinate a fix before public disclosure.
