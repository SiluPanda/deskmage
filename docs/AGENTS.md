# Agent Onboarding & Integration Guide

`deskmage` exposes one deterministic, code-enforced computer-use runtime to **any** AI agent — over [MCP](https://modelcontextprotocol.io) (`2026-07-28` and `2025-*` revisions), raw NDJSON local sockets ([PROTOCOL.md](../PROTOCOL.md) v1.2), CLI commands, or progressive-disclosure `SKILL.md` playbooks.

> [!IMPORTANT]
> **How the architecture works:** `deskmage daemon` owns the desktop engine, the deterministic Rust Risk Firewall, the click-through overlay, the Red review card (which ignores deskmage's own clicks), and the `Esc×2` kill switch. Your AI agent connects via `deskmage mcp` (stdio) or the local user-only socket, so **every agent shares the exact same safety boundaries and OS permission grants** — and no agent can ever approve its own `Red` actions.

---

## 60-Second First-Run Checklist

Before connecting an agent to your live desktop, verify your local installation in three quick commands:

```sh
# 1. Install (macOS on Apple Silicon, Linux on x86_64), or build from source
curl -fsSL https://raw.githubusercontent.com/SiluPanda/deskmage/main/scripts/install.sh | sh

# 2. Zero-risk tour on the simulated desktop (no API key, no OS permissions)
deskmage demo

# 3. Check OS permissions, displays, browsers, and sandbox availability
deskmage doctor
```

Then start the daemon in the mode you want:

```sh
# Safe sandboxed practice (simulated desktop — never touches your real screen)
deskmage daemon --sim

# Live desktop (macOS: Accessibility + Input Monitoring + Screen Recording)
deskmage daemon

# Live desktop + Chromium DevTools fast path + workspace-jailed Shadow Tools
deskmage daemon --cdp auto --workspace ~/Projects/my-workspace
```

> [!TIP]
> **Start with `deskmage daemon --sim` first** when testing a new agent client! Your agent will connect over real MCP / Protocol v1.2, call `observe` and `run_batch`, hit real `Green`/`Yellow`/`Red` firewall rules, and never touch a single window on your actual desktop.

---

## Connect Your Agent (Copy-Paste Setup)

> [!NOTE]
> Replace `deskmage` below with the full absolute path to your binary (e.g., `/Applications/Deskmage.app/Contents/MacOS/Deskmage` or `/Users/<you>/.cargo/bin/deskmage`) if your GUI agent app does not inherit your shell `PATH`.

### Google Antigravity (`agy` CLI & Antigravity App/IDE)

**One-command CLI registration:**

```sh
agy mcp add deskmage -- deskmage mcp
```

**Or edit `~/.gemini/antigravity/mcp_config.json` directly:**

```json
{
  "mcpServers": {
    "deskmage": {
      "command": "/path/to/deskmage",
      "args": ["mcp"]
    }
  }
}
```

### Claude Code

**One-command CLI registration:**

```sh
claude mcp add deskmage -- deskmage mcp
```

To make it available across all projects (user scope):

```sh
claude mcp add --scope user deskmage -- /path/to/deskmage mcp
```

### Claude Desktop

Add `deskmage` to your Claude Desktop config:
- **macOS:** `~/Library/Application Support/Claude/claude_desktop_config.json`
- **Windows:** `%APPDATA%\Claude\claude_desktop_config.json`

```json
{
  "mcpServers": {
    "deskmage": {
      "command": "/path/to/deskmage",
      "args": ["mcp"]
    }
  }
}
```

Restart Claude Desktop after saving.

### OpenAI Codex CLI

**One-command CLI registration:**

```sh
codex mcp add deskmage -- deskmage mcp
```

**Or add to `~/.codex/config.toml`:**

```toml
[mcp_servers.deskmage]
command = "/path/to/deskmage"
args = ["mcp"]
```

### Cursor

Add to `.cursor/mcp.json` (project) or `~/.cursor/mcp.json` (global):

```json
{
  "mcpServers": {
    "deskmage": {
      "command": "/path/to/deskmage",
      "args": ["mcp"]
    }
  }
}
```

### Windsurf

Add to `~/.codeium/windsurf/mcp_config.json`:

```json
{
  "mcpServers": {
    "deskmage": {
      "command": "/path/to/deskmage",
      "args": ["mcp"]
    }
  }
}
```

### VS Code / GitHub Copilot

Add to `.vscode/mcp.json`:

```json
{
  "servers": {
    "deskmage": {
      "type": "stdio",
      "command": "/path/to/deskmage",
      "args": ["mcp"]
    }
  }
}
```

### Zed

Add to Zed `settings.json` (`~/.config/zed/settings.json`):

```json
{
  "context_servers": {
    "deskmage": {
      "command": {
        "path": "/path/to/deskmage",
        "args": ["mcp"]
      }
    }
  }
}
```

### Cline, Roo Code & Any Other MCP Client

Any client speaking MCP stdio (`2026-07-28`, `2025-11-25`, `2025-06-18`, or `2025-03-26`) works out of the box:

- **Transport:** `stdio`
- **Command:** `/path/to/deskmage`
- **Args:** `["mcp"]` (or `["mcp", "--socket", "/custom/path/daemon.sock"]`)

---

## What Your Agent Gets Over MCP

`deskmage mcp` registers three focused, high-leverage tools:

| Tool | Purpose | Key Guarantees |
|---|---|---|
| `observe` | Returns a compact semantic snapshot of the frontmost app (and attached Chrome tab) with snapshot-bound refs like `s12:4`, roles, labels, values, and frames. | Secure/password/OTP/card field values are **never** returned. Each `observe` bumps the snapshot generation; stale refs from prior screens are refused rather than guessed. |
| `run_batch` | Executes **1–64 UI or Shadow Tool actions** in a single round trip with per-step progress notifications (`background`, `auto`, `drive`, `guide`, or `dry_run` modes). | Every step passes the Rust Risk Firewall before running. Cancelling the MCP call immediately aborts the active batch on the daemon. |
| `guide_highlight` | Draws a non-intrusive visual ring + optional label over a target element without clicking, typing, or mutating anything. | Strictly read-only guidance for human-in-the-loop walkthroughs. |

---

## Highlighted Guidelines for Reliable & Safe Agent Execution

Copy or adapt these guidelines into your agent's system prompt, `CLAUDE.md`, `AGENTS.md`, or `.cursorrules`:

> [!TIP]
> **The 6 Golden Rules for Driving `deskmage` Well:**
> 1. **Observe first, target by `ref` (`s<gen>:<idx>`), never guess coordinates.** Every `observe` returns fresh snapshot-bound tokens. If the UI changes, call `observe` again rather than reusing stale refs or clicking remembered screen points.
> 2. **Stream micro-batches, not single-click ping-pong.** Chain deterministic UI steps (`set_value` → `press` → `wait_for` / `expect`) into a single `run_batch` (1–64 actions). One batch takes ~13–28 ms instead of 600+ ms per LLM round trip.
> 3. **Use event-driven `wait_for` / `expect` — never blind sleeps.** Wait on `{"ax_changed": true}`, `{"title_contains": "..."}`, `{"element_exists": {"label": "..."}}`, or `{"frame_diff_pct": 1.5}` with bounded `timeout_ms`.
> 4. **Keep `mode: "background"` (the default) whenever possible.** Background mode uses native Accessibility (`AXPress` / `AXSetValue`) and Chrome DevTools without hijacking the user's mouse cursor. Double-clicks (`count: 2`) and right-clicks work there too. Where an app offers no other way (a drag, or files in GTK 4 apps), use `mode: "auto"`: it borrows the mouse for that step only. Escalate to `mode: "drive"` only for unlabeled canvases and custom toolkits.
> 5. **Use Shadow Tools for workspace files & data (`op: "tool"`).** When the daemon is started with `--workspace <dir>`, batch file edits (`replace_text`, `write_file`, `csv_query`, `json_query`, `rename_batch`, `undo`) execute 9× faster than GUI clicks, stay confined to the workspace, and support crash-safe atomic undo.
> 6. **Never attempt to work around a `Red` denial.** `Red` actions (sending messages/emails, deleting files, paying, running shell commands, typing into terminals or credential fields) wait for a physical human click on the review card. Never click that card with another tool. If the human declines, stop and ask the user how to proceed.

### Risk Firewall Tiers (Enforced in Rust, Never Trusted to Prompts)

| Tier | Examples | Behavior |
|---|---|---|
| **Green** | `observe`, `highlight`, `scroll`, read-only Shadow Tools (`read_file`, `list_dir`, `search`, `csv_query`) | Runs immediately without interruption. |
| **Yellow** | Ordinary buttons (`New Note`, `Next`), non-destructive text edits (`set_value`, `type`), workspace file writes (`write_file`, `replace_text`, with undo), `open_app`, non-privileged URLs | Runs automatically; when `--decider` is configured, a 1-pass decision model double-checks risky intent and can **only escalate** Yellow → Red (never downgrade). |
| **Red** | Destructive/external labels (`Send`, `Delete`, `Pay`, `Publish`, in 18 languages and including Unicode look-alikes like `Sénd`; a row called `Buy milk` in a to-do list, a calendar or a file manager is no purchase), going on in spite of a warning (`Run anyway`, `Keep dangerous file`), `Confirm` or `Next` on a payment page, taking away half of a text of several lines or a part of it that the snapshot leaves out, terminal commands with side effects/pipes/continuations, pasting into a terminal, credential/OTP/payment fields, `delete` / `shell` / outside-workspace tools | Blocks at the daemon's confirmation gate until a **physical human click** approves on screen. Agents have no `approve` tool or protocol message. |

> [!CAUTION]
> **Human Sovereignty Always Wins:**
> - **Move the physical mouse** while an agent has the pointer (`drive` mode, or a step in `auto` mode that needs it) → `deskmage` immediately yields and pauses.
> - **Press `Esc` twice (`Esc×2`)** → synchronous hardware kill switch aborts any running batch (including active `shell` subprocess trees and grounder calls) and releases every held key/modifier in `< 0.3 ms` (`p90` on Apple M4). Input stays fused until a human explicitly re-arms.

---

## Custom / Non-MCP Agents

### Option A: Raw Local Socket (`PROTOCOL.md` v1.2)

Connect directly to the user-private Unix domain socket (`$XDG_RUNTIME_DIR/deskmage/daemon.sock`, fallback `$TMPDIR/deskmage-<uid>/daemon.sock` or `/tmp/deskmage-<uid>/daemon.sock`) or Windows Named Pipe (`\\.\pipe\deskmage-<SID>`) and exchange UTF-8 newline-delimited JSON:

```json
{"v":1,"id":1,"type":"hello","client":"my-custom-agent","protocol":{"major":1,"minor":2}}
{"v":1,"id":2,"type":"observe"}
{"v":1,"id":3,"type":"run_batch","mode":"background","actions":[{"op":"press","target":{"ref":"s1:4","label":"New Note"}},{"op":"wait_for","any":[{"ax_changed":true}],"timeout_ms":1500}]}
```

See [PROTOCOL.md](../PROTOCOL.md) for every message type, error code, streaming event, and security limit (1 MiB max line, max 64 concurrent sessions, automatic abort on disconnect).

### Option B: CLI Subprocess Integration

Drive `deskmage` from any shell, Python, or Node agent without running a persistent MCP client:

```sh
# Classify an action through the deterministic Risk Firewall before running it
deskmage firewall '{"op":"key","combo":"Return"}' --app com.apple.Terminal --terminal-line 'rm -rf ~'

# Pipe a JSON action batch directly into the engine
echo '[{"op":"press","target":{"label":"New Note"}}]' | deskmage run --sim

# Run an end-to-end cascading task (Playbook → Streaming Planner → Done Gate → Budgeted Advisor).
# Without --planner, the local model from `deskmage models` plans it.
deskmage task "find my Q4 revenue deck note" --record --planner anthropic
```

### Option C: `SKILL.md` Progressive-Disclosure Skills

`deskmage` implements the open [Agent Skills (`SKILL.md`) specification](https://agentskills.io/specification) with strict containment (no symlinks escaping the skill directory, non-blocking regular-file checks, progressive loading so prompts stay compact). Place skill directories containing `SKILL.md` under your skills directory so `deskmage task` and voice sessions load instructions on demand.

---

## Troubleshooting

| Symptom | Fix |
|---|---|
| `the deskmage daemon is not running` | Start `deskmage daemon` (or `deskmage daemon --sim` for simulated testing) in another terminal, or launch `Deskmage.app` on macOS. |
| `observe` / `run_batch` returns `busy` | Another batch is currently executing on the daemon. `deskmage mcp` automatically queues sequential calls from the same client; if another client holds the daemon, wait or abort that batch first. |
| macOS Accessibility / Screen Recording / Input Monitoring denied | Run `deskmage doctor` to see exact missing grants. Remember macOS grants permissions to the app running `deskmage daemon` (your terminal or `Deskmage.app`), **not** to the MCP client calling `deskmage mcp`. |
| Browser pages not visible in `observe` | Launch Chrome with remote debugging enabled and start the daemon with `deskmage daemon --cdp auto` (deskmage never enables browser remote debugging automatically). |
| Keychain key not found after rebuilding `deskmage` | Re-store with `-T` pointing at the rebuilt binary: `security add-generic-password -U -s dev.deskmage.app -a gemini -T "/path/to/deskmage" -w`. |
