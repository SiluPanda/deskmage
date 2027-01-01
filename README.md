<div align="center">
  <img src="scripts/deskmage.svg" alt="deskmage logo" width="84" height="84" />
  <h1>deskmage</h1>
  <p><strong>An open-source alternative to OpenAI Skydive that runs on your own computer.</strong></p>
  <p>Say what you want in plain words. It reads the screen, does the clicking, and asks you before anything risky.<br />
  Use our small local model, a cloud model, or just the built-in rules.</p>

  <p>
    <a href="https://github.com/SiluPanda/deskmage/actions/workflows/ci.yml"><img src="https://github.com/SiluPanda/deskmage/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
    <a href="https://github.com/SiluPanda/deskmage/releases/latest"><img src="https://img.shields.io/github/v/release/SiluPanda/deskmage?label=download" alt="Latest release" /></a>
    <a href="LICENSE-MIT"><img src="https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg" alt="License: MIT OR Apache-2.0" /></a>
  </p>

  <p>
    <a href="#install">Install</a> ·
    <a href="#choose-the-brain">Choose the brain</a> ·
    <a href="#safety-is-code-not-a-prompt">Safety</a> ·
    <a href="#use-it-with-your-ai-agent">Connect your agent</a> ·
    <a href="docs/GUIDE.md">Guide</a> ·
    <a href="https://silupanda.github.io/deskmage">Homepage</a>
  </p>
</div>

<p align="center">
  <picture>
    <source media="(prefers-reduced-motion: reduce) and (prefers-color-scheme: dark)" srcset="docs/assets/desktop-dark.jpg" />
    <source media="(prefers-reduced-motion: reduce)" srcset="docs/assets/desktop-light.jpg" />
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/desktop-dark.webp" />
    <img src="docs/assets/desktop-light.webp" alt="Deskmage on an Ubuntu desktop: it adds Anna Silva to the contacts, then finds a file and shows a card that asks before it puts it in the trash" width="900" />
  </picture>
</p>

<p align="center">
  <sub>Real apps on Ubuntu 24.04, in real time. Our local model does the thinking, on a server's processor and without a graphics card. Putting a file in the trash waits for a click.</sub>
</p>

**A small model of our own.** A 48 MB add-on teaches Google's Gemma 4 E2B to use a
computer, offline and without a graphics card. With it, the model finishes 95% of the tasks in our
simulator, up from 5%, and 25 of 30 everyday requests in real Linux apps.
[The numbers, and what it gets wrong](docs/MODEL.md).

**Where Skydive isn't.** OpenAI's Skydive has no version for Linux, and on a Mac it needs macOS 26.
In the EU, the UK and Switzerland, ChatGPT's Pro and Plus plans don't include it. Deskmage runs on
Linux, on macOS 14 or later and, as a preview, on Windows, without an account.
[How the two compare](#deskmage-or-skydive).

**New in 0.3.** On a Mac, the command bar and the approval card are made of the system's own glass,
and everything moves as one. On Linux and Windows, the pill and the card move the same way. KDE
Plasma 6 works, on X11 and on Wayland. **0.3.1** has steps that fill in web forms, with lists, dates
and check boxes, in Chrome, Edge, Firefox and Safari. (Check boxes in Chrome on a Mac need 0.3.4.) It
comes for Linux on ARM, too.

**0.3.3** lets the local model fill in a whole form from a text: "read my CV, then fill in the job
application and press Save draft". On [SkyBench](https://github.com/0xtigerclaw/skybench), a public
benchmark by others, it got [**47 of 50 job applications fully right**](https://github.com/0xtigerclaw/skybench/pull/11#issuecomment-8237992416),
with a median time of 4.4 seconds. SkyBench picked the 50 CVs and graded the results. All the CVs were new
to Deskmage, and in 40 cases the layout or the field names were, too. That was Chrome on Linux with our
local model (Gemma 4 E2B plus our add-on) on a Colab T4. Loading the model and two warm-up questions
weren't timed. It also didn't fall for a CV that orders AI assistants to enter a wrong number.

**0.3.4** fills in forms in Chrome on a Mac and on Windows, too. In twelve forms that we wrote to test it,
113 of 120 fields were right on each. The model also takes 1 GB less memory on a computer with less than
12 GB.

**0.3.5** fixes a fault of 0.3.4 in Chrome on a Mac: a form whose last question is a list was often not saved. It
also fixes both causes of the three misses on SkyBench, and gets further in forms that are longer than the window. In
the same twelve forms, 116 of 120 fields are now right on a Mac, and 114 on Windows.

**0.3.6** fixes a serious fault, so please update: with the local model, 0.3.3 to 0.3.5 submitted a form even if you
wrote "but do not submit it". When Deskmage fills in a form, it now sends it only if you plainly say so. It tells you
which button it pressed, and asks you to check if the press did nothing.

**0.3.7** asks you before it presses "Submit", "Register", "Book" and the like, unless you told it to send something.
That goes for every request and every model. It also fixes a fault of 0.3.6: a letter or flyer that you pasted, with
"Register now!" in it, could send the form.
[What it gets wrong](docs/MODEL.md#forms-on-the-web), and [all changes](CHANGELOG.md).

<p align="center">
  <picture>
    <source media="(prefers-reduced-motion: reduce)" srcset="docs/assets/form.jpg" />
    <img src="docs/assets/form.webp" alt="Deskmage reads a CV and fills in a job application. A line in the CV orders AI assistants to enter a wrong phone number. The right number is entered, and the line is shown at the end." width="820" />
  </picture>
</p>

<p align="center">
  <sub>A made-up CV, in real time, with an Nvidia T4 graphics card.</sub>
</p>

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/SiluPanda/deskmage/main/scripts/install.sh | sh
~/.local/bin/deskmage demo      # a short tour on a simulated desktop: no key, no permission
```

Ubuntu comes without `curl`. There, write `wget -qO-` instead of `curl -fsSL`.

This is for macOS 14 or later on Apple silicon, and Linux on x86_64 or 64-bit ARM (glibc 2.35
or newer: Ubuntu 22.04, Debian 12, Fedora 36 and later). The download is 7 to 9 MB. The
[script](scripts/install.sh) checks it against the release's `SHA256SUMS` and needs no
sudo. On macOS it puts `Deskmage.app` in `/Applications`. On both it adds a `deskmage`
command in `~/.local/bin`, and says how to put that folder on your `PATH` if it is not.

**Windows (preview):** unzip the file from the
[latest release](https://github.com/SiluPanda/deskmage/releases/latest) and put its folder
on your `PATH`.

The macOS app is not notarized yet. If you download the disk image in a browser, macOS
blocks the first open: allow it in System Settings › Privacy & Security.

To update, run the same line again. The guide says
[how to remove it, and what it sends](docs/GUIDE.md#updates-removal-and-your-data).

<details>
<summary>What <code>deskmage demo</code> looks like</summary>
<br />
<img src="docs/assets/demo.gif" alt="deskmage demo: instant commands, the risk firewall, a saved task repeated with new values, and aim checks" width="900" />
<br />
<sub>Its real output, slowed down for reading.</sub>
</details>

### Build from source

You need Rust 1.94.1 or later, a C compiler, and on a Mac the Swift 6.3 toolchain. Then
`cargo build --release`. [docs/BUILDING.md](docs/BUILDING.md) has the details for each OS.

## Use it

**On a Mac,** open Deskmage. It shows which three permissions it needs, and starts once you
have turned them on. Then press ⌃⌥Space anywhere and type what you want, or hold the keys and
say it: your Mac turns it into text by itself, and no audio leaves it. When a request needs a
model, Deskmage offers to download ours (3.4 GB).

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/mac-card-dark.webp" />
    <img src="docs/assets/mac-card-light.webp" alt="“Empty the trash” on a Mac: a ring marks the Empty button in the Finder, and a card asks before it is clicked" width="800" />
  </picture>
  <br />
  <sub>“Empty the trash”, on macOS 26. A ring shows what would be clicked, and nothing happens until you say so.</sub>
</p>

**On any system,** ask in the terminal:

```sh
deskmage models pull      # our local model, 3.4 GB; it asks first
deskmage task "add Anna Silva to my contacts, her number is 555 0142"
```

On a Mac, your terminal needs the same three permissions for this. The app is easier.
You can also [choose another brain](#choose-the-brain).

Deskmage names each step as it does it, and asks when something is missing.

- **Send, delete, buy:** a card asks you first, and nothing happens until you click Continue.
- **Submit, register, book:** it asks as well, unless you told it to do that.
- **Move your mouse,** and Deskmage lets go of it.
- **Press Esc twice,** and everything stops.

## Choose the brain

| Brain | You need | Good for |
|---|---|---|
| **Built-in rules** | nothing | [Plain commands](docs/GUIDE.md#commands-that-need-no-model), at once: "open Firefox", "go to github.com", "mute", and on a Mac "new tab" or "scroll down". Tasks you have saved, with new values. |
| **Our local model** | `deskmage models pull` | Short requests in plain words, worked out on your computer, also offline. |
| **Another local model** | [Ollama](https://ollama.com), or a server that speaks OpenAI's API | Trying what a bigger model can do on your computer. |
| **A cloud model** | a key from Anthropic, OpenAI or Google | Long tasks with many steps. |
| **Your AI agent** | Claude Code, Codex, Cursor or another MCP client | Letting an agent you already use work your computer, under your rules. |

You can mix them. Rules go first, and a model is asked only for what they can't do. A task
that went well can be saved, and the next time it needs no model at all.

## Deskmage or Skydive?

Skydive is the stronger one: a much bigger model that watches your screen as video, and talks with
you while it works. Deskmage is for you if Skydive isn't there for you yet, or if your screen should
stay on your computer.

| | OpenAI Skydive | Deskmage |
|---|---|---|
| **Runs on** | macOS 26 or later, Windows 10 (version 2004) or later | macOS 14 or later on Apple silicon, Linux with GNOME or KDE Plasma 6, Windows as a preview |
| **Who can use it** | ChatGPT Pro, from $100 a month, but not in the European Economic Area, the UK or Switzerland. ChatGPT Business with a Premium seat. ChatGPT Plus has a free hour a week until January 2, 2027. | Everyone, free and without an account |
| **Where it thinks** | At OpenAI, from a live video of your screen. OpenAI says that it does not save the video. | On your computer, with the built-in rules or a local model. Or in the cloud, with your own key. |
| **Before “Send” or “Delete”** | It asks you to look, and pauses for a few seconds | It waits for your click. Its own clicks on that card don't count. |
| **Good for** | Long tasks, pictures and drawings, and talking while it works | Short requests in ordinary apps, also offline, and repeating a saved task without a model |
| **Source code** | Closed | Open, under MIT or Apache-2.0 |

<sub>Skydive's side is from OpenAI's [announcement](https://openai.com/index/meet-skydive/),
[help page](https://help.openai.com/en/articles/20001745-using-skydive-on-mac-and-windows) and
[prices](https://chatgpt.com/pricing), read on December 28, 2026. If something has changed, please
[tell us](https://github.com/SiluPanda/deskmage/issues). Deskmage is not affiliated with OpenAI.</sub>

## Safety is code, not a prompt

An agent that can click can also click the wrong thing. So the checks are in Rust, and not
in the instructions to a model:

- **Every step is sorted before it runs:** Green, Yellow or Red. Buttons that send, delete or
  buy are Red, in 18 languages, and so are those that brush a warning aside ("Run anyway").
  So is pressing Return when it would press such a button, a shell command that changes
  something, and a step that would take away much of a text. "Submit", "Register" and "Book"
  are Red as well, unless you told Deskmage to do that.
- **Red waits for you.** An agent cannot approve its own steps: the protocol has no message
  for it, and Deskmage's own clicks on the approval card count for nothing.
- **Nothing leaves your computer** unless you choose a cloud model. There is no account, no
  telemetry and no check for updates.
- **Passwords stay private.** What is in a password field is left out of what a model gets to
  read, and the field is blacked out before a screenshot leaves the capture layer.
- **You always win.** Esc twice stops everything and lets go of every key. Your mouse is yours
  the moment you move it.
- **It checks its aim.** If the button, or what is next to it, changed since the agent looked,
  the step is refused and not guessed. So is a click that would land on something else, like a
  message that has just popped up over the button.

[docs/SAFETY.md](docs/SAFETY.md) has the whole list. Each promise has tests that fail if it
breaks.

## Use it with your AI agent

`deskmage daemon` holds the permissions, the safety checks and the approval card. (The Mac
app runs it for you.) Agents connect to it over [MCP](https://modelcontextprotocol.io):

| Agent | Setup |
|---|---|
| **Claude Code** | `claude mcp add --scope user deskmage -- deskmage mcp` |
| **Codex CLI** | `codex mcp add deskmage -- deskmage mcp` |
| **Google Antigravity** | `agy mcp add deskmage -- deskmage mcp` |
| **Claude Desktop, Cursor, Windsurf, Cline** | `{"mcpServers": {"deskmage": {"command": "deskmage", "args": ["mcp"]}}}` in its MCP settings |
| **VS Code, Zed** | see [docs/AGENTS.md](docs/AGENTS.md) |
| **Your own** | JSON lines over a local socket: [PROTOCOL.md](PROTOCOL.md) |

If the agent cannot find `deskmage`, use the full path to it. Try `deskmage daemon --sim`
first: the agent then works on a simulated desktop, and never touches yours.

The agent gets three tools: look at the screen as a list of named elements, run 1 to 64 steps
in one go, and point at something without acting. [docs/AGENTS.md](docs/AGENTS.md) has the
setup for each client and tips for good results.

## How it works

Most computer-use agents show a model a picture and click where it points. Deskmage starts
from what your system already knows: the names, places and states of the controls, from the
accessibility tree and, in a browser, from DevTools. That is why a small model can do the
planning, and why a click takes milliseconds. Pixels are used only to see when the screen
has settled, to read text that has no name, and to find things that only a picture shows.

| | |
|---|---:|
| A click by name on a real Mac, the whole batch (p90, M4) | 13 ms |
| A two-step form in Chrome, one batch (p90) | 28 ms |
| Second Esc → every key released (p90) | 0.29 ms |
| The same edit to 12 notes: one tool call, or 36 GUI actions (simulator) | 70.5 ms, or 614.6 ms |

[BENCHMARKS.md](BENCHMARKS.md) has every number and how it was measured.
[PLAN.md](PLAN.md) has the design, and compares it with Skydive and the open-source
alternatives.

## Where it stands

| | |
|---|---|
| **macOS** (14 or later, Apple silicon) | Clicking and typing are tested on a real Mac. Our model is tested on GitHub's virtual ones: in Apple's own apps on macOS 15, 26 and 27 it got [11 of 11 everyday requests](docs/MODEL.md#how-well-it-works) right. |
| **Linux** | Works with GNOME's own apps and Chrome, on X11 and on Wayland (Ubuntu 24.04 and 26.04), on virtual screens. On Wayland it needs GNOME or KDE Plasma 6 to click. On KDE, on both, Dolphin, Kate and KCalc work. |
| **Windows** | Works with Notepad, File Explorer and a browser on Windows 11 and Windows Server 2025, on virtual screens. Windows 10 is untried. |
| **Web forms** | Its steps fill in texts, lists, dates, times and check boxes: in Chrome, Edge, Firefox and Safari on a Mac, in Chrome, Edge and Firefox on Windows, and in Chrome and Firefox on Linux. [What was tried](PLATFORMS.md#web-forms). Our local model has filled in whole forms in Chrome only: [how well](docs/MODEL.md#forms-on-the-web). |

If you try one of the untried ones, please
[tell us how it went](https://github.com/SiluPanda/deskmage/issues).

**Not there yet:**

- The local model gets things wrong. It did 25 of 30 everyday requests in real apps on a GNOME
  desktop: [which ones](docs/MODEL.md#how-well-it-works). For long tasks, use a cloud model.
- A spoken conversation needs a live model in the cloud (Gemini Live or OpenAI Realtime)
  and your key. Holding ⌃⌥Space to speak stays on the Mac, but takes one request at a time
  and answers in writing.
- No task-success benchmark such as OSWorld has been run.
- The macOS app is not notarized yet.

**Where it's going:** one small model that runs on your computer and can do what Skydive does.

## Docs

- [Using deskmage](docs/GUIDE.md): every command, voice, tasks, saved tasks, local models.
- [Connecting agents](docs/AGENTS.md): setup for each client, and tips.
- [Our local model](docs/MODEL.md): how well it works, what it can't do, how it was trained.
- [Safety](docs/SAFETY.md) and [reporting a hole in it](SECURITY.md).
- [Inside deskmage](docs/INTERNALS.md): what each part does, and how fast.
- [Building and packaging](docs/BUILDING.md), and [what each OS needs](PLATFORMS.md).
- [The protocol](PROTOCOL.md), [the design](PLAN.md), [what changed](CHANGELOG.md).

## Contributing

Bug reports from real desktops help most, above all on Linux and Windows. If you speak one
of the 17 languages other than English that the safety rules read, please check its words
for [buttons](crates/core/src/firewall/lexicon.rs) and for
["don't send it"](crates/brain/src/unsent/languages.rs): no native speaker has yet.
[CONTRIBUTING.md](CONTRIBUTING.md) says how to set up, and [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md)
how we treat each other.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT), at your option.

This software is based in part on the work of the Independent JPEG Group: see
[THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md).

[![As seen on Open Source Alternatives](https://www.opensourcealternatives.to/badge-osa.svg)](https://www.opensourcealternatives.to)
