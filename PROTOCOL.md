# deskmage daemon protocol, v1.2

The daemon is controlled over a local socket by an agent: a planner, an MCP bridge, a
script. The agent observes the screen as a snapshot of elements, then sends micro-batches
of actions. The daemon resolves each target against live state, classifies it with the
risk firewall, and executes it. It streams a report for every step, then returns one
result.

The reference implementation is `crates/core/src/protocol.rs` and
`crates/core/src/runner.rs`. If this document and the code disagree, the code is right
and this document has a bug.

## Transport

- **A Unix domain socket.** The default path is `$XDG_RUNTIME_DIR/deskmage/daemon.sock`,
  falling back to `$TMPDIR/deskmage-<uid>/daemon.sock` and then
  `/tmp/deskmage-<uid>/daemon.sock` (a variable that is empty or not an absolute
  path is skipped). Override it with `--socket`.
- **One daemon per socket.** The daemon holds a lock on `<socket>.lock` while it
  runs; a second daemon for the same socket is refused.
- **Access is limited to your own user account**:
  - the socket's directory must be mode `0700`, owned by your user, and not a symlink;
  - the socket itself is mode `0600`;
  - every connection's peer uid is checked, and connections from other users are
    refused.
- **Messages are JSON Lines.** Each message is one UTF-8 JSON object followed by `\n`.
- **A line may be at most 1 MiB** (1,048,576 bytes). A longer line gets a
  `line_too_long` error and the daemon closes the connection.
- **Disconnecting aborts.** If the client disconnects while its batch is running, that
  batch is aborted.
- **At most 64 sessions at once.** A further connection waits, unanswered, until one
  of them ends; then its `hello` gets its `welcome`.

Try it without touching the real desktop. This starts a daemon backed by a simulated
notes app:

```sh
deskmage daemon --sim --socket /path/to/private-dir/d.sock
```

## Envelope

Every message carries the envelope version `v` and a request `id`:

```json
{"v": 1, "id": 7, "type": "observe"}
```

- **`v` is the envelope's major version**, currently `1`. A different value gets
  `unsupported_version` and the daemon closes the connection.
- **`id` is any unsigned 64-bit integer the client chooses.** Every server message
  repeats the `id` of the request it belongs to; that includes each `event` and the
  final `batch_result` of a `run_batch`. A message without a numeric `id` is answered
  with an error that has no `id`.
- **Client messages are strict.** Unknown fields, unknown `type`s and unknown ops are
  rejected with `bad_request`. Client mistakes fail loudly; they are never guessed at.

## Handshake

The first message must be `hello`. Anything else gets `hello_required`, and the
connection stays open so the client can retry.

```json
→ {"v":1,"id":2,"type":"hello","client":"my-agent","protocol":{"major":1,"minor":2}}
← {"v":1,"id":2,"type":"welcome","server":"deskmage","version":"0.1.0","protocol":{"major":1,"minor":2},"session":1}
```

- **Majors must match.** Otherwise the reply is `unsupported_version` and the daemon
  closes the connection.
- **The session runs at the lower of the two minor versions.**
- **`client`** is a free-form name, at most 128 characters; anything longer is cut.
- **A second `hello`** gets `already_greeted`.

## Requests

| `type` | reply |
|---|---|
| `ping` | `pong` |
| `observe` | `snapshot`, or the error `observe_failed`, or `busy` while a batch runs |
| `run_batch` | zero or more `event`s, then exactly one `batch_result` |
| `abort` | no reply of its own: the running batch's `batch_result` (status `aborted`) is the acknowledgement. If no batch is running, the reply is `no_batch_running`. |

There is deliberately **no `approve` message**:

- A Red-tier action asks a human, through the daemon's own confirmation gate: on a
  Mac, a review card on screen that deskmage's own clicks cannot answer (a click carrying
  its synthetic-event tag is ignored).
- The client sees `confirm_pending` and `confirm_resolved` events but cannot answer
  them.
- So an agent can never approve its own dangerous actions.
- `deskmage daemon --sim` has no human in the loop, so it denies every confirmation.

### `observe` → `snapshot`

```json
← {"v":1,"id":3,"type":"snapshot","snapshot":{"gen":1,"apps":[["sim",{"bundle_id":"dev.deskmage.fixture.notes","name":"Notes Fixture","pid":4242,"window_title":"Notes — Groceries"}]],"elements":[{"ref":"s1:0","source":"sim","role":"window","label":"Notes","frame":{"x":100.0,"y":100.0,"w":800.0,"h":600.0},"enabled":true}, …]},"text":"…"}
```

- **`gen`** is the snapshot generation. It increases monotonically.
- **`apps`** lists, for each source (`ax`, `cdp`, `sim`), the app the elements came from.
- **`elements`** each have the following fields:
  - `ref`: the element token `s<gen>:<idx>`
  - `source`
  - `role`
  - `label`
  - `value` (optional), at most 20,000 characters: a longer one has its first 16,000, a "…"
    and its last 4,000
  - `frame`, in global screen points
  - `enabled`
  - `focused` (optional)
  - `selected` (optional, since 1.2): the row, file or tab that is chosen among others
  - `secure` (optional)
  - `parent` (optional, an index into `elements`)
- **Secure fields carry no `value`.** Password and other secure text fields have it
  stripped when the snapshot is built. This is enforced in code; it does not depend on
  the client behaving.
- **`text`** is the same snapshot as compact text, one element per line. It is meant
  for a model's context. A long value is cut there, and it says so: `"…" … 900 more
  characters`. Of a text of several lines the first and the last 1,000 characters are there.

**Element tokens are bound to their snapshot.** The daemon checks `s<gen>:<idx>` against
live state before acting, and rejects it if:

- **`stale_ref`**: a newer snapshot has been taken;
- **`invalidated_ref`**: the UI changed since. Before saying so the daemon takes a fresh
  look (without a new generation), and the ref stays good if every element with a name is
  still the same one in the same place and no window, dialog or menu came up. So a tooltip
  or a "clear" button that appears between two steps does not end a batch. A ref into a
  page that was left is never good again;
- **`shifted` or `label_mismatch`**: the element moved or changed.

Text that was filled in since the snapshot (`set_value`, `type`) may push things aside. After
it, places may be other ones too, as long as every element with a name is still the same one
and all are in the same order. What was at the bottom may be out of sight then.

A step that follows another in the same batch may also go on where the screen is not what it
was: if the change did not touch what the step is about. Its element, and every one with a name
beside it, must be the same ones in the same place and in the same parts of the window, and
nothing may have come up. So pressing a day in a calendar and then "Add Event" is one batch,
although the list of the day's events changes in between. This is not so for a step that a
person must approve, nor for one that uses the element of the step before it again: these
end the batch with `invalidated_ref`. A calculator's keys are what they say, whatever changes
beside them, and may come twice in a row.

The first step of a batch may go on, too, where the screen changed of its own accord since it was
observed. Either its element and all beside it are what they were, as above: a clock somewhere else
does not stop it. Or a web page went on loading, or showed a banner, and pushed it aside: then the
element may be anywhere, if all that has a name in that page is still the same one, and in the same
order as far as it is in sight. This is not so for a step that a person must approve, nor for the
element that the last step of any batch used: what that did may show only now.

A field, a box to tick or a list may be made anew, or move, when the steps of the batch before it
fill in something else. Its ref then stays good if it is the only one of its role and name, before
and now, in the same part of the page and under the same heading. Another object in its place must
also be within 150 points of it, between the same two controls. This is not so once a step of the
batch did more than fill something in, such as press a button or Return.

An element that is out of sight by then is scrolled into view before the pointer goes to it. Where
its app does not do that, the step fails with `out_of_sight`. If it moves on just before the click,
the step is judged anew, or fails with `shifted`.

A control whose name is there more than once, such as the "Delete" of each row, is held
to what stands beside it, too: if a list has used its row for something else since, the
step fails with `shifted`, and an approval for the one row does not count for the other.

It never clicks remembered coordinates. Each `observe` starts a new generation, so
while a batch runs (this session's or another's) `observe` is refused with `busy`: a
new generation would make the refs the batch is acting on stale. A batch observes
for itself with its `observe` action, and when it fails or diverges.

### `run_batch`

```json
→ {"v":1,"id":4,"type":"run_batch","batch":{"mode":"background","actions":[
    {"op":"focus_or_click","target":{"ref":"s1:2","label":"Search"}},
    {"op":"type","text":"Q4 revenue deck","clear_first":true},
    {"op":"wait_for","any":[{"ax_changed":true},{"frame_diff_pct":1.5}],"timeout_ms":1500}]}}
← {"v":1,"id":4,"type":"event","event":"step","index":0,"op":"focus_or_click","tier":"green","reason":"focus: text field","outcome":"done","elapsed_us":5479}
← {"v":1,"id":4,"type":"event","event":"step","index":1,"op":"type","tier":"yellow","reason":"typing: 15 chars","outcome":"done","elapsed_us":11523}
← {"v":1,"id":4,"type":"event","event":"step","index":2,"op":"wait_for","tier":"green","outcome":"done","elapsed_us":17}
← {"v":1,"id":4,"type":"batch_result","result":{"id":"b1","status":"completed","steps":[…],"generation":1}}
```

These transcripts were captured from `deskmage daemon --sim`; elapsed times will vary.

**Concurrency**

- **Within a session:** one batch at a time. A second `run_batch` while one is running
  gets `busy`.
- **Across sessions:** the desktop runs one batch at a time. A batch submitted while
  another session's batch is running comes back `rejected` with reason
  `another batch is running`.

**Kill switch.** After a human stops the agent with Esc×2, every batch is `rejected`
until a human re-arms the daemon.

#### Batch

| field | type | |
|---|---|---|
| `id` | string, optional | echoed in the result; generated as `b1`, `b2`, … if absent |
| `mode` | `background` (default), `auto`, `drive`, `guide`, `dry_run` | see below |
| `actions` | array, 1–64 | |

| mode | meaning |
|---|---|
| `background` | Semantic actions first (AXPress / AXSetValue / CDP). What offers none gets a click that only its own app receives (macOS). Never moves the user's pointer or steals focus. |
| `auto` | Since 1.2. As `background`, step by step, and as `drive` only for the steps that an app offers no other way for: a drag, a press on a control that takes only clicks, as files do in GTK 4, or the press of a button once a field was filled in, where the app reads a field when the focus leaves it and nothing but a click moves the focus (GTK 4 again). Such a step waits until the user's own mouse has been still for a moment. |
| `drive` | Full foreground control with the companion pointer. |
| `guide` | Overlay annotations only. Input actions are rejected. |
| `dry_run` | Resolve and classify every step, dispatch nothing. Steps report `would_run`. |

#### Targets

```json
{"ref": "s12:4", "label": "Search", "role": "text_field", "point": {"norm": {"x": 500, "y": 80}}, "vla_hint": "top search bar"}
```

- **Locators are tried in order:** `ref`, then `label` (plus `role`) in the current
  snapshot, then `vla_hint`, then `point`.
- **`ax` is accepted as an alias for `ref`.**
- **With a `ref`, `label` is an assertion.** The element's live label must match it,
  or the step fails with `label_mismatch`.
- **A label that matches several elements** fails with `ambiguous`; target one by ref
  instead.
- **What the step before opens** can be named in the same batch, before it is there. If a label
  matches nothing, or several elements, right after an input, deskmage waits until the apps have
  taken that input in (1.2 s at most) and looks once more.
- **A command in a closed menu** (macOS): where a `press` or click has a `label` that nothing
  on the screen has, the commands in the menus of the app in front are looked through for
  one with that whole name. It is pressed without opening the menu, in every mode. Nothing
  else can be done with it: it has no place on the screen. During `deskmage task` the
  commands that share a word with the task are listed at the end of a snapshot, with an
  empty `frame`.
- **`point`** is one of:
  - `{"norm": {"x", "y"}}`: 0–1000 in each axis, relative to the primary display;
  - `{"global": {"x", "y"}}`: global screen points.
- **`vla_hint`** describes the target in words (`"the gear icon at the top right"`), for
  controls with no name to find them by: canvases, games, unlabeled icons. The daemon's
  grounding model (`--grounder`) looks for it on the masked screen. It is used when the
  target has no `ref`, or its `label` matches nothing. See "Described targets" below.
- **`app`** (since 1.1) is an assertion: the app the target must be in, by name or bundle
  id (`"Keynote"`, `"com.apple.Keynote"`). A target found in another app is not acted
  on: the step fails with `label_mismatch`. Playbooks use it, so a replay never acts in
  the wrong app.

#### Actions

| `op` | fields (optional in *italics*) |
|---|---|
| `click` | `target`, *`button`* (`left`, `right`, `middle`), *`count`* (default 1), *`modifiers`*. In `background`, a left click presses the element or selects the row, `count: 2` opens it as a double-click does, and `right` shows its context menu. Other clicks need `auto` or `drive`, as does an element that offers none of this. In a file manager, `count: 2` is done once what it opens is in front, or after 5 seconds |
| `focus_or_click` | `target` |
| `press` | `target`: semantic activation (AXPress / DOM click), no pointer movement. In `auto` and `drive`, an element that cannot be pressed is clicked instead, and the step report says `click`. A row in a list is selected |
| `focus` | `target` |
| `set_value` | `target`, `value`. A slider takes a number or a share of its range (`"40"`, `"50%"`); one that takes neither is moved with the arrow keys. A field for a number gets only the number of a text that has exactly one (`"6 years"` enters 6). A check box or a radio button takes `on` or `off` (or `1` and `0`), and is pressed if it is the other way. A list takes the name of one of its entries: it is opened, the entry is pressed, also one further down, and the list is closed. If it has no such entry, the error (`not_found`) names up to 40 that it has. An entry that would ask a person first is not chosen unless they said yes to the step. A date takes `2027-01-31`, a month `2027-01`, a week `2027-W03`, a time `14:30`, and a date with its time `2027-01-31 14:30`, however the app shows them and in whatever language: each part is typed into its field. So it is if the field of one part gets all of it. A field that says it took the text, and shows its old one or nothing, fails the step. A colour, and a list that takes several entries, cannot be set: the error says what to do instead. A field whose page hears only of what is typed is typed over in `auto` and `drive`, and fails in `background`. Those are the rich text boxes of Chrome, Edge and Electron apps on every system, all text fields of theirs on Linux, the rich text boxes of Firefox, on Linux for any text and elsewhere for one of several lines, and in Safari those made with Draft.js, once there is a text in them. There `value` may have several lines only in the pages of chats that deskmage knows (see `type`). Elsewhere Return may send the first of them, so the step fails: `type` them. In a text of several lines this is Red if half of its words would go, or a part that `text` in the snapshot leaves out |
| `type` | `text`, *`clear_first`*, *`target`* (default: the focused element). In `drive` it is typed with keys, otherwise it goes into the field through accessibility where the app offers that. On Wayland it does so in `drive` too: keys type there only what the keyboard layout has. Where only keys work, a text with a letter that has no key is refused before anything is typed. Keys wait until the focus is in `target`: a web page moves it a moment after it is asked to. If it stays in another text field, the step fails as `shifted`, and nothing is typed. Without a `target`, the text goes where the key before it has sent the cursor: after Tab, Return or a shortcut the step waits for that, for up to 2 seconds. With `clear_first` in a web page, the field is looked at afterwards: if it lost the first letters, mixed up the lines, or has the old text next to the new one, all of it is typed once more, and then the step fails. A line break in `text` presses Return. In the pages of the chats, mail and assistants that deskmage knows, one with more text after it is Shift+Return, which only begins a line. One at the end is Return and sends. That is Red in chats and mail, and Yellow with an assistant, where nothing goes to a person |
| `key` | `combo` (`"Return"`, `"cmd+shift+t"`, …), *`target`*. Outside `drive`, a key for a browser tab over DevTools goes to that tab as a trusted key event, never OS input, even when the tab is headless or behind other tabs. So do the newlines in `type`. The browser's own shortcuts (new tab, close tab, address bar) use OS input. A key is judged by what has the cursor once the key before it has done its work. In a terminal, Return is judged by the line with all that was typed, also what does not show yet, and pasting is Red |
| `scroll` | *`target`*, *`dx`*, *`dy`*: points, as in the DOM: `dy > 0` scrolls down (towards the end), `dx > 0` scrolls right |
| `drag` | `from`, `to`, *`modifiers`*, *`duration_ms`* (default 300) |
| `wait_for` | *`any`*, *`all`*, `timeout_ms` |
| `expect` | *`any`*, *`all`*, *`timeout_ms`* (default 250) |
| `navigate` | `url`: in the tab worked in over DevTools, else in the browser in front, else in the default browser (on Windows always in the default one). On macOS and Linux it finishes once that browser is frontmost |
| `open_app` | `name`: finishes once the app is frontmost, waiting on accessibility events. If no window of it comes to the front, the step fails: on Windows also if another app's does. A part of the name will do if only one app has it ("Chrome"), and so will what another system calls it ("Finder" for Files). If there is none, the error (`not_found`) names up to 40 apps that are installed |
| `mute` | `muted`: mutes (`true`) or unmutes (`false`) the default sound output; idempotent, Green, never input |
| `observe` | (none) |
| `highlight` | `target`, *`label`*: a Guide-mode annotation, never input |
| `tool` | `tool`: one call to a shadow tool in the daemon's workspace folder (below). Since 1.1 |

**Limits:**

- `text` and `value`: at most 20,000 characters (10,000 in deskmage 0.2.0 and before);
- labels: at most 512 characters;
- URLs: at most 8,192 characters;
- timeouts: at most 60,000 ms.

**Modifiers:** `cmd`, `ctrl`, `alt`/`opt`, `shift`, `fn`.

#### Shadow tools

A daemon started with `--workspace DIR` offers tools that work on that folder's files
directly: one `tool` step does what would take many clicks. Without a workspace, a `tool`
step fails as `unsupported`.

```json
{"op":"tool","tool":{"name":"csv_query","path":"sales.csv","filter":[{"column":"region","op":"eq","value":"west"}],"output":"west.json"}}
```

| `name` | fields (optional in *italics*) | access |
|---|---|---|
| `read_file` | `path`, *`max_bytes`* (default 32 KiB, at most 256 KiB) | read |
| `list_dir` | *`path`* (default `.`), *`glob`*, *`recursive`* | read |
| `search` | *`path`*, `pattern`, *`regex`*, *`glob`* | read |
| `write_file` | `path`, `text`, *`overwrite`* | write |
| `append_file` | `path`, `text` | write |
| `make_dir` | `path` | write |
| `copy` | `from`, `to`, *`overwrite`* | read `from`, write `to` |
| `move` | `from`, `to`, *`overwrite`* | write both |
| `delete` | `path`: moved to `.deskmage/trash`, never unlinked | delete |
| `replace_text` | `path` (a file or folder), *`glob`*, `find`, `replace`, *`regex`* (`$1` inserts a group) | write |
| `rename_batch` | *`path`*, `glob`, `to`: a name template with `{name}`, `{stem}`, `{ext}`, `{n}`, `{n:03}` | write |
| `csv_query` | `path`, *`select`*, *`filter`* (`column`, `op`, `value`), *`sort`* (`column`, *`desc`*), *`dedupe`*, *`limit`*, *`output`* | read; write `output` |
| `convert` | `from`, `to`: between `.csv`, `.tsv`, `.json` and `.jsonl`, by extension | read `from`, write `to` |
| `json_query` | `path`, *`pointer`* (RFC 6901) | read |
| `shell` | `command`, *`network`*, *`timeout_ms`* (default 30,000) | Red, always |
| `undo` | (none): puts back the last tool call's changes | write |

The firewall judges a tool call on what the daemon reads from the file system before
running it, not on what the model wrote:

- **Green:** reading in the workspace.
- **Yellow:** writing in the workspace. Before a file is overwritten, a copy goes to
  `.deskmage/undo`, and `undo` puts the daemon's last 50 calls back, newest first.
- **Red** (a human approves on screen): deleting; any path outside the workspace (shown
  as its real location); credentials (`.ssh`, `.aws`, `.env`, `*.pem`, keychains, …),
  even to read; a repository's internals (`.git`); and every shell command, with more
  reasons when it asks for the network, when there is no sandbox, or when the shell
  analyzer finds something risky in it.

Nothing is lost: a delete moves the file to `.deskmage/trash`, and an outside file that is
overwritten or moved over is copied there first (`previous_kept_in`). Tools that work on a
whole folder (`search`, `replace_text`, `rename_batch`) leave credentials and a
repository's internals alone, and say how many they skipped (`protected_skipped`): those
are reached only by naming them, which is Red. `list_dir` lists a `.git` folder but does
not walk into it.

Paths are opened beneath the workspace's directory handle one component at a time, so
`..` and symbolic links cannot lead out of it, even if the folder changes between the
check and the call; the daemon checks the facts again just before running and fails the
step as `tool` if they changed. A shell command runs under the system's sandbox: on macOS
a seatbelt profile (`sandbox-exec`) that denies whatever it does not name, on Linux
bubblewrap where it works. It can write only inside the workspace, cannot read the rest
of the home folder, and has no network unless the call asks for it (and then it reaches
addresses, not other local services' sockets). Deskmage's own records in the workspace
(`.deskmage/`: undo copies, the trash) are out of its reach, so a tool that walks the
whole workspace reports that folder (`grep -r --exclude-dir=.deskmage` skips it); its
temporary folder (`TMPDIR`) is `.deskmage/tmp`. No service outside the sandbox acts for
it: on macOS only the directory (user and group names) answers it, not LaunchServices
(`open`), Apple events (`osascript`), the preferences daemon, the keychain, the
pasteboard, the screen, audio or Spotlight (and `ps` and `pgrep` do not work); on Linux
the session's runtime folder (D-Bus, the systemd user manager, keyring and agent
sockets) and the system bus are hidden. Without a sandbox (Windows, a Linux without
bubblewrap) the result says `"sandboxed": false`. A command gets a clean environment,
its whole process group is killed at the timeout, and its output is capped.
Secrets in what a tool returns (API keys, tokens, private keys) are replaced by
`[redacted: <kind>]`; the file itself is unchanged.

#### Conditions

`wait_for` and `expect` are event-driven: the daemon never sleeps blindly. Each condition
is a one-key object:

| condition | holds when |
|---|---|
| `{"ax_changed": true}` | an accessibility notification arrived since the last input, or since the last `observe` if that came later |
| `{"frame_diff_pct": 1.5}` | at least this percentage of non-busy screen tiles changed since the last dispatch |
| `{"ui_settled": true}` | the screen is quiet again after the last dispatch (animated "busy" regions such as spinners and banners are ignored) |
| `{"element_exists": {"label", "role", "exact"}}` | a matching element is present |
| `{"element_gone": {…}}` | no matching element is present |
| `{"value_equals": {"target", "value"}}` | the target's value equals `value` |
| `{"focused": <target>}` | the target has keyboard focus |
| `{"title_contains": "…"}` | the front window's title contains the text |
| `{"url_contains": "…"}` | the page URL contains the text |

**When the step succeeds:** every `all` condition holds, and at least one `any`
condition holds (if `any` is non-empty).

**When it times out:**

- an unmet `wait_for` makes the step `failed`;
- an unmet `expect` makes the batch `diverged`: the world is not what the plan assumed.

**Missing capture:** frame conditions fail immediately with `condition_unavailable` when
no frames are arriving. They never wait out the timeout.

#### Events

| `event` | fields |
|---|---|
| `step` | a step report (below), sent as each step finishes |
| `confirm_pending` | `request_id`, `step`, `summary`, `reason` (the rules, by name), `detail` (the same in words, as on the card): a Red step is waiting for the human |
| `confirm_resolved` | `request_id`, `approved` |
| `yielded` | `step`: while the agent had the pointer (`drive`, or such a step in `auto`) the human moved or clicked the physical mouse, so the agent let go of the pointer and paused |
| `resumed` | `step`: the human said to go on (a click on the pill, or Resume in the menu bar on macOS), and the agent continued |

A **step report** has these fields:

- `index`
- `op`
- `tier` (`green`, `yellow`, `red`)
- `reason`
- `outcome`, one of:
  - `done`
  - `would_run`
  - `failed`
  - `denied`
  - `aborted`
- `error` (`{kind, message}`, when failed)
- `elapsed_us`
- `detail`
- `aim` (when the target had a `point` or a `vla_hint`): how the target was found, with
  - `how`:
    - `snapped`: the target's `ref` or `label` decided; the point was not needed;
    - `picked`: several controls have the label, and the point chose one;
    - `ocr`: no element has the label, and on-device text recognition found it on
      the screen (secure fields are blacked out before any pixel is read);
    - `calibrated`: a bare point, corrected with this screen's landmarks;
    - `grounded`: the grounding model found the described target (since 1.1);
  - `error_pt`: how far the point was from the control the label named (for
    `grounded`, from where the grounding model found it);
  - `model`: the grounding model that found it (`grounded`);
  - `moved_pt`, `landmarks`: for `calibrated`, how far the point was moved and how many
    landmarks the correction rests on.
- `output` (`tool` steps, since 1.1): what the tool returned, with secrets redacted. For a
  `shell` step that timed out, what it printed before it was stopped.
- `risk` (Yellow steps, when the daemon has a decision gate, since 1.1): what the gate
  said about the step:
  - `model`;
  - `p`: the probability that the step sends, submits, deletes, buys, publishes or shares
    something, or cannot be undone (calibrated when `calibrated` is true). Absent when
    the gate did not answer;
  - `raised`: whether it made the step Red, which then waits for the user like any Red
    step (its `reason` includes `semantic_risk`);
  - `elapsed_ms`;
  - `error`: why the gate did not answer, if it did not.
- `acted_on` (since 1.1): what the step acted on, as it was found. For a step with a
  target, the target; for `type`, `key` or `set_value` without one, the focused
  element. Names only, never a value:
  - `source` (`ax`, `cdp`), `role` (absent when no element was there), `label`;
  - `secret`: a password, one-time-code or card field;
  - `app`, `bundle_id`, `window`, `url`: where it is;
  - `recognized`: the text on-device recognition found it by;
  - `described`: the description a grounding model found it by.
- `dropped_on` (`drag` steps, since 1.1): where it dropped, the same way.

`tier` is absent when the step ended before the firewall classified it, for example when
its target could not be resolved; nothing was dispatched then.

#### The decision gate

A daemon started with a decision model (`--decider`) asks it about every Yellow step,
in one forward pass, while the pointer moves to the target: does the step send, submit,
delete, buy, publish or share something, or do anything else that cannot be undone?
From the threshold (0.5) on, the step is Red.

- **It can only raise.** Green steps are not asked. Red steps stay Red. A gate that
  answers "safe" changes nothing.
- **It never blocks.** The daemon waits for it for at most 2 s. A gate that fails or is
  late leaves the rules' tier, and says so in `risk.error`. A stop is not kept waiting.
- **Privacy.** It is sent the step's app, action and target. A model that looks at
  images is also sent the masked screen around the target. A gate on another machine is
  used only when the user allows it.

#### Targets and aim

A target is found by its `ref`, else its `label` (and `role`), else its `point`. Live
models name controls far more reliably than they point at them, so the label decides,
and the point only chooses between controls that share the label. It chooses only when
it is inside one of them, or clearly nearer to one than to the others; otherwise the step
fails as ambiguous rather than guessing. A label that no element carries is looked for in
the screen's text. A target that also has a `role` is never found this way, because a
role cannot be checked on pixels. The firewall judges the text that was found, not just
the element under it.

Every target that has both a label and a point is a landmark: the point says where the
model aimed, and the label says where the control really is. For a bare `point`, the
daemon corrects for the model's systematic aim error on this screen (the frontmost app
and window). It does so only when the landmarks predict one another better than the raw
aim does, and it starts again from nothing on another screen.

#### Described targets

A target with a `vla_hint` and nothing that names it is found by the daemon's grounding
model: a small vision model such as Deixis or Holo, run on this machine
(`deskmage daemon --grounder deixis-0.8b`, after `deskmage models pull deixis-0.8b`) or
any OpenAI-compatible vision server (`--grounder-url`). It sees only the masked screen:
secure fields are black before a model gets a pixel.

- **With a `point` as well**, a model that can say a target is missing (Deixis) looks
  in the region around it first, then on the whole screen.
- **Its answer is checked.** A point off the screen, or less sure than the daemon
  requires, is no answer. A control under the point is acted on at its centre.
- **The firewall judges the description** as it judges a label: "the red Delete
  account button" is Red even where the pixels have no element behind them.
- **Quoted text is evidence.** Text the description quotes (`the "Start game" button`)
  is looked for with on-device text recognition when the model does not find the target,
  and when there is no model.
- **A model that looked and did not find the target is believed over the `point`.**
  Unless its quoted text is on the screen, the step fails as `not_found`; the daemon never
  guesses at the point instead.
- **Without a model** (none set up, or it is not answering), the `point` is used as a
  bare point. Without a point, quoted text that is not on the screen fails as
  `not_found`, and a description that quotes nothing fails as `unsupported`, saying why
  the model could not look.

#### Result

```json
{"id":"b1","status":"denied","step":0,"steps":[…],"generation":1}
```

| `status` | extra fields | meaning |
|---|---|---|
| `completed` | | every step ran |
| `failed` | `step`, `error`, `observation` | a step could not be carried out |
| `diverged` | `step`, `error`, `observation` | the UI is not what the plan assumed; replan from the fresh `observation` |
| `denied` | `step` | the human declined a Red step |
| `aborted` | `cause` | stopped: `client_request`, `double_escape`, `panic_hotkey`, `user_took_control`, `barge_in` (a voice session stopped it because the user spoke), `shutdown` |
| `rejected` | `reason` | not started: invalid batch, another batch running, or the kill switch is latched |

Every result also carries:

- `steps`: the step reports;
- `generation`: the snapshot generation at the end.

On `failed` and `diverged` the daemon observes again before replying:

- `observation` is the fresh snapshot. It is absent only if that observation itself
  failed.
- `delta` lists what changed since the snapshot the batch started from. It is present
  when there was one.

**Step error kinds:**

| kind | category |
|---|---|
| `invalid` | invalid request |
| `stale_ref`, `future_ref`, `unknown_ref`, `invalidated_ref`, `no_snapshot` | the element token is no longer valid |
| `not_found`, `ambiguous`, `label_mismatch`, `shifted`, `disabled` | target resolution |
| `no_backend`, `platform`, `input`, `unsupported` | the backend or OS could not act |
| `fused` | input is fused after a human stop |
| `timeout`, `condition_unavailable` | waiting |
| `changed_during_confirmation` | the target changed while the human was deciding |
| `not_frontmost`, `covered`, `out_of_sight`, `no_text_field` | the step would have landed somewhere else: another app is in front, its window covers the target, the target is where no screen or window shows it, or the focus is on a button that the words would press |
| `for_a_person` | the step would answer "Are you human?" or the like for the user. Nobody can approve it: the user has to answer that |
| `tool` | a shadow tool call failed: a missing file, a destination that exists, facts that changed, a timeout (since 1.1) |

## Errors

```json
← {"v":1,"id":10,"type":"error","code":"bad_request","message":"unknown variant `approve`, expected one of `hello`, `observe`, `run_batch`, `abort`, `ping`"}
```

| `code` | when | connection |
|---|---|---|
| `bad_request` | invalid JSON, a missing `id` or `v`, an unknown type or field | stays open |
| `line_too_long` | a line over 1 MiB | closed |
| `unsupported_version` | envelope `v` or protocol major mismatch | closed |
| `hello_required` | a request before `hello` | stays open |
| `already_greeted` | a second `hello` | stays open |
| `busy` | `run_batch` while this session's batch runs, or `observe` while any batch runs | stays open |
| `no_batch_running` | `abort` with nothing to abort | stays open |
| `observe_failed` | the backend could not take a snapshot | stays open |

## Versioning

The protocol version is `major.minor`, currently `1.2`. Within a major version the
daemon only *adds*:

- optional fields in its messages;
- new event kinds;
- new ops, conditions and error kinds.

Clients should ignore fields and event kinds they do not recognise. The daemon stays
strict about what it receives, so a client must not send anything newer than the
negotiated minor: a `tool` step in a 1.0 session, or the `auto` mode in a 1.1 session, gets
`bad_request`. Breaking changes bump the major, and with it the envelope `v`.

| minor | added |
|---|---|
| 1.1 | the `tool` op (shadow tools), the step report's `output`, the `tool` error kind |
| 1.2 | the `auto` mode, which elements are `selected` |
