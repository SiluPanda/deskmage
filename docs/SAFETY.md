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
    too, and which one cannot be told, so that always asks;
  - for terminals, the command line a Return would execute.
- **Red steps need a human.** They wait for approval through the daemon's own
  confirmation gate.
- **An agent cannot approve its own Red steps.** The protocol has no approve message.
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

**Acting on the right thing**

- **Targets must still be what the agent saw.** An element token from an old snapshot,
  or an element that moved or changed, is rejected. The one exception: text that deskmage
  fills in makes some fields grow, and pushes aside what is next to them. A target that
  moved then still counts if everything with a name is the same, and in the same order.
- **Text goes to the field it was judged for.** If the focus moves just before the keys,
  the step is judged again. Words are never typed into a button, where a space would press
  it.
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
  driving makes it let go and pause.
- **The human always wins the conversation.** Speaking over the agent silences it and
  stops its running actions, so you can steer. A single Esc silences it on the event
  tap's own thread, before anything else hears of the key.
