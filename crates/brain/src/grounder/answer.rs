//! What a grounding model is asked, and how its answer is read.

use std::fmt;
use std::str::FromStr;

use deskmage_core::geometry::NormPoint;
use serde_json::Value;

/// The prompt a grounding model was trained with. Each is kept character
/// for character: a small model answers best to exactly the text it saw
/// in training.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptStyle {
    /// H Company's prompt for Holo: the model always answers with a point,
    /// `{"x": .., "y": ..}` on a 0–1000 grid.
    Holo,
    /// Deixis's refusal prompt: Holo's, plus one more answer,
    /// `{"not_found": true}`, for a target that is not on the screen.
    Deixis,
}

/// The first line of both prompts (H Company's reference code).
const LEAD: &str = "Localize an element on the GUI image according to the provided target \
                    and output a click position.";

/// The answer's schema, as the reference code puts it in the prompt: a
/// Python dict printed by `str()`, single quotes and all.
const POINT_SCHEMA: &str = "{'properties': {'x': {'description': 'X coordinate as integer \
     in [0, 1000]', 'maximum': 1000, 'minimum': 0, 'title': 'X', 'type': 'integer'}, 'y': \
     {'description': 'Y coordinate as integer in [0, 1000]', 'maximum': 1000, 'minimum': 0, \
     'title': 'Y', 'type': 'integer'}}, 'required': ['x', 'y'], 'title': \
     'VisualLocalizerOutput', 'type': 'object'}";

/// Deixis's second answer.
const NOT_FOUND_SCHEMA: &str = "{'properties': {'not_found': {'const': True, 'title': \
     'Not Found', 'type': 'boolean'}}, 'required': ['not_found'], 'title': 'NotFound', \
     'type': 'object'}";

const REFUSAL_LINE: &str =
    " * If the target is not visible on the screen, output {\"not_found\": true} instead.\n";

impl PromptStyle {
    pub const ALL: [PromptStyle; 2] = [PromptStyle::Holo, PromptStyle::Deixis];

    pub fn name(self) -> &'static str {
        match self {
            PromptStyle::Holo => "holo",
            PromptStyle::Deixis => "deixis",
        }
    }

    /// The model says when the target is not there (rather than pointing
    /// somewhere anyway).
    pub fn says_not_found(self) -> bool {
        self == PromptStyle::Deixis
    }

    /// The text that goes with the screenshot, for `target`.
    pub fn prompt(self, target: &str) -> String {
        let format = " * You must output a valid JSON following the format: ";
        match self {
            PromptStyle::Holo => {
                format!("{LEAD}\n{format}{POINT_SCHEMA}\n Your target is:\n{target}")
            }
            PromptStyle::Deixis => format!(
                "{LEAD}\n{format}{{'anyOf': [{POINT_SCHEMA}, {NOT_FOUND_SCHEMA}]}}\n\
                 {REFUSAL_LINE} Your target is:\n{target}"
            ),
        }
    }
}

impl fmt::Display for PromptStyle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl FromStr for PromptStyle {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        Self::ALL
            .into_iter()
            .find(|p| p.name().eq_ignore_ascii_case(s.trim()))
            .ok_or_else(|| format!("unknown prompt style {s:?}: holo or deixis"))
    }
}

/// A grounding model's answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    /// Here, on the 0–1000 grid of the image it was shown.
    At(NormPoint),
    /// Not on the screen.
    NotFound,
}

/// Reads an answer the way the models' own harness does: the first JSON
/// object in the text that is a point (integers, 0–1000) or
/// `{"not_found": true}`; a box counts as its centre. Text around it (a
/// thinking block, a code fence) is skipped. `None`: no answer in it.
pub fn parse_answer(text: &str) -> Option<Answer> {
    for (i, _) in text.match_indices('{') {
        let mut values = serde_json::Deserializer::from_str(&text[i..]).into_iter::<Value>();
        let Some(Ok(Value::Object(o))) = values.next() else {
            continue;
        };
        if let (Some(x), Some(y)) = (grid(o.get("x")), grid(o.get("y"))) {
            return NormPoint::new(x, y).ok().map(Answer::At);
        }
        if o.get("not_found") == Some(&Value::Bool(true)) {
            return Some(Answer::NotFound);
        }
        if let Some(b) = o.get("box").and_then(Value::as_array)
            && let Some(v) = b
                .iter()
                .map(|v| grid(Some(v)))
                .collect::<Option<Vec<u32>>>()
            && let [x1, y1, x2, y2] = v[..]
            && x1 <= x2
            && y1 <= y2
        {
            return NormPoint::new((x1 + x2) / 2, (y1 + y2) / 2)
                .ok()
                .map(Answer::At);
        }
    }
    None
}

/// An integer on the grid. Not a float: `0.5` is a fraction of the
/// screen in another model's convention, not a grid value.
fn grid(v: Option<&Value>) -> Option<u32> {
    v?.as_u64()
        .filter(|n| *n <= 1000)
        .and_then(|n| u32::try_from(n).ok())
}
