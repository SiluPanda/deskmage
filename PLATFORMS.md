# Platforms

opendive's core (the protocol, the runner, the firewall, the masks, the kill switch's
logic) is the same everywhere. Each OS plugs in behind six traits:
`PlatformAccessibility`, `PlatformCapture`, `PlatformInput`, `PlatformAudio`,
`PlatformOverlay` and `SecretStore`.

| OS | backend | state |
|---|---|---|
| macOS 14+ (Apple Silicon) | `opendive-platform-macos`, a Swift bridge | Tested on a real Mac (Phases 1–3). |
| Linux (X11, Wayland) | `opendive-platform-linux`, safe Rust | Cross-compiled and unit-tested against protocol fakes. **Awaiting validation on a live Linux desktop.** |
| Windows 10/11 | `opendive-platform-win` | Not yet: every capability reports `Unsupported`, and `daemon`, `run`, `task` and `voice` need `--sim`. |

`--sim` (the simulated desktop) works on every OS.

## Linux

### What it uses

All of it is safe Rust (`#![forbid(unsafe_code)]`) with no C library linked: D-Bus
through `zbus`, X11 through `x11rb`. Building needs no `cmake` and no `-dev` packages.

| capability | X11 | Wayland |
|---|---|---|
| accessibility | AT-SPI2 on the accessibility bus | same, but positions are relative to the window (below) |
| synthetic input | XTEST, with a spare keycode for characters the keymap lacks | the RemoteDesktop portal; the desktop asks the user once a session |
| the user's own input (mouse yield, Esc×2) | XInput2 raw events; XTEST devices are synthetic | the kernel's `/dev/input` devices (the `input` group) |
| capture | frames scaled by the server (XRender), damage-driven, with a keyframe a second; screenshots | portal screenshots only |
| voice audio | `pactl`, `parec` and `pacat` (PulseAudio's tools, which PipeWire's pulse server serves too), with a `module-echo-cancel` loaded per voice stream and unloaded after | same |
| overlay | an override-redirect window: translucent with a compositor, cut to its drawing without one | the same window through XWayland |
| API keys | the Secret Service (GNOME Keyring, KWallet, KeePassXC), read only | same |
| shell sandbox | bubblewrap (`bwrap`), when it works on the kernel | same |

Password fields never leave capture, and their text is never read:

- On X11, every screenshot has them blacked out, and password managers' windows too. If
  a password field shows and cannot be located, no screenshot is taken.
- On Wayland, where no app learns where windows are, no screenshot is taken while one
  shows.

The frames for change detection are scaled-down brightness only. They never leave the
process.

There is no menu bar. After Esc Esc, or after the user takes the mouse, the pill says
so, and the user's own click on it resumes. A synthetic click never does. A review card
also counts only the user's clicks, and only once it has been on screen for 350 ms.

The overlay may fail to start: there may be no X display, no SHAPE or XInput2
extension, or no font. opendive then says why. With no review card to show, every step
that needs the user's confirmation is refused.

`opendive doctor` reports, without changing anything:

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

`cargo test -p opendive-platform-linux` runs on macOS and Linux alike. It runs each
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

### Awaiting a live Linux desktop

None of the following has run on a real Linux desktop yet:

- AT-SPI2 against real GTK, Qt and Chromium apps, including how fast their trees and
  events come;
- the portal dialogs of GNOME and KDE, and what they allow;
- XTEST and XInput2 on Xorg;
- whether DAMAGE reports changes under a compositing window manager;
- the overlay stacking above other windows, on Xorg and through XWayland (GNOME Shell,
  KWin);
- whether a given PipeWire or PulseAudio install ships `module-echo-cancel`, and how
  well it cancels;
- the Secret Service of GNOME Keyring and KWallet.

### Known limits

- **Wayland**:
  - There are no live frames. Streaming the screen needs PipeWire, which opendive does
    not link. Waits rest on accessibility events.
  - Element frames are right within a window, not on the screen. Semantic actions
    (press, set a value, insert text, focus) work; hit-testing and pointer actions are
    unreliable.
  - The pointer's position is only where opendive last put it.
  - The kill switch reads `/dev/input`, so the user must be in the `input` group. If
    it cannot be armed, the session does not start.
  - The overlay needs XWayland. There is no native layer-shell overlay yet.
- **Both**:
  - There is no on-device text recognition. Aim verification uses accessibility and
    DevTools only.
  - The overlay's own pixels are in frames and screenshots. (On macOS, capture excludes
    the overlay.)
