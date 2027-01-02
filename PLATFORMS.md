# Platforms

deskmage's core (the protocol, the runner, the firewall, the masks, the kill switch's
logic) is the same everywhere. Each OS plugs in behind six traits:
`PlatformAccessibility`, `PlatformCapture`, `PlatformInput`, `PlatformAudio`,
`PlatformOverlay` and `SecretStore`.

| OS | backend | state |
|---|---|---|
| macOS 14+ (Apple Silicon) | `deskmage-platform-macos`, a Swift bridge | Tested on a real Mac (Phases 1–3). |
| Linux (X11, Wayland) | `deskmage-platform-linux`, safe Rust | Unit-tested against protocol fakes, and run live under GNOME [on X11](#run-live-on-x11) and [on Wayland](#run-live-on-wayland), with GTK 3, GTK 4 and Qt 6 apps and Chrome, and under [KDE Plasma 6 on both](#run-live-on-kde). |
| Windows 10 1809+ / 11 | `deskmage-platform-win`, the `windows` crate | Unit-tested, and run live on Windows 11 and Windows Server 2025 ([what was tried](#run-live-on-windows)). **Windows 10 is awaiting validation.** |

`--sim` (the simulated desktop) works on every OS.

## Web forms

`set_value` fills in the fields of a web page, each with what a person would say: `on` for
a box, the name of an entry for a list, `2027-01-31` for a date
([all of them](PROTOCOL.md#actions)). It goes through accessibility, so the browser needs
no DevTools and no extension.

This was tried in December 2026 on GitHub's virtual machines, by steps alone, without a
model. Three made-up pages said afterwards what they held, and what they had heard of. Each
field was set to one value and then to another:

- **A usual form:** texts, a number, drop-down lists (one with 38 entries, and one that the
  page draws itself), a date, a time, radio buttons and check boxes, in the modes `auto`,
  `background` and `drive`.
- **Rarer fields:** sliders, a month, a week, a date with its time, a list in groups, a field
  with suggestions, a switch, rich text, and a field that writes a phone number in its own way.
- **What many sites write in:** Quill, TipTap, Lexical, Draft.js, Slate, Trix and
  CodeMirror 6, and two boxes that send with Return, as chats do.

| | Chrome | Edge | Firefox | Safari |
|---|---|---|---|---|
| macOS 15 | works² | works² | works | works |
| macOS 26 | untried¹ | untried¹ | works | works |
| Windows Server 2025 | works | works | works | |
| Ubuntu 24.04, X11 | works | untried³ | works | |

¹ macOS's own service for icons hung on these machines, and both browsers with it.
² Both were started with a setting that has them tell all about a page. Without it, `set_value` could
not set check boxes and radio buttons before 0.3.4. Since then it does so in Chrome, as tried on
macOS 26 with the forms for [our local model](docs/MODEL.md#forms-on-the-web). Edge is untried without it.
³ It opened no window there.

Dates and times were also set in browsers that speak other languages: Korean, Chinese,
Arabic, German and Japanese on all three systems (but for Firefox in Japanese on a Mac), and
more on some of them.

What does not work:

- **A colour**, and **a list that takes several entries**. The step fails, and says what to
  press instead.
- **Several lines at once** in rich text, and in any text field of Chrome on Linux. The step
  fails and says to `type` them: Return may send the first line, so nobody presses it unasked.
  It does work in Safari (but for Draft.js), and in the chats and mail that deskmage knows,
  where a new line is Shift+Return.
- **In `background` mode**, a field whose page hears only of what is typed: all text fields of
  Chrome on Linux, the rich text of Chrome, Edge and Electron apps everywhere, that of Firefox
  on Linux, and on a Mac Firefox's boxes for a number and a text in Draft.js in Safari that is
  to take the place of another. The step fails.
- **A list that the page draws itself** may fail if it opens below what is in view. Scroll to
  it first.
- **Firefox** tells the paragraphs of rich text without the line breaks between them on
  Windows and on a Mac. On a Mac, it has no name for a date that stands inside its label.

Choosing a file to upload has not been tried.

## Linux

### What it uses

All of it is safe Rust (`#![forbid(unsafe_code)]`) with no C library linked: D-Bus
through `zbus`, X11 through `x11rb`. Building needs no `cmake` and no `-dev` packages.

| capability | X11 | Wayland |
|---|---|---|
| accessibility | AT-SPI2 on the accessibility bus | same; positions come from GNOME's shell or KDE's KWin (below) |
| synthetic input | XTEST: the keys of the layout in use, and spare ones for what it lacks | the RemoteDesktop portal; the desktop asks the user, and remembers the answer if the user lets it |
| the user's own input (mouse yield, Esc×2) | XInput2 raw events; XTEST devices are synthetic | the kernel's `/dev/input` devices (the `input` group) |
| capture | frames scaled by the server (XRender), damage-driven, with a keyframe a second; screenshots | portal screenshots only |
| voice audio | `pactl`, `parec` and `pacat` (PulseAudio's tools, which PipeWire's pulse server serves too), with a `module-echo-cancel` loaded per voice stream and unloaded after | same |
| muting the sound | `pactl`, or PipeWire's own `wpctl`: Ubuntu's desktop comes without PulseAudio's tools | same |
| overlay | an override-redirect window: translucent with a compositor, cut to its drawing without one | the same window through XWayland |
| API keys | the Secret Service (GNOME Keyring, KWallet, KeePassXC), read only | same |
| shell sandbox | bubblewrap (`bwrap`), when it works on the kernel | same |

GTK 4 tells where a control is in its window, but not on the screen (it answers 0, 0).
On X11 deskmage takes the window's place from the X server, and that of an open menu,
which is a window of its own there. GTK draws its shadows inside its windows, and that
margin is allowed for.

On Wayland no app knows where its window is. GNOME's shell does: it is an app on the
accessibility bus too, and its tree has every window where it is drawn, shadow included.
deskmage finds the window in front there by its size and by a table of the shadows that
toolkits draw. If nothing in the table fits, or another window lies on top, the place counts as
unknown.

KDE's KWin knows it as well, and runs small scripts for any app that the user has started. deskmage
gives it one that tells the windows, their places and what lies on top of what, one that says when
that changes, one that brings a window to the front, and one that tells where the pointer is. They
only read, apart from the third, and are taken out again when deskmage ends.

On any other Wayland desktop every place is unknown. Where a place is unknown, nothing is clicked: a
control is still pressed through accessibility, and a step that needs the mouse fails and says why.

On a screen scaled to 150% or 200%, apps count positions in different units: GTK 3, Qt and
Chrome's own buttons in points, a page in Chrome in pixels. deskmage works out which from the
window's size, on X11 and on Wayland.

KDE's portal moves the pointer only by a distance, unless the screen is shared as well. deskmage
does not ask for the screen: it asks KWin where the pointer is, moves it the rest of the way, and
asks again before it clicks. The wheel turns by pixels there, 15 for a click of it, up to Plasma 6.8.


Opening an app raises the window it has, or starts it from its desktop entry, and is done
once the window is in front. An app that accessibility does not know (xterm) counts too:
it can be typed into, but not read. If another app keeps the keyboard, as one with an open
menu does, deskmage closes the menu with Escape first. An app gets keys while its window is
the active one, or while its open menu holds the keyboard.

On Wayland an app cannot come to the front by itself. GNOME leaves its window behind the others and
shows "… is ready", unless the user has just asked for that app. So deskmage tells GNOME that they
have, through XWayland, as launchers on X11 do (a startup notification), and the app shows the name
of that message. If the user presses a key or a button in the meantime, theirs counts.

An app that D-Bus can start is called over D-Bus, and deskmage waits for its answer. `gio launch` does
not wait, since GLib 2.85.2 (Ubuntu 25.10 and 26.04). Such an app then starts and shows no window.

A web page opens in the browser in front, also when that is not the default one.

**When the desktop's accessibility is off,** as Ubuntu has it at first, GTK apps still tell what they
show. Browsers, Electron and Qt apps do not, and on Wayland nothing else says that they are in
front. deskmage can open them, and pages in them, but not read them: a page then goes to the browser
that deskmage opened last, or to the default one. `deskmage task` offers once to turn accessibility on
(`org.a11y.Status`). GNOME keeps that as `toolkit-accessibility`. Firefox notices at once, Chrome
when it starts anew.

On X11 a letter is typed as you would type it: with the key that has it in the layout in use, and
with Shift or AltGr held if it wants that. Caps Lock is allowed for. A letter without a key is put
on a keycode that has nothing on it. An app looks up what is on a key only when it comes to that
press, so the letter stays there until the app has read it: deskmage asks the window whether it is
alive (`_NET_WM_PING`, as window managers do), which toolkits answer after the keys before it. A
window that does not know the question gets 100 ms. The keycodes are emptied when the batch ends;
those of an app that hangs keep their letters until it has read them, or until deskmage runs the
next time. If all of them are lent and the app does not answer within five seconds, typing stops
with an error. Esc Esc does not have to wait for that.

On Wayland GNOME looks for the key itself, in the layout in use, and drops a letter that is not
there. So text goes into fields through accessibility in every mode. Where only keys work, as in
Chrome and in terminals, deskmage reads the layouts from XWayland first, and refuses a text with a
letter that none of them has. KDE types any letter since Plasma 6.6, also one that no layout has.
A shortcut whose letter one of your layouts lacks (Ctrl+C with a
Russian one) goes out as the key itself, as you would press it. With Shift as well, GTK 4 apps do
not find it while that layout is in use, for you neither.

A click on Wayland keeps the button down for 80 ms. GNOME 46 to 48 can overlook a press that is
over before they draw their next frame. They refuse the menu that the app opens for it, and Files,
for one, then opened no menu any more until it was closed.

GNOME lets an app open a menu only in answer to a key or a click. And it forgets a key as soon as
the keyboard goes elsewhere: up to GNOME 49 that is each time a menu opens or closes, too. Menus and
lists that deskmage opened through accessibility then did not come up until you clicked or typed in
the app, and those of Qt 6 apps never did before. So deskmage first sends the app in front a key
that means nothing (the kernel's code for unknown ones), and presses 50 ms later.

GTK 3 runs a dialog inside the accessibility action that opens it, and answers nothing until
the dialog is closed. So a button or menu item whose name ends in "…" is clicked there, in
`auto` and `drive` mode. In `background` the step fails and says so.

Some apps read a field only when the focus leaves it. GNOME's Calendar does so with a date, and
GTK 3 and Qt apps can. So once a field was filled in, the button that is pressed next gets the
focus first. In GTK 4 nobody but the user's keys and mouse can move the focus: there the button is
clicked, in `auto` and `drive` mode.

Text for a web page goes into Firefox through accessibility. Firefox says at once that it has
changed a text, and does it a moment later: deskmage waits until it shows, as Firefox would lose
what it is asked for in between. In Firefox, the words of a page are no objects of their own: they
are the text of the paragraph that they stand in, and deskmage puts those of its links where they
belong. Chrome and Electron apps do not take text that way, so it is typed there, in `auto` and
`drive` mode. A page moves the focus a moment after it is asked to. The keys wait for that: sooner,
they would go into the field that had it before.

Where a page listens for a click further out than at its button, Firefox lists no action for the
button, and presses it all the same if asked for the first one. So deskmage asks for that there, and
takes the mouse only if Firefox says no.

Password fields never leave capture, and their text is never read. GTK 4 calls only
one of its three kinds a password field. For the others it hands out the text like any
other: a field that draws dots, or whose label says password, counts as one too.

- On X11, every screenshot has them blacked out, and password managers' windows too. An
  app whose accessibility tree cannot be read in full has its windows blacked out whole.
  If a password field shows and cannot be located, or an app does not answer, no
  screenshot is taken.
- On Wayland no screenshot is taken while one shows. An app that does not say whether it
  shows counts as showing.

The frames for change detection are scaled-down brightness only. They never leave the
process.

There is no menu bar. After Esc Esc, or after the user takes the mouse, the pill says
so, and the user's own click on it resumes. A synthetic click never does. (Esc Esc ends
`deskmage task` and `deskmage run`: there is nothing to resume then.) A review card
also counts only the user's clicks, and only once it has been on screen for 350 ms.
Through XWayland, whose X server cannot tell the portal's clicks from the user's, a click
on the overlay counts only if the kernel's input devices saw a button press or a touch at
that moment, and no other click came with it. That needs the `input` group, as the kill
switch does; without it the overlay does not start.

Without a compositor, only the agent's cursor moves: a window that is cut to its drawing
cannot fade. If the desktop tells its X programs that the user wants no animations
(XSETTINGS, `Gtk/EnableAnimations`), nothing moves.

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

### Run live on Wayland

In December 2026, with GNOME 46 as Ubuntu 24.04 has it, in a virtual PC (QEMU) with a
keyboard and a mouse of its own, which play the user:

- GNOME's question about remote control comes the first time. If you let it remember your
  answer, it does not come again, not even after a restart.
- 30 everyday requests to the small local model, typed into a terminal window: 24 went right.
  [docs/MODEL.md](docs/MODEL.md) lists the same 30 on X11.
- Esc, twice, on the PC's own keyboard stops a batch. A step is approved, and another refused, with
  the PC's own mouse on the review card.
- With a message of the desktop over a button, the click is refused. Once it is gone, it lands.
- A file dragged into a folder, a menu opened with the right button, and dialogs of GTK 4 apps.

With GNOME 46 as Ubuntu 24.04 has it, and GNOME 50 as Ubuntu 26.04 has it, on virtual screens:

- 30 everyday requests to the small local model: 27 went right on 24.04 and 25 on 26.04. Two of the
  others waited for a click on the approval card, which nobody could give there. And 21 for events on a
  day, and at a time, that a person would name: 21 and 21 ([docs/MODEL.md](docs/MODEL.md)).
- Nine of GNOME's own apps opened by name, and four of them once more from behind the others.
  Each was in front afterwards. (Up to 0.2.0, most of them opened without a window on 26.04.)
- Firefox and Chrome by name, and web pages in both: with the browser closed, behind another
  window and in front, and with the desktop's accessibility on and off.
- The question whether to turn accessibility on, answered with yes, no, Enter and Ctrl-C.
- "Mute" and "unmute" without PulseAudio's tools, and on 26.04 the installer without `curl`: Ubuntu's
  desktop comes with neither.

On the same two, places were compared with what the apps themselves draw, or with what a page felt
when it was clicked:

- 336 controls in eight of GNOME 46's own apps, and 147 in five of GNOME 50's: a click in the
  middle would hit each of them. Menus, and maximized and tiled windows, were tried too.
- The same in four of these apps with the screen scaled to 150% and 200%.
- Chrome 159: 34 of 34 clicks on a test page, at 100%, 150% and 200%, and on two screens of which
  one is scaled. Its own buttons, the find bar, menus and split view.
- GTK 3 (gedit), with its pop-overs and right-click menus.
- A small Qt 6 app. Qt 5 apps such as Ubuntu's KCalc do not show themselves to
  accessibility there.
- Double-clicks, right-clicks, drag-and-drop, and scrolling by most of a page.

In January 2027, 20 public web pages in Chrome 159 and in Firefox 162, each scrolled down by one to
three screens: what 0.3.7 sees of them against what Deskmage sees now. It asks the browser for all
that shows in the page, in one question, and reads that. Nothing that 0.3.7 saw was missing. There was
more on 4 of the pages in Chrome and on 10 in Firefox. Of an article of Wikipedia, 0.3.7 saw nothing in
either. A look took 0.26 s in Chrome, where 0.3.7 took 0.25 s, and 0.2 s in Firefox, where it took
0.16 s.

### Run live on KDE

On Ubuntu 26.04 with KDE Plasma 6.6, on virtual screens, everyday requests to the small local model,
in Dolphin (25.12), Kate and KCalc: a folder shown, a new folder, a new name for a file, a file moved,
one put in the trash (the approval card comes first, and points at the file), a file opened, a sum, and a
line added to a file and saved.

- On Wayland, in a virtual PC (QEMU) with a keyboard and a mouse of its own, which play the user:
  eight of eight, and three of three with the screen scaled to 150%.
- On Wayland, on another machine: seven of seven, without the trash. Nobody could click the card there.
- On X11, on two machines, 15 of 16. The one that went wrong, and one on each of the Wayland machines
  before, was the Downloads folder: the model only selected it, and said that it was open. deskmage
  now opens such a folder where the model presses it. That is what the numbers for Wayland are with.
- KDE asks about remote control the first time on Wayland, and not again, not even after a restart.
- Esc, twice, on the PC's own keyboard stops a task.
- KDE asks once about screenshots too, if a cloud model is to see the screen. The picture arrives.
- Letters that no layout there has, typed as keys on Wayland: Russian, Japanese, an emoji.
- GTK apps on KDE's Wayland (GNOME's Text Editor and Mousepad): menus, a dialog, a click into the text.

KDE's apps needed four things that GNOME's do not. They leave open menus, and Dolphin's field for a
new name, out of what they list, so deskmage remembers those as the apps announce them. A menu item
that is pressed through accessibility does its work and leaves the menu open, so it is clicked. A
double-click without any time between its events mostly does nothing in Dolphin, so a button stays
down for 15 ms. And KCalc loses a digit that comes twice within 100 ms, so the second one waits.

The overlay and its card lie above other windows under KWin, on X11 and on Wayland.

### Awaiting a live Linux desktop

None of the following has run on a real Linux desktop yet:

- Firefox beyond [web forms](#web-forms), and large Qt apps other than KDE's own;
- KDE's Wayland with more than one screen;
- XInput2 with a keyboard and mouse that are not a VNC server's;
- whether a given PipeWire or PulseAudio install ships `module-echo-cancel`, and how
  well it cancels;
- the Secret Service of GNOME Keyring and KWallet.

### Known limits

- **Wayland**:
  - There are no live frames. Streaming the screen needs PipeWire, which deskmage does
    not link. Waits rest on accessibility events.
  - Outside GNOME and KDE Plasma 6 nothing tells where a window is, so nothing is clicked there.
    Controls are pressed, filled in and focused through accessibility.
  - Under GNOME, only the window in front has a place, and its open menus. These have none:
    submenus of GTK 3 apps, a menu opened from a GTK 3 menu bar, Chrome's list of suggestions
    under the address bar, windows of Qt 6.8 and later that fill half of the screen, and any
    toolkit whose shadow is not in the table. They are pressed, not clicked.
  - If the screens change while deskmage runs (another scale, another screen), it stops using
    the mouse until it is started again.
  - Under GNOME, the pointer's position is only where deskmage last put it.
  - Nothing tells which of several keyboard layouts is in use. Where only keys work, a letter that
    only another one has is lost.
  - The kill switch reads `/dev/input`, so the user must be in the `input` group. If
    it cannot be armed, the session does not start.
  - The overlay needs XWayland. There is no native layer-shell overlay yet.
- **Both**:
  - Ubuntu 24.04 does not let bubblewrap start. (26.04 comes with the rule that lets it.) Shell
    commands then run without a sandbox, and each still needs your yes. To allow it:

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
  - In `background` mode, a GTK 4 app that reads a field only when the focus leaves it keeps what
    was there before: a new event in GNOME's Calendar lands on today's date. `deskmage task` works
    in `auto` mode, where it lands on the right one.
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
| synthetic input | `SendInput`, every event tagged as deskmage's (`dwExtraInfo`). Text for Windows 11's Notepad is put in by its text box itself (`EM_REPLACESEL`), and the keys of a shortcut stay down for 50 ms there: that box looks later than others at which keys it got |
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

An app is opened by the name that the Start menu has for it: its shortcut, or, for one from
the Store, the shell's folder of all apps. Calculator, Settings and others made for the Store
have no window of their own. A process of Windows' (`ApplicationFrameHost.exe`) has all of
those, and shows the app inside. deskmage looks for the app in there: that is the one whose
rules count, and the only one whose window is read. Keys still go to the process that has the
window.

Coordinates are the desktop's physical pixels: deskmage is per-monitor DPI aware. The
overlay lays itself out at the primary monitor's scale, so its text is as large as the
apps'.

With "Animation effects" off in Windows' settings, nothing on the overlay moves.

There is no menu bar. After Esc Esc, or after the user takes the mouse, the pill says
so, and the user's own click on it resumes, as on Linux. Windows says where each click
came from, and a synthetic click never resumes or decides a review card. The card also
counts a click only once it has been on screen for 350 ms.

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

The same requests ran on GitHub's Windows 11 machine (version 24H2, on an ARM processor, which
translates deskmage's x86_64 code), but for the sum, as there is no calculator on it.

In Chrome and Edge, on Windows Server 2025, clicks of the real pointer were compared with what a
test page felt: 74 of 76 landed in the middle of their button, over DevTools and through UI
Automation, with the window where it opened, moved and maximized, the page scrolled, and
everything drawn 1.5 times as large. The two others were not made, because the button had just
been scrolled into view and was not in the first look at the page.

Still to be tried on a real machine:

- Windows 10, WPF apps, and Firefox beyond [web forms](#web-forms);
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
- **Terminals** can be typed into, but not read yet, neither Windows Terminal nor the older
  console window. So Return always asks there: nobody knows which line it would run.
- **Web pages** open in the default browser, not in the one in front.
- **OCR confidence**: Windows OCR gives none, so every line it reads counts as certain.
- **Echo cancellation** depends on the device, or on Windows 11's voice clarity. Where
  Windows reports none, use a headset.
