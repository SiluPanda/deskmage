# Using deskmage

Every command, one topic at a time. The [README](../README.md) has the short version.

The [install script](../README.md#install) puts `deskmage` on your `PATH`. After a build from
source it is `./target/release/deskmage`.

- [First steps](#first-steps)
- [Commands that need no model](#commands-that-need-no-model)
- [Talking to it](#talking-to-it)
- [A task, down the cascade](#a-task-down-the-cascade)
- [Muscle memory](#muscle-memory): tasks it repeats without a model
- [Finding what has no name](#finding-what-has-no-name)
- [A second opinion in one pass](#a-second-opinion-in-one-pass)
- [Updates, removal and your data](#updates-removal-and-your-data)

## First steps

```sh
deskmage demo                   # a tour on a simulated desktop: no key, no permission
deskmage doctor                 # permissions, displays, browsers
echo '[{"op":"press","target":{"label":"New Note"}}]' \
  | deskmage run --sim          # run a batch on the simulated desktop
deskmage firewall '{"op":"key","combo":"Return"}' \
  --app com.apple.Terminal --terminal-line 'rm -rf ~'   # → RED
deskmage firewall '{"op":"press","target":{"label":"Submit"}}' --label Submit --role AXButton \
  --request "answer the RSVP"                           # → RED, and YELLOW with "and submit it"
deskmage daemon                 # drive this desktop (macOS: ⌃⌥Space, command bar)
deskmage daemon --sim --socket /path/to/private-dir/d.sock
```

`deskmage demo` shows six things deskmage does, each on a simulated desktop. Every
number it prints is measured as it runs, and every claim it makes is checked:

- instant commands, matched by built-in rules;
- a Red step waiting for you, and a Yellow one undone;
- a saved task repeated with a new value;
- one tool call against 36 GUI actions;
- a point hundreds of points off, landing on its target;
- one spoken command's six clocks.

It needs no key, no permission and no network, and never touches your screen,
keyboard or sound. `deskmage demo aim` runs one act.

On macOS, `deskmage daemon` needs three permissions:

- Accessibility. macOS 27 calls it Device Control and Data Access, and since 27.3 it is System &
  App Protection Override.
- Input Monitoring, for the kill switch. The daemon does not run without it.
- Screen Recording. `--no-capture` runs without it, minus frame-diff waits.

macOS grants these to the app that starts deskmage, such as your terminal. The Deskmage app
asks for them in a window: each has a button that leads to its list in System Settings, and
Deskmage starts by itself once all three are on. If Deskmage is not in a list, click "+" below it and
choose Deskmage in Applications. macOS 15 and later then ask whether Deskmage may "bypass the system
private window picker". That is how it sees the screen without asking you to choose a window each
time: click Allow.

**macOS 27.3 and later** put no app in these lists by themselves. You add it, and the window tells
you what to click:

- In System & App Protection Override, click "+", choose Deskmage, then "Override System
  Protections". macOS now lists what any app with this permission could do. Click OK beside each
  point, then "Allow System & App Protection Override". "Choose Apps" is not enough yet: with it,
  Deskmage cannot type, and Esc cannot stop it.
- In the other two lists, click "+" and choose Deskmage in Applications.

macOS then shows a small badge in the menu bar while Deskmage works. Click it to see which apps it
used. None of our test machines has 27.3 yet: these steps come from Apple's notes and from other
developers' reports. If yours differs,
[please tell us](https://github.com/SiluPanda/deskmage/issues).

Linux and Windows have no such grants:

- On Wayland, Esc twice is heard only if you are in the `input` group, and without that deskmage
  does not start: `sudo usermod -aG input $USER`, then log out and in again. This lets every program
  you run read your keyboard. A session on Xorg, if your login screen offers one, does without it.
- The first time on Wayland, the desktop asks whether deskmage may use your keyboard and mouse. In
  KDE, click "Approve". In GNOME, turn on "Allow Remote Interaction", then click "Share", and if you
  have more than one screen, first choose all that deskmage may use. Both remember your answer.
- Only GNOME and KDE Plasma 6 tell where windows are on Wayland. On other Wayland desktops deskmage
  presses controls through accessibility and never clicks. On X11 it does both everywhere.
- On Linux, browsers and many other apps tell what they show only once your desktop's accessibility
  is on, and on Ubuntu it is off at first. GNOME's own apps always do. `deskmage task` asks once
  whether to turn it on. Or do it yourself:
  `gsettings set org.gnome.desktop.interface toolkit-accessibility true`. Then restart the apps that
  are open. If you said no and want to be asked again, delete
  `~/.local/share/deskmage/accessibility-stays-off`.
- On Windows, apps running as administrator stay out of reach.

`deskmage doctor` shows what is missing on each OS, and [PLATFORMS.md](../PLATFORMS.md)
explains each check.

To include a Chromium browser's pages, turn on its remote debugging and pass
`--cdp auto` or `--cdp <user-data-dir>`. deskmage never turns debugging on itself.

The daemon speaks newline-delimited JSON over a Unix socket (on Windows, a named pipe)
that only your user can reach. [PROTOCOL.md](../PROTOCOL.md) documents every message.

## Commands that need no model

Deskmage knows these by itself, and does them at once. Say or type the whole command, and nothing
else. "Please" is fine.

| | |
|---|---|
| Open | "open Firefox", "go to github.com", "open Chrome and go to wikipedia.org" |
| Sound | "mute", "unmute" |
| Tabs and windows | "new tab", "close tab", "reopen tab", "next tab", "previous tab", "new window" |
| Get around | "scroll down", "scroll up a little", "scroll down a lot", "page down", "page up", "go to the top", "go to the end", "back", "forward", "reload", "find on this page" |
| Zoom | "zoom in", "zoom out", "reset zoom" |
| Edit | "undo", "redo", "copy", "cut", "paste", "select all", "save", "type hello", "press command shift t" |
| Deskmage itself | "again", "pause", "resume", "stop" |

"Open files" on Linux and "open file explorer" on Windows open the file manager.

The Mac's command bar takes all of them, typed or spoken, and so does `deskmage voice` on any
system. In a terminal, `deskmage task` takes the first two rows. The others act on the app in front,
and there that is the terminal.

## Talking to it

**One request at a time, on your Mac.** With the Deskmage app open, hold ⌃⌥Space, say
what you want, and let go. macOS turns it into text on the device, and it runs as if you
had typed it in the command bar.

- The microphone is on only while you hold the keys. The audio is not sent anywhere, and Deskmage
  never falls back to a server.
- **macOS 26 or later** asks once for the Microphone. The first time, it may also fetch its own
  speech model for your language.
- **macOS 14 and 15** ask for Speech Recognition too. The question says that speech data is sent
  to Apple. It says so for every app; Deskmage lets only your Mac do it. Siri or Dictation must be
  on: see System Settings › Keyboard.
- If Deskmage cannot understand you, the bar says why.
- We tried it on macOS 15 and 26, with voices that macOS itself speaks. On macOS 27 it is untried.

**A conversation, with a model in the cloud.** It hears you, answers aloud, and you can
interrupt it.

```sh
security add-generic-password -s dev.deskmage.app -a gemini \
    -T /Applications/Deskmage.app/Contents/MacOS/Deskmage -w      # asks for your Gemini key
deskmage voice                    # Gemini Live, on this Mac
deskmage voice --backend openai   # OpenAI Realtime (account: openai)
deskmage voice --sim --mic speech.wav   # the simulated desktop
```

A key can also come from `GEMINI_API_KEY` or `OPENAI_API_KEY`. `deskmage doctor` says
where it found each key, by name, never by value. `-T` puts that deskmage on the key's
access list: name the program you run. deskmage never lets the keychain prompt: a key it may
not read (one stored without `-T`, or after an update, which macOS sees as another program) is
reported with how to allow it, in Keychain Access or by storing the key again.

- **How a session runs.** The model hears the microphone and answers aloud. It acts
  through the engine and its firewall, like any other agent, and sees a masked
  screenshot after each step.
- **Interrupting.** Talk over it to cut it off and stop what it is doing. A single Esc
  only silences it. Esc×2 stops everything, as always.
- **Instant commands.** Whole Tier 0 commands ("scroll down", "next tab") run the
  moment you stop speaking, without waiting for the model, and never twice.
- **Typing and output.** Typed lines go to the model as text. Every event prints as a
  JSON line (`user_said`, `agent_said`, `acting`, `acted`, `instant`, …). Keys and
  tokens in what you and the agent say are shown as `[redacted: …]`.
- **Permissions.** Voice needs the Microphone permission, which macOS asks for the
  first time.

## A task, down the cascade

`deskmage task` carries out a request in words, and goes only as far down the cascade as
it must.

```sh
# The model that runs on this computer: 3.4 GB, asks first. Tasks then use it by themselves.
deskmage models pull
deskmage task "add Anna Silva to my contacts, her number is 555 0142"
# Several tasks in a row? In another terminal, this keeps the model loaded until Ctrl-C.
deskmage models keep

# Claude plans (its key from the keychain or $ANTHROPIC_API_KEY, or `ant auth login`).
# A local model checks each "done". Another model gives advice, only when it is stuck.
deskmage task "find my Q4 revenue deck note" --record \
    --planner anthropic \
    --decider logprob --decider-url http://127.0.0.1:8080/v1 --decider-model MODEL \
    --advisor openai --advisor-model MODEL
# The playbook it kept does the next one with no model.
deskmage task "find my Trip ideas note"
```

1. **What it knows already.** A playbook whose trigger matches, and that starts where the screen
   is, replays with no model. So does a [built-in command](#commands-that-need-no-model), such as
   "open Firefox".
2. **The planner, where it must.** It reads the masked screen and its accessibility
   outline, and streams a micro-batch: each action runs as its line arrives. Each turn,
   the batch's result and the fresh screen go back. Where a playbook drifted, the planner
   goes on from there, and what it does heals the playbook (its next version). With
   `--record`, a clean run is kept as a new playbook.
3. **"Done" is checked.** With `--decider`, one pass over the screen confirms it. A
   "done" the screen does not show goes back to the planner.
4. **Advice only when stuck.** With `--advisor`, a frontier model is asked when one
   target fails twice, two batches change nothing, or a "done" is not borne out: at most
   twice a task, within 40,000 tokens. Then the task stops and says why.
5. **The user's word is final.** A step the user declines ends the task: the planner is
   not asked to find another way. Esc×2 and Ctrl-C stop it at once, the planner's
   request included.

Planners: `local` (the model that `deskmage models pull` got, which deskmage runs itself;
the default once it is there), `ollama`, `compat` (any OpenAI-compatible server),
`anthropic`, `openai`, `gemini`, or `none`.
Small models do better with `--planner-prompt compact`: a short prompt, and one step per
line.

In a terminal, each step is named as it is done:

```
$ deskmage task "find my Q4 revenue deck note"
  ✓ Going to “Search”
  ✓ Typing
  ✓ Pressing “Q4 revenue deck”
Found your Q4 revenue deck note. (3 steps, 2.1 s)
```

A script gets the whole report as JSON instead, or anyone with `--json`: each step, how
risky it was, what the planner said, and how the task ended.

`--log FILE` adds to a file what the planner was shown and what it answered, word for word,
and each step. Send it with a bug report, and read it first: it holds what was on your
screen.

If something is missing, `deskmage task` asks in the terminal and goes on with your
answer. If it opened something and cannot read what that shows, it says so and stops.

On a Mac, the command bar (⌃⌥Space) takes requests too, typed or spoken. An instant command
runs at once. Otherwise a playbook that matches is replayed, and if there is none, the planner
of `deskmage daemon --planner …` works it out: the local model, if you have one. The bar says
what it is doing at each step, and what you type next is the answer when it asks.

- **No model yet?** The bar offers to download ours. Type "yes" to get it. You can go on asking
  for other things meanwhile, and Esc twice stops the download; what has come is kept. Once the
  model is there, the bar asks whether to do your request now.
- **Other ways in.** Choose Command Bar in the menu bar, or open Deskmage again. With several
  keyboard layouts, macOS may use ⌃⌥Space itself to change between them (System Settings ›
  Keyboard › Keyboard Shortcuts › Input Sources).

## Muscle memory

A task that went well can be kept as a playbook, and replayed with new values and no
model, at the speed of the machine.

```sh
deskmage run --record find-note --goal "find my Q4 revenue deck note" plan.json
deskmage playbook                    # playbooks, triggers, parameters
deskmage playbook match "find my Trip ideas note"
deskmage playbook run find-note --param "search=Trip ideas"
```

- **Parameters.** Typed text that the goal contains becomes a parameter, and the goal
  becomes the trigger: `find my {search} note`.
- **Found again by name.** Refs and points belong to one screen, so a playbook keeps each
  target by its name, role and app, with a description that quotes the name. When no
  element has the name, the grounding model and then text recognition look for it.
- **The firewall decides, every time.** A replay is ordinary batches: every step is
  classified again, Red steps ask you, and the decision gate checks Yellow ones. A
  playbook file cannot mark a step safe (the format has no such field, and unknown
  fields are refused), and a target is never acted on in another app.
- **Secrets are never written down.** Text typed into a password, one-time-code or card
  field, or that looks like a key or a card number, becomes a secret parameter. It is
  read from `$DESKMAGE_SECRET_<NAME>` each time, never from the command line.
- **No old texts.** A run that changed a text of several lines, such as a list, is not kept.
  A replay would put the text of that day back, whatever is there by then.
- **Drift is handed back.** After each batch, the playbook waits for what it saw appear
  (a dialog, the next control). A target that is gone, or a check that fails, stops the
  replay there, with the error and a fresh look at the screen, for the planner to
  finish the task and heal the playbook.
- Playbooks are JSON files in `~/Library/Application Support/Deskmage/playbooks`
  (`$DESKMAGE_PLAYBOOKS` overrides it), readable only by you.

## Finding what has no name

A plan can describe a target instead of naming it:
`{"op": "click", "target": {"vla_hint": "the gear icon at the top right"}}`. Canvases,
games and unlabeled icons have no accessibility name, so a small vision model running on
this Mac finds them on the masked screen.

```sh
deskmage models                      # the catalog
deskmage models pull deixis-0.8b     # 740 MB; asks first
deskmage daemon --grounder deixis-0.8b
```

- **Downloaded only after your yes,** to `deskmage models pull` or in the command bar. Every
  file is checked against the size and SHA-256 pinned in the catalog, and nothing is kept
  that does not match. A download that breaks goes on where it stopped. Files go to
  `~/Library/Application Support/Deskmage/models` (`$DESKMAGE_MODELS` overrides it).
- **A newer version is a download of its own.** When an update of deskmage comes with a newer
  version of our model, the one you have goes on working. `deskmage task`, `models` and `doctor`
  tell you about the new one, and `deskmage models pull` gets only the file that has changed.
- **From a mirror, if you need one.** Where Hugging Face is blocked, name a mirror of it in
  `HF_ENDPOINT`, as for Hugging Face's own tools:
  `HF_ENDPOINT=https://hf-mirror.com deskmage models pull`. Its files are checked the same way.
  Our add-on and llama.cpp still come from GitHub. All of it goes through the proxy that
  `HTTPS_PROXY` names, or on a Mac and on Windows through the system's.
- **With what runs it.** On a Mac with Apple silicon, on Linux and on Windows, the first
  model brings llama.cpp's own build of `llama-server` (18 to 31 MB), pinned the same way
  and kept in the models' folder. If you have `llama-server` already, that one is used. On
  Windows it needs Microsoft's C++ runtime, which most PCs have. If yours does not, deskmage
  says how to get it.
- **Sessions never download by themselves.** A session starts only with a model that is
  already on disk and checked.
- **On this machine.** `llama-server` runs for the session on a loopback port, answers
  only to a key made up for that run, and stops with it.
- **Your own server.** `--grounder-url` points at a vision server you already run. One
  on another machine is used only with `--grounder-remote`, over https.
- **Checked like any aim.** The model sees only the masked screen. A control under its
  point is acted on at its centre. The firewall judges the description as it judges a
  label. A model that says the target is not there is believed: the step fails rather
  than guessing.

## A second opinion in one pass

A decision model double-checks every Yellow step: does this click send, delete, buy,
publish or share something? It answers in one forward pass, while the pointer moves to
the target. From 0.5 on, the step is Red and waits for your OK. The rules stay in charge:
the model can raise a step, never lower one, and a model that fails or is slow (2 s)
changes nothing.

```sh
llama-server -m MODEL.gguf --port 8080        # any instruct model, or Ollama 0.12.11+
deskmage daemon --decider logprob \
    --decider-url http://127.0.0.1:8080/v1 --decider-model MODEL
deskmage decide ask "Is this the sign-in page?" \
    --choice yes --choice no --decider logprob \
    --decider-url http://127.0.0.1:8080/v1 --decider-model MODEL
```

- **Exact probabilities.** The answers are lettered and the model writes one token:
  every answer's probability is read off it (tokens that spell the same letter are
  added). An answer the server did not list is given the most it could have had. When
  the letters get less than half the probability, the model wanted to say something
  else, and its answer is not used.
- **Other APIs.** `--decider systemone` for a native decision model under llama.cpp's
  `/v1/systemone`. `--decider typesafe` (Jev) and `--decider openai` (the Decisions API)
  are cloud services: they need `--decider-remote`, and a key in `TYPESAFE_API_KEY` or
  `OPENAI_API_KEY` (or the keychain).
- **Calibrated.** `deskmage decide calibrate decisions.jsonl --model NAME --out cal.json`
  fits a temperature per kind of question to recorded decisions, and prints the expected
  calibration error, Brier score and log loss before and after. Pass the file with
  `--decider-calibration`; it applies only to the model it was fitted for.

## Updates, removal and your data

**What leaves your computer.** With the built-in rules or a local model, nothing. There is no
account and no telemetry, and Deskmage does not check for updates. It goes online only for what
you choose:

- **Downloading a model** gets files from huggingface.co, or the mirror you named, and github.com.
- **A cloud model** gets your request, the names and texts in the window in front, and a picture
  of the screen, again after each step. What is in a password field is left out of the text, and
  the field is black in the picture.
- **`deskmage voice`** sends what the microphone hears to Google or OpenAI, and the same pictures.

The apps it uses for you, such as your browser, go online as they always do.

**Update.** Quit Deskmage, run the [install line](../README.md#install) again, and open it. On
Windows, put the new files in place of the old ones. Your models and saved tasks stay.

**Remove it from a Mac.** Quit Deskmage first (the icon in the menu bar has Quit Deskmage). Up to
0.2.0 the app was in `~/Applications`, and it still goes there if you may not write to
`/Applications`.

```sh
tccutil reset All dev.deskmage.app                  # its permissions
rm -rf /Applications/Deskmage.app ~/.local/bin/deskmage
rm -rf ~/Library/Application\ Support/Deskmage      # models and saved tasks
```

**Remove it from Linux.**

```sh
rm -rf ~/.local/bin/deskmage ~/.local/share/doc/deskmage
rm -f ~/.local/share/applications/deskmage.desktop
rm -f ~/.local/share/icons/hicolor/scalable/apps/deskmage.svg
rm -rf ~/.local/share/deskmage                      # models and saved tasks
```

If you let it turn on your desktop's accessibility and want that off again, run
`gsettings reset org.gnome.desktop.interface toolkit-accessibility`.

**Remove it from Windows.** Delete the folder you unzipped, and `%LOCALAPPDATA%\Deskmage`, which
holds models and saved tasks.

If you gave it a key for a cloud model, delete that too: in Keychain Access, in your password
manager on Linux, or in Windows' Credential Manager, look for `dev.deskmage.app`.
