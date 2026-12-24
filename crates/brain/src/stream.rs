//! Incremental plan parser.
//!
//! A planner streams a micro-batch as JSON action objects. The parser takes
//! the layouts models actually produce:
//!
//! * NDJSON, one action per line;
//! * a JSON array, either one element per line (the PLAN.md example) or all
//!   on one line, with objects that may themselves span lines;
//! * either of those inside a Markdown code fence, with prose lines before
//!   and after.
//!
//! It emits each action **as soon as its closing `}` arrives**, so the
//! runner can dispatch step 1 while the model is still writing step 2.
//! Chunk boundaries never matter: any split of the same text yields the same
//! events and the same error. That includes splits inside a UTF-8 sequence,
//! via [`PlanParser::push_bytes`].
//!
//! It is strict wherever looseness would be unsafe. Each of these stops the
//! plan:
//!
//! * an object that is not a valid action;
//! * text after an action on the same line;
//! * anything but actions and separators inside the array;
//! * more than [`MAX_BATCH_LEN`] actions;
//! * an action larger than [`MAX_ACTION_BYTES`].
//!
//! Actions already emitted stand (they may already be running). Nothing
//! after the fault is ever emitted, and every later call reports the same
//! error.

use deskmage_core::action::{Action, MAX_BATCH_LEN};
use thiserror::Error;
use tokio::sync::mpsc;

/// Largest accepted action object, in bytes.
pub const MAX_ACTION_BYTES: usize = 64 * 1024;
/// Prose lines are reported up to this many characters.
pub const MAX_NOTE_CHARS: usize = 2_000;
/// Deepest bracket nesting accepted inside one action.
pub const MAX_NESTING: usize = 32;

// Events go straight to a callback and nearly all are actions, so boxing
// the large variant would only add an allocation per action.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq)]
pub enum PlanEvent {
    /// A complete, schema-valid action and its index in the plan.
    Action { index: usize, action: Action },
    /// A prose line outside the plan (a preamble or an explanation),
    /// trimmed and truncated to [`MAX_NOTE_CHARS`].
    Note(String),
}

#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum PlanError {
    #[error("line {line}: action {index} is not a valid action: {reason}")]
    InvalidAction {
        index: usize,
        line: usize,
        reason: String,
    },
    #[error("line {line}: unexpected {found:?} {context}")]
    Unexpected {
        line: usize,
        found: char,
        context: &'static str,
    },
    #[error("line {line}: action {index} is larger than {MAX_ACTION_BYTES} bytes")]
    ActionTooLarge { index: usize, line: usize },
    #[error("line {line}: action {index} nests deeper than {MAX_NESTING} levels")]
    TooDeep { index: usize, line: usize },
    #[error("the plan has more than {MAX_BATCH_LEN} actions")]
    TooManyActions,
    #[error("the stream is not valid UTF-8")]
    InvalidUtf8,
    #[error("the stream ended inside action {index}")]
    EndedInsideAction { index: usize },
    #[error("the stream ended inside an unclosed array")]
    EndedInsideArray,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    /// Only whitespace so far on this line, outside any action.
    LineStart,
    /// Saw `[` at the start of a line outside an array: it opens the plan
    /// array if `{`, `]` or the end of the line follows, else it is prose.
    ArrayPending,
    /// Skipping the rest of a code-fence line.
    Fence,
    /// A prose line outside the plan.
    Prose,
    /// Inside an action object.
    Object,
    /// After a complete action, `[` or `,` on this line: only whitespace,
    /// separators, `]` or another action may follow.
    AfterToken,
}

/// Incremental parser for one streamed plan.
#[derive(Debug)]
pub struct PlanParser {
    mode: Mode,
    in_array: bool,
    /// 1-based line of the character being processed.
    line: usize,
    obj: String,
    obj_line: usize,
    /// Expected closing brackets of the current object.
    stack: Vec<char>,
    in_string: bool,
    escaped: bool,
    note: String,
    note_chars: usize,
    emitted: usize,
    /// Incomplete UTF-8 sequence carried between `push_bytes` calls.
    carry: Vec<u8>,
    failed: Option<PlanError>,
}

impl Default for PlanParser {
    fn default() -> Self {
        Self::new()
    }
}

impl PlanParser {
    pub fn new() -> Self {
        Self {
            mode: Mode::LineStart,
            in_array: false,
            line: 1,
            obj: String::new(),
            obj_line: 1,
            stack: Vec::new(),
            in_string: false,
            escaped: false,
            note: String::new(),
            note_chars: 0,
            emitted: 0,
            carry: Vec::new(),
            failed: None,
        }
    }

    /// Actions emitted so far.
    pub fn emitted(&self) -> usize {
        self.emitted
    }

    /// Feed a text chunk. Events are passed to `on_event` the moment they
    /// complete; on error, everything before the fault has been delivered.
    pub fn push(
        &mut self,
        chunk: &str,
        mut on_event: impl FnMut(PlanEvent),
    ) -> Result<(), PlanError> {
        if let Some(e) = &self.failed {
            return Err(e.clone());
        }
        if !self.carry.is_empty() {
            // A text chunk after a partial byte sequence cannot complete it.
            return Err(self.fail(PlanError::InvalidUtf8));
        }
        for c in chunk.chars() {
            if let Err(e) = self.step(c, &mut on_event) {
                return Err(self.fail(e));
            }
        }
        Ok(())
    }

    /// Feed raw bytes; a UTF-8 sequence may be split across calls.
    pub fn push_bytes(
        &mut self,
        bytes: &[u8],
        on_event: impl FnMut(PlanEvent),
    ) -> Result<(), PlanError> {
        if let Some(e) = &self.failed {
            return Err(e.clone());
        }
        let mut data = std::mem::take(&mut self.carry);
        data.extend_from_slice(bytes);
        let valid = match std::str::from_utf8(&data) {
            Ok(_) => data.len(),
            // An incomplete sequence at the very end: keep it for later.
            Err(e) if e.error_len().is_none() => e.valid_up_to(),
            Err(_) => return Err(self.fail(PlanError::InvalidUtf8)),
        };
        let text = std::str::from_utf8(&data[..valid]).expect("validated above");
        self.push(text, on_event)?;
        self.carry = data[valid..].to_vec();
        Ok(())
    }

    /// End of stream: flush a trailing prose line and check that nothing
    /// was left open. Returns the number of actions emitted.
    pub fn finish(&mut self, mut on_event: impl FnMut(PlanEvent)) -> Result<usize, PlanError> {
        if let Some(e) = &self.failed {
            return Err(e.clone());
        }
        if !self.carry.is_empty() {
            return Err(self.fail(PlanError::InvalidUtf8));
        }
        match self.mode {
            Mode::Object => {
                return Err(self.fail(PlanError::EndedInsideAction {
                    index: self.emitted,
                }));
            }
            Mode::Prose | Mode::ArrayPending => self.flush_note(&mut on_event),
            _ => {}
        }
        self.mode = Mode::LineStart;
        if self.in_array {
            return Err(self.fail(PlanError::EndedInsideArray));
        }
        Ok(self.emitted)
    }

    fn fail(&mut self, e: PlanError) -> PlanError {
        self.failed = Some(e.clone());
        e
    }

    fn step(&mut self, c: char, on_event: &mut impl FnMut(PlanEvent)) -> Result<(), PlanError> {
        let line = self.line;
        if c == '\n' {
            self.line += 1;
        }
        match self.mode {
            Mode::Object => self.object_char(c, line, on_event),
            Mode::Fence => {
                if c == '\n' {
                    self.mode = Mode::LineStart;
                }
                Ok(())
            }
            Mode::Prose => {
                if c == '\n' {
                    self.flush_note(on_event);
                    self.mode = Mode::LineStart;
                } else {
                    self.note_push(c);
                }
                Ok(())
            }
            Mode::ArrayPending => {
                match c {
                    '\n' => {
                        self.in_array = true;
                        self.clear_note();
                        self.mode = Mode::LineStart;
                    }
                    '{' => {
                        self.in_array = true;
                        self.clear_note();
                        self.begin_object(line)?;
                    }
                    ']' => {
                        // `[]`: an empty plan.
                        self.clear_note();
                        self.mode = Mode::AfterToken;
                    }
                    c if is_blank(c) => self.note_push(c),
                    c => {
                        self.note_push(c);
                        self.mode = Mode::Prose;
                    }
                }
                Ok(())
            }
            Mode::LineStart => match c {
                '\n' => Ok(()),
                c if is_blank(c) => Ok(()),
                '{' => self.begin_object(line),
                '`' => {
                    self.mode = Mode::Fence;
                    Ok(())
                }
                ',' | ']' if self.in_array => {
                    if c == ']' {
                        self.in_array = false;
                    }
                    self.mode = Mode::AfterToken;
                    Ok(())
                }
                '[' if !self.in_array => {
                    self.note_push('[');
                    self.mode = Mode::ArrayPending;
                    Ok(())
                }
                c if self.in_array => Err(PlanError::Unexpected {
                    line,
                    found: c,
                    context: "inside the action array",
                }),
                c => {
                    self.note_push(c);
                    self.mode = Mode::Prose;
                    Ok(())
                }
            },
            Mode::AfterToken => match c {
                '\n' => {
                    self.mode = Mode::LineStart;
                    Ok(())
                }
                c if is_blank(c) => Ok(()),
                ',' => Ok(()),
                '{' => self.begin_object(line),
                ']' if self.in_array => {
                    self.in_array = false;
                    Ok(())
                }
                c => Err(PlanError::Unexpected {
                    line,
                    found: c,
                    context: if self.in_array {
                        "inside the action array"
                    } else {
                        "after an action on the same line"
                    },
                }),
            },
        }
    }

    fn begin_object(&mut self, line: usize) -> Result<(), PlanError> {
        if self.emitted >= MAX_BATCH_LEN {
            return Err(PlanError::TooManyActions);
        }
        self.obj.clear();
        self.obj.push('{');
        self.obj_line = line;
        self.stack.clear();
        self.stack.push('}');
        self.in_string = false;
        self.escaped = false;
        self.mode = Mode::Object;
        Ok(())
    }

    fn object_char(
        &mut self,
        c: char,
        line: usize,
        on_event: &mut impl FnMut(PlanEvent),
    ) -> Result<(), PlanError> {
        let index = self.emitted;
        self.obj.push(c);
        if self.obj.len() > MAX_ACTION_BYTES {
            return Err(PlanError::ActionTooLarge {
                index,
                line: self.obj_line,
            });
        }
        if self.in_string {
            if self.escaped {
                self.escaped = false;
            } else if c == '\\' {
                self.escaped = true;
            } else if c == '"' {
                self.in_string = false;
            }
            return Ok(());
        }
        match c {
            '"' => self.in_string = true,
            '{' | '[' => {
                if self.stack.len() >= MAX_NESTING {
                    return Err(PlanError::TooDeep {
                        index,
                        line: self.obj_line,
                    });
                }
                self.stack.push(if c == '{' { '}' } else { ']' });
            }
            '}' | ']' => {
                if self.stack.pop() != Some(c) {
                    return Err(PlanError::InvalidAction {
                        index,
                        line,
                        reason: format!("mismatched `{c}`"),
                    });
                }
                if self.stack.is_empty() {
                    let action = serde_json::from_str::<Action>(&self.obj)
                        .map_err(|e| e.to_string())
                        .and_then(|a| a.validate().map(|()| a).map_err(|e| e.to_string()))
                        .map_err(|reason| PlanError::InvalidAction {
                            index,
                            line: self.obj_line,
                            reason,
                        })?;
                    self.emitted += 1;
                    self.mode = Mode::AfterToken;
                    on_event(PlanEvent::Action { index, action });
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn note_push(&mut self, c: char) {
        if self.note_chars < MAX_NOTE_CHARS {
            self.note.push(c);
            self.note_chars += 1;
        }
    }

    fn clear_note(&mut self) {
        self.note.clear();
        self.note_chars = 0;
    }

    fn flush_note(&mut self, on_event: &mut impl FnMut(PlanEvent)) {
        let text = self.note.trim();
        if !text.is_empty() {
            on_event(PlanEvent::Note(text.to_string()));
        }
        self.clear_note();
    }
}

fn is_blank(c: char) -> bool {
    c != '\n' && c.is_whitespace()
}

/// Parse a complete plan text (all chunks at once).
pub fn parse_plan(text: &str) -> Result<Vec<Action>, PlanError> {
    let mut p = PlanParser::new();
    let mut out = Vec::new();
    let mut sink = |e: PlanEvent| {
        if let PlanEvent::Action { action, .. } = e {
            out.push(action);
        }
    };
    p.push(text, &mut sink)?;
    p.finish(&mut sink)?;
    Ok(out)
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum PumpError {
    #[error(transparent)]
    Plan(#[from] PlanError),
    /// The runner stopped taking actions (its batch ended early).
    #[error("the runner stopped after accepting {accepted} actions")]
    RunnerStopped { accepted: usize },
}

/// Feed streamed model text to a runner: every action goes to `actions`
/// (the receiver of [`Engine::run_stream`](deskmage_core::runner::Engine::run_stream))
/// the moment it completes; prose lines go to `on_note`.
///
/// Returns how many actions were handed over. On a plan error, the actions
/// already handed over keep running and `actions` is dropped, so the batch
/// ends after them. Callers that would rather stop those as well abort the
/// batch through its
/// [`BatchCancel`](deskmage_core::runner::BatchCancel).
pub async fn pump(
    mut chunks: mpsc::Receiver<String>,
    actions: mpsc::Sender<Action>,
    mut on_note: impl FnMut(String),
) -> Result<usize, PumpError> {
    let mut parser = PlanParser::new();
    let mut ready = Vec::new();
    let mut accepted = 0usize;
    let mut forward =
        async |ready: &mut Vec<PlanEvent>, accepted: &mut usize| -> Result<(), PumpError> {
            for ev in ready.drain(..) {
                match ev {
                    PlanEvent::Action { action, .. } => {
                        actions
                            .send(action)
                            .await
                            .map_err(|_| PumpError::RunnerStopped {
                                accepted: *accepted,
                            })?;
                        *accepted += 1;
                    }
                    PlanEvent::Note(n) => on_note(n),
                }
            }
            Ok(())
        };
    while let Some(chunk) = chunks.recv().await {
        let parsed = parser.push(&chunk, |e| ready.push(e));
        forward(&mut ready, &mut accepted).await?;
        parsed?;
    }
    let finished = parser.finish(|e| ready.push(e));
    forward(&mut ready, &mut accepted).await?;
    finished?;
    Ok(accepted)
}

#[cfg(test)]
mod tests;
