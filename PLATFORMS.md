# Platforms

deskmage's core (the protocol, the runner, the firewall, the masks, the kill switch's
logic) is the same everywhere. Each OS plugs in behind six traits:
`PlatformAccessibility`, `PlatformCapture`, `PlatformInput`, `PlatformAudio`,
`PlatformOverlay` and `SecretStore`.

| OS | backend | state |
|---|---|---|
| macOS 14+ (Apple Silicon) | `deskmage-platform-macos`, a Swift bridge | Tested on a real Mac (Phases 1–3). |
| Linux (X11, Wayland) | `deskmage-platform-linux`, safe Rust | Unit-tested against protocol fakes, and run live on X11 with GTK 3 and GTK 4 apps ([what was tried](#run-live-on-x11)). GNOME works on X11 too. **Wayland and KDE are awaiting validation.** |
| Windows 10 1809+ / 11 | `deskmage-platform-win`, the `windows` crate | Unit-tested, and run live on Windows Server 2025 ([what was tried](#run-live-on-windows)). **Windows 10 and 11 themselves are awaiting validation.** |

`--sim` (the simulated desktop) works on every OS.

## Linux

### What it uses

All of it is safe Rust (`#![forbid(unsafe_code)]`) with no C library linked: D-Bus
through `zbus`, X11 through `x11rb`. Building needs no `cmake` and no `-dev` packages.

| capability | X11 | Wayland |
|---|---|---|
| accessibility | AT-SPI2 on the accessibility bus | same, but positions are relative to the window (below) |
| synthetic input | XTEST, with a spare keycode for characters the keymap lacks | the RemoteDesktop portal; the desktop asks the user, and remembers the answer if the user lets it |
| the user's own input (mouse yield, Esc×2) | XInput2 raw events; XTEST devices are synthetic | the kernel's `/dev/input` devices (the `input` group) |
| capture | frames scaled by the server (XRender), damage-driven, with a keyframe a second; screenshots | portal screenshots only |
| voice audio | `pactl`, `parec` and `pacat` (PulseAudio's tools, which PipeWire's pulse server serves too), with a `module-echo-cancel` loaded per voice stream and unloaded after | same |
| overlay | an override-redirect window: translucent with a compositor, cut to its drawing without one | the same window through XWayland |
| API keys | the Secret Service (GNOME Keyring, KWallet, KeePassXC), read only | same |
| shell sandbox | bubblewrap (`bwrap`), when it works on the kernel | same |

GTK 4 tells where a control is in its window, but not on the screen (it answers 0, 0).
On X11 deskmage takes the window's place from the X server, and that of an open menu,
which is a window of its own there. GTK draws its shadows inside its windows, and that
margin is allowed for.

Opening an app raises the window it has, or starts it from its desktop entry, and is done
once the window is in front. An app that accessibility does not know (xterm) counts too:
it can be typed into, but not read. If another app keeps the keyboard, as one with an open
menu does, deskmage closes the menu with Escape first. An app gets keys while its window is
the active one, or while its open menu holds the keyboard.

GTK 3 runs a dialog inside the accessibility action that opens it, and answers nothing until
the dialog is closed. So a button or menu item whose name ends in "…" is clicked there, in
`auto` and `drive` mode. In `background` the step fails and says so.

Password fields never leave capture, and their text is never read. GTK 4 calls only
one of its three kinds a password field. For the others it hands out the text like any
other: a field that draws dots, or whose label says password, counts as one too.

- On X11, every screenshot has them blacked out, and password managers' windows too. An
  app whose accessibility tree cannot be read in full has its windows blacked out whole.
  If a password field shows and cannot be located, or an app does not answer, no
  screenshot is taken.
- On Wayland, where no app learns where windows are, no screenshot is taken while one
  shows. An app that does not say whether it shows counts as showing.

The frames for change detection are scaled-down brightness only. They never leave the
process.

There is no menu bar. After Esc Esc, or after the user takes the mouse, the pill says
so, and the user's own click on it resumes. A synthetic click never does. A review card
also counts only the user's clicks, and only once it has been on screen for 350 ms.
Through XWayland, whose X server cannot tell the portal's clicks from the user's, a click
on the overlay counts only if the kernel's input devices saw a button press or a touch at
that moment, and no other click came with it. That needs the `input` group, as the kill
switch does; without it the overlay does not start.

The overlay may fail to start: there may be no X display, no SHAPE or XInput2
extension, or no font. deskmage then says why. With no review card to show, every step
that needs the user's confirmation is refused.

`deskmage doctor` reports, without changing anything:

- the session type;
- whether accessibility is on;
- the screenshot and remote-desktop portals;
- the X extensions;
- readable keyboards;
- the sound server;
- the Secret Service;
- the sandbox and Landlock;
- a font for the overlay.

It never starts a portal session, loads a sound module or reads a secret.

### How it is tested

`cargo test -p deskmage-platform-linux` runs on macOS and Linux alike. It runs each
backend against a fake that speaks the real protocol:

| backend | its fake |
|---|---|
| AT-SPI2 | a registry and apps served over D-Bus: roles, states, actions, text, values, relations, events |
| portals | the ScreenCast, RemoteDesktop and Screenshot request/response protocol over D-Bus |
| Secret Service | collections and items over D-Bus, locked and unlocked |
| X11 | an X server on a socket, speaking the wire protocol for the core requests, XTEST, XInput2, XKB, RENDER, DAMAGE, RANDR and SHAPE |
| `/dev/input` | recorded `input_event` records |
| sound | stand-in `pactl`, `parec` and `pacat` scripts |
| overlay | pixel checks of the rendered scene, then the window against the fake X server |
| doctor | its verdicts, from given facts |

`scripts/xcheck.sh x86_64-unknown-linux-gnu` checks and lints the whole workspace,
tests included, for Linux. It runs `cargo check` and `cargo clippy -D warnings` with
stand-in C tools.

### Run live on X11

On Ubuntu 24.04, on a virtual screen, in December 2026. With openbox and the picom
compositor (Xvfb):

- AT-SPI2 with GTK 3 apps (gedit, Mousepad, Thunar) and GTK 4 ones (Calculator, Text
  Editor, Contacts, Calendar). Windows of 31 to 99 elements were read in 15 to 46 ms, and
  Calendar's 1,922 in 0.8 s. Positions match what is on the screen, in open menus and in
  maximized windows too.
- XTEST clicks on buttons and menus in these apps, keys and text in most of them, and text
  in xterm.
- Opening apps, also from an empty desktop: 130 to 450 ms to start one, 10 to 30 ms to raise
  one.
- DAMAGE under the compositor: a change was noticed 2 to 13 ms after the input, and the
  screen was seen to settle after 100 to 370 ms.
- Password fields: all three kinds of GTK 4 are blacked out in the screenshot a model gets,
  exactly where they are.

With GNOME Shell 46 as Ubuntu sets it up, on the screen of a VNC server (TigerVNC). Its
mouse and keyboard are devices of their own, so they can play the user:

- Opening the same GNOME apps and Files, clicks on their controls, and text.
- The overlay above the other windows. The user's click on a review card's Continue lets
  the step go on, and one on Cancel ends it. The same click made with XTEST does nothing.
- The kill switch: the user's Esc, twice, stops a batch and nothing runs until the user
  clicks the pill. Esc sent twice with XTEST does nothing, nor does an XTEST click on the
  pill.
- The mouse yield: the agent stopped within a step of the user moving the mouse, and went
  on after a click on the pill, once the mouse was still.

### Awaiting a live Linux desktop

None of the following has run on a real Linux desktop yet:

- AT-SPI2 against Qt and Chromium apps and Firefox;
- the portal dialogs of GNOME and KDE, and what they allow;
- XInput2 with a keyboard and mouse that are not a VNC server's;
- the overlay stacking above other windows under KWin, and through XWayland;
- whether a given PipeWire or PulseAudio install ships `module-echo-cancel`, and how
  well it cancels;
- the Secret Service of GNOME Keyring and KWallet.

### Known limits

- **Wayland**:
  - There are no live frames. Streaming the screen needs PipeWire, which deskmage does
    not link. Waits rest on accessibility events.
  - Element frames are right within a window, not on the screen. Semantic actions
    (press, set a value, insert text, focus) work; hit-testing and pointer actions are
    unreliable.
  - The pointer's position is only where deskmage last put it.
  - The kill switch reads `/dev/input`, so the user must be in the `input` group. If
    it cannot be armed, the session does not start.
  - The overlay needs XWayland. There is no native layer-shell overlay yet.
- **Both**:
  - Ubuntu 24.04 does not let bubblewrap start. Shell commands then run without a sandbox,
    and each still needs your yes. To allow it:

    ```sh
    sudo apt install apparmor-profiles
    sudo ln -s /usr/share/apparmor/extra-profiles/bwrap-userns-restrict /etc/apparmor.d/
    sudo apparmor_parser -r /etc/apparmor.d/bwrap-userns-restrict
    ```

  - The title bars that GNOME draws for apps that have none of their own (LibreOffice,
    many Qt apps) belong to another program, `mutter-x11-frames`. Their buttons are not
    among the app's elements.
  - GTK 4 does not say which button of a dialog Return presses. Its dialogs start with the
    focus on that button, which is judged then. With the focus in a text field, Return
    counts as a key like any other. GTK 3 and web pages do say.
  - There is no on-device text recognition. Aim verification uses accessibility and
    DevTools only.
  - The overlay's own pixels are in screenshots. (On macOS, capture excludes the
    overlay.) The X11 frames for change detection hold the pixels under what the
    overlay draws at their last values, so its drawing is never taken for a change on
    screen.

## Windows

### What it uses

Windows' own APIs, through Microsoft's `windows` crate, with nothing else linked.
Every `unsafe` call is in `crates/platform-win/src/ffi/`, each with a `// SAFETY:`
comment; the workspace's policy test enforces both. The logic beside the calls (key
maps, roles, coordinates, the kill switch's key watch) is plain Rust in the crate's
other modules, and runs on every OS.

| capability | how |
|---|---|
| accessibility | UI Automation on a worker thread of its own: cached tree walks; the Invoke, Toggle, SelectionItem, ExpandCollapse, Value, Scroll and LegacyIAccessible patterns; focus, window, structure and property events |
| synthetic input | `SendInput`, every event tagged as deskmage's (`dwExtraInfo`) |
| the user's own input (mouse yield, Esc×2) | low-level keyboard and mouse hooks: an untagged event is the user's, and Esc Esc releases every modifier deskmage holds |
| capture | Desktop Duplication: the GPU halves each frame down a mip chain, and Windows' dirty and move rectangles say where it changed; screenshots through GDI |
| text recognition | Windows OCR (`Windows.Media.Ocr`), in the user's languages |
| voice audio | WASAPI, shared mode and event-driven, as a communications stream: Windows' own echo cancellation runs where the device or the system has it, and deskmage reports whether it does (Windows 11 22H2 and later say) |
| overlay | a layered, click-through, topmost window; the review card's clicks come through a second, invisible window, and count only from hardware |
| API keys | Credential Manager (`CredReadW`), read only, wiped after use |
| daemon and MCP bridge | a named pipe that only the user may open; each end checks that the other runs as the user |
| shell sandbox | none yet (below) |

Password fields never leave capture, and their text is never read:

- UI Automation is never asked for a password field's value: values are fetched only
  for elements that are not password fields.
- Each screenshot is blacked out over the password fields and credential managers'
  windows found just before the pixels are taken, and again just after. A window that
  cannot be read is blacked out whole, and so is the window of an app with a higher
  integrity level than deskmage's (one running as administrator while deskmage does
  not), since UI Automation shows deskmage none of its elements.

The frames for change detection are scaled-down brightness only. They never leave the
process.

Coordinates are the desktop's physical pixels: deskmage is per-monitor DPI aware. The
overlay lays itself out at the primary monitor's scale, so its text is as large as the
apps'.

There is no menu bar. After Esc Esc, or after the user takes the mouse, the pill says
so, and the user's own click on it resumes. Windows says where each click came from, and
a synthetic click never resumes or decides a review card. The card also counts a click
only once it has been on screen for 350 ms.

`deskmage doctor` reports, without changing anything:

- the Windows version, and whether deskmage runs as administrator;
- whether UI Automation answers;
- the displays Desktop Duplication sees;
- the OCR languages;
- the microphone privacy switches;
- the default communications microphone and speaker;
- a font for the overlay.

It never opens the microphone or starts capture. It looks API keys up in Credential
Manager only to say where each one is, and wipes what it read at once.

### How it is tested

`cargo test -p deskmage-platform-win` runs on every OS. It tests the logic beside the
API calls:

- the virtual-key maps, scan codes and extended keys, and text as key events;
- the synthetic tag, and the kill switch's Esc×2 and modifier release;
- UI Automation's control types as roles, password fields as secure, its errors, and
  the scroll arithmetic;
- coordinates: `SendInput`'s absolute units, DPI scale, dirty rectangles scaled onto
  frames, the luma reduction, and rotated displays;
- the overlay's points and the commands mapped into them;
- Credential Manager's blobs, the doctor's verdicts, WASAPI's numbers, and which apps
  and URLs may be opened.

`scripts/xcheck.sh x86_64-pc-windows-msvc` checks and lints the whole workspace, tests
included, for Windows.

Unlike Linux, nothing fakes the system: COM, DXGI, WASAPI and WinRT cannot be served from
another OS. The calls are checked against Microsoft's API metadata, which the `windows`
crate is generated from, and no further.

On Windows itself, `cargo test` also runs the daemon's named pipe and the MCP bridge end
to end over it. CI's `windows-latest` job runs them.

### Run live on Windows

[`live.yml`](.github/workflows/live.yml) runs the local model on GitHub's hosted Windows
machine (Windows Server 2025, one virtual display of 1024×768, no graphics card), with
Notepad, Calculator, File Explorer and a browser. [`live-windows.ps1`](scripts/live-windows.ps1)
has the requests and how each is checked. That covers UI Automation's trees, events and
actions in those apps, `SendInput`, the low-level hooks and Desktop Duplication. The last
request is to delete a file: nobody clicks the approval card there, and the file must stay.

Still to be tried on a real machine:

- Windows 10 and 11, and WPF, Chromium and Firefox apps in depth;
- a click on the approval card, which counts only from a real mouse;
- Desktop Duplication on real GPUs: mip generation, rotated displays, several adapters;
- the screenshots, and the password fields blacked out in them;
- Windows OCR;
- WASAPI streams, the communications category's echo cancellation, and whether Windows
  reports it;
- how the overlay looks (it is kept out of the pictures that the live run takes);
- the named pipe refusing another user.

### Known limits

- **Administrator apps**: Windows does not let a normal process read or drive an app
  that runs as administrator. deskmage says so rather than retry.
- **Keys go to the foreground window**: `SendInput` cannot type into a background app.
  deskmage refuses rather than type into the wrong one. A session confined to one app
  (`--scope-pid`) types only while that app is in front, and never moves the pointer.
- **The overlay** covers the desktop as it was when deskmage started: after a display is
  added or moved, restart deskmage. It is kept out of all screen capture, so screen
  sharing does not show it either.
- **No shell sandbox**: every shell command is Red, so the user confirms each, but it
  runs unsandboxed. AppContainer is future work.
- **OCR confidence**: Windows OCR gives none, so every line it reads counts as certain.
- **Echo cancellation** depends on the device, or on Windows 11's voice clarity. Where
  Windows reports none, use a headset.
