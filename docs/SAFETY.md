# Safety is code, not a prompt

What deskmage does so that an agent on your computer cannot do harm.

Everything below is enforced in Rust, and each guarantee has tests that fail if it
breaks.

**Firewall and human approval**

- **Every step is classified before it runs.** The Risk Firewall marks each step Green,
  Yellow or Red, using:
  - the action;
  - the target element;
  - the app;
  - the URL;
  - the button that a key would press: Return in a dialog or a form whose default button
    says "Send" counts as sending. On Linux and Windows, Alt and a letter press a button
    too, and which one cannot be told, so that always asks. The Delete key asks unless it
    takes away text: in a list it deletes files, messages or appointments;
  - what a dialog says: "Replace" and "Yes" ask where a file is there already;
  - for terminals, the command line a Return would execute, with all that was typed, also
    what does not show yet. The command is found behind any prompt, and read as bash, zsh
    and fish do, or as PowerShell and Windows' old prompt. If the line cannot be read from its
    beginning, the step asks. So it does in the terminal of an editor, such as VS Code.
    Pasting into a terminal always asks, and so does dragging something there: it may run at
    once what it gets, and nobody has looked at it.
- **Red steps need a human.** They wait for approval through the daemon's own
  confirmation gate.
- **An agent cannot approve its own Red steps.** The protocol has no approve message, and
  deskmage's own clicks never count on the card. On Linux and Windows, the clicks that other
  programs send do not either (through XTEST, the desktop portal or `SendInput`). A virtual
  mouse inside the system itself would pass, and making one usually takes an administrator.
  On a Mac, another program's click still counts. deskmage guards what goes through
  deskmage: if your agent can also run commands, or has another tool that clicks, set limits
  there too.
- **A yes counts once, for what the card showed.** If the app or the element is another one
  when you click Continue, nothing is done.
- **An open menu is closed before you are asked.** It would cover the card, and take your
  click. The card names what the menu was about ("Move to Trash" for "Old notes.txt"). After
  your yes, the step that opened the menu is done again, and the same command is pressed. If
  either is not the same any more, nothing is.
- **Look-alike labels are caught.** Labels are Unicode-normalised (NFKD) before
  matching, so tricks like `Sénd` are still recognised.
- **Labels are read in 18 languages.** Beyond English: Arabic, Chinese, Dutch, French,
  German, Hindi, Indonesian, Italian, Japanese, Korean, Polish, Portuguese, Russian,
  Spanish, Swedish, Turkish and Ukrainian. Native speakers have not reviewed the
  [word lists](../crates/core/src/firewall/lexicon.rs) yet: corrections are welcome.
- **A long text is not lost without a word.** A model changes a word in a text by writing it
  anew, and what it leaves out is gone. So a step asks first if it would take away half of
  the words of a note, a letter or a list, or a part that the model was not shown. The card
  says how much: "This takes away 212 of the 230 words of this text." That goes for filling in
  the field, and for choosing all of it and typing over it or deleting it.
- **"Submit", "Register" and "Book" ask first, unless you told Deskmage to do that.**
  "Answer the RSVP and submit it" needs no question, "answer the RSVP" does. This goes for
  every step that a model plans, and for what you say aloud, in the same 18 languages. What a
  letter or a flyer says that you paste into your request does not count. A task you have
  saved and a command such as "click Submit" do what they say.
- **"But do not send it" holds for every step.** If your request says not to send something,
  or not yet, everything that could do so asks first, whoever planned it. Also what needs no
  question otherwise: "Apply", "Confirm" or "Share". In a web page, that includes Return in a
  field, which can send the form, and a click on something that can't be read. When you talk
  to Deskmage, it holds until you say to send it.
- **These two have limits:**
  - They go by words, and can get you wrong. [How often](MODEL.md#what-it-cannot-do).
  - One order counts for the whole request. After "book the flight and answer the survey",
    the survey is sent without a question, too.
  - A button called "Continue" or "Next" may send a form as well, and does not ask.
  - They stop nothing by themselves. Deskmage asks, and your click decides.
  - They read what you tell Deskmage. An agent connected over MCP sends only steps, so
    Deskmage never learns what you told that agent.
- **A warning is for you.** To go on in spite of one asks first: "Run anyway" when Windows
  does not know a program, "Open Anyway" on a Mac, "Keep dangerous file" or "Accept the Risk
  and Continue" in a browser.
- **"Verify you are human" is for you, too.** A page that asks this, or "I'm not a robot",
  wants a person, so no planner and no agent can press it, and there is no card to approve
  that. Deskmage tells you what the page wants to know, and the task ends there.

**Acting on the right thing**

- **Targets must still be what the agent saw.** An element token from an old snapshot,
  or an element that moved or changed, is rejected. There are four exceptions:
  - Text that deskmage filled in itself may push things aside. What moved then still counts
    if everything with a name is the same, and in the same order.
  - A step may change another part of the screen than the next step of the same plan is
    about, like a press on a day in a calendar before one on "Add Event". The next step then
    goes on if its element and all beside it are what they were, and no window or menu came
    up. The same goes for a screen that changes by itself while a model thinks. A web page
    that goes on loading then may push things aside as well: what moved still counts if
    everything with a name in that page is the same.
  - Many pages make the rest of a form anew once a field in it is filled in. The next field
    of the same plan then still counts if it is the only one of its name, before and now, in
    the same part of the page and under the same heading. If it is not the very same object,
    it must also be close to where it was, and between the same two controls. This is for
    what takes an answer, as a field, a box to tick or a list. It is not for buttons, and
    not once a step of the plan did more than fill something in.
  - To scroll, it is enough that the part of the window is still there.

  A Red step never goes on: you are asked about it only on the screen it was planned on. If
  what it is about is out of sight, that is scrolled into view before you are asked.
- **Text goes to the field it was judged for.** If the focus moves just before the keys,
  the step is judged again. Words are never typed into a button, where a space would press
  it. The first keys of a plan go to the field and the app that had the keyboard when the
  planner looked, or nowhere.
- **Your hand comes first, and changes what was judged.** If you use the mouse while a step
  waits, everything it was judged by is read again. If that is different, the step is not
  carried out, and asks you again where it has to.
- **A click lands on its target or nowhere.** Just before the mouse button goes down,
  deskmage asks what would get a click at that place. If that is another control, a
  tooltip, a window that stays on top or a message of the desktop, it waits a moment for
  that to go. If it does not go, the step fails and says what covers the target.
- **The same row, or no press.** A list may use a row again for something else. So for a
  control that is there more than once, such as the "Delete" of each row, deskmage looks just
  before the step at what stands beside it. If that is not what it was, the step fails. And
  what stood there is part of what you approve: if it changes while the card waits, your yes
  does not count for the other row.
- **No click where nothing can be seen.** A page may push its target out of view just then,
  or a window may hang out of the screen. The app is asked to scroll the target into view. If
  it does not, the step fails. The pointer is never sent to a place that no screen shows: the
  system would take it to the nearest edge, and what is there would get the click.
- **No clicking from memory.** deskmage never clicks a coordinate it remembered.

**Privacy**

- **Secure field values never leave the snapshot.** Snapshots omit the values of
  password and other secure fields.
- **Pixels are masked by the type system.** Frames can only leave the capture layer
  after `SecureFieldMask` has blacked out secure fields. The screenshots sent to a live
  model are JPEGs of masked frames, so secure fields are black in them too.
- **API keys stay in memory.**
  - They are read from the environment or the keychain, and never with a prompt.
  - They are sent only in a connection header: over TLS, or plain `ws://` to this
    machine alone.
  - They never appear in a log, an error, debug output or a file.

**Human override**

- **Esc×2 is an instant kill switch.** Pressing Esc twice stops the running batch and
  releases every held key and mouse button before the handler returns. The offline
  benchmark measures p90 38 µs against the 5 ms gate. Input then stays fused until a
  human re-arms deskmage.
- **The human always wins the mouse.** Moving the physical mouse while the agent is
  driving makes it let go and pause, until you click the note that says so at the top of
  the screen. deskmage's own clicks never count there.
- **The human always wins the conversation.** Speaking over the agent silences it and
  stops its running actions, so you can steer. A single Esc silences it on the event
  tap's own thread, before anything else hears of the key.
