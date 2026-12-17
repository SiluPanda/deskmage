//! Visual grounding: finding a described control on the screen.
//!
//! Some targets have no name a machine can read: a canvas, a game board, a
//! chart, an app whose accessibility is broken. The planner describes them
//! instead (a target's `vla_hint`), and a small local vision model, a
//! [`Grounder`], finds them on a screenshot.
//!
//! The trait takes a [`MaskedFrame`], which only
//! [`SecureFieldMask`](crate::privacy::SecureFieldMask) makes, so a
//! grounding model can never be handed the pixels of a secure field.
//!
//! The runner treats an answer as a guess to verify: it hit-tests the
//! point, snaps to a control-sized element under it, and the firewall
//! judges both that element and the description. So "the Delete button" is
//! Red however it was found.

use std::future::Future;
use std::pin::Pin;

use crate::geometry::{IRect, NormPoint, Point};
use crate::privacy::MaskedFrame;

/// Where a grounding model found the target.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Grounded {
    /// On a 0–1000 grid over the frame the model was given.
    pub at: NormPoint,
    /// The model's own confidence, 0 to 1, when it gives one.
    pub confidence: Option<f32>,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum GroundError {
    /// The model says the target is not in the frame.
    #[error("the grounding model did not find it")]
    NotFound,
    /// The model could not be reached, or failed.
    #[error("the grounding model is not available: {0}")]
    Unavailable(String),
    /// The model answered something that is not a place in the frame.
    #[error("the grounding model's answer is not a place on the screen: {0}")]
    BadAnswer(String),
}

pub type GroundFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Grounded, GroundError>> + Send + 'a>>;

/// A model that finds a described element on a masked screenshot.
pub trait Grounder: Send + Sync {
    /// The model, for step reports.
    fn model(&self) -> &str;

    /// Whether the model says so when the target is not in the frame. Only
    /// such a model is first asked about the region around the planner's
    /// point: one that always answers a point would answer one inside the
    /// region even when the target is elsewhere.
    fn says_not_found(&self) -> bool {
        false
    }

    /// Find `hint` ("the blue Save icon in the toolbar") in `frame`.
    fn ground<'a>(&'a self, frame: &'a MaskedFrame, hint: &'a str) -> GroundFuture<'a>;
}

/// The pixel rect of `frame` that covers a `side`-point square centred on
/// the global point `around` (clipped to the frame), if any of it is in
/// the frame.
pub fn region_around(frame: &MaskedFrame, around: Point, side: f64) -> Option<IRect> {
    let reg = frame.region();
    if reg.is_empty() || !reg.is_finite() || !side.is_finite() || side <= 0.0 {
        return None;
    }
    let sx = f64::from(frame.width()) / reg.w;
    let sy = f64::from(frame.height()) / reg.h;
    let half = side / 2.0;
    let x0 = ((around.x - half - reg.x) * sx).floor().max(0.0);
    let y0 = ((around.y - half - reg.y) * sy).floor().max(0.0);
    let x1 = ((around.x + half - reg.x) * sx)
        .ceil()
        .min(f64::from(frame.width()));
    let y1 = ((around.y + half - reg.y) * sy)
        .ceil()
        .min(f64::from(frame.height()));
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    Some(IRect::new(
        x0 as u32,
        y0 as u32,
        (x1 - x0) as u32,
        (y1 - y0) as u32,
    ))
}

/// The text a description quotes, if it quotes one: `the "Submit" button`,
/// `the “Next” link`, `the 'OK' button`. On-device text recognition can
/// look for it when no grounding model is set up.
pub fn quoted(hint: &str) -> Option<&str> {
    const PAIRS: [(char, char); 4] = [('"', '"'), ('“', '”'), ('‘', '’'), ('\'', '\'')];
    for (open, close) in PAIRS {
        for (a, _) in hint.match_indices(open) {
            // An apostrophe inside a word (the user's file) opens nothing.
            let word_before = hint[..a]
                .chars()
                .next_back()
                .is_some_and(char::is_alphanumeric);
            if open == '\'' && word_before {
                continue;
            }
            let rest = &hint[a + open.len_utf8()..];
            let Some(b) = rest.find(close) else {
                break;
            };
            let text = rest[..b].trim();
            if !text.is_empty() && text.chars().count() <= 80 {
                return Some(text);
            }
        }
    }
    None
}

/// A grounder for tests and the offline benchmark: it answers from a
/// function of the frame's global region and the hint. Never wire it to a
/// real screen.
#[cfg(any(test, feature = "testkit"))]
pub mod testkit {
    use std::sync::Mutex;

    use super::*;
    use crate::geometry::Rect;

    type Answer = dyn Fn(Rect, &str) -> Result<Grounded, GroundError> + Send + Sync;

    /// What a [`FnGrounder`] was asked.
    #[derive(Clone, Debug)]
    pub struct Call {
        pub region: Rect,
        pub size: (u32, u32),
        pub masked: Vec<IRect>,
        pub hint: String,
    }

    pub struct FnGrounder {
        model: String,
        says_not_found: bool,
        answer: Box<Answer>,
        /// Each call: the frame's region, its size, its blacked-out
        /// rects, and the hint.
        pub calls: Mutex<Vec<Call>>,
    }

    impl FnGrounder {
        pub fn new(
            model: &str,
            says_not_found: bool,
            answer: impl Fn(Rect, &str) -> Result<Grounded, GroundError> + Send + Sync + 'static,
        ) -> Self {
            Self {
                model: model.into(),
                says_not_found,
                answer: Box::new(answer),
                calls: Mutex::default(),
            }
        }

        /// A grounder that finds the global point `p` whenever it is in the
        /// frame, and otherwise says it is not there.
        pub fn at(model: &str, p: Point) -> Self {
            Self::new(model, true, move |region, _| {
                NormPoint::from_global(p, &region)
                    .map(|at| Grounded {
                        at,
                        confidence: Some(0.9),
                    })
                    .ok_or(GroundError::NotFound)
            })
        }
    }

    impl Grounder for FnGrounder {
        fn model(&self) -> &str {
            &self.model
        }
        fn says_not_found(&self) -> bool {
            self.says_not_found
        }
        fn ground<'a>(&'a self, frame: &'a MaskedFrame, hint: &'a str) -> GroundFuture<'a> {
            self.calls.lock().unwrap().push(Call {
                region: frame.region(),
                size: (frame.width(), frame.height()),
                masked: frame.masked_rects().to_vec(),
                hint: hint.to_string(),
            });
            let r = (self.answer)(frame.region(), hint);
            Box::pin(async move { r })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::Rect;
    use crate::privacy::{PixelFormat, RawFrame, SecureFieldMask};

    fn frame(region: Rect, w: u32, h: u32) -> MaskedFrame {
        let data = vec![0; w as usize * h as usize * 4];
        let raw = RawFrame::new(w, h, w as usize * 4, PixelFormat::Bgra8, data, region).unwrap();
        SecureFieldMask::default().apply(raw)
    }

    #[test]
    fn a_region_around_a_point_is_in_pixels_and_clipped() {
        // A 2x display: 1000x600 points, 2000x1200 pixels.
        let f = frame(Rect::new(0.0, 0.0, 1000.0, 600.0), 2000, 1200);
        let r = region_around(&f, Point::new(500.0, 300.0), 200.0).unwrap();
        assert_eq!(r, IRect::new(800, 400, 400, 400));
        let corner = region_around(&f, Point::new(10.0, 10.0), 200.0).unwrap();
        assert_eq!(corner, IRect::new(0, 0, 220, 220));
        let crop = f.crop(corner).unwrap();
        assert_eq!(crop.region(), Rect::new(0.0, 0.0, 110.0, 110.0));
        assert!(region_around(&f, Point::new(-500.0, -500.0), 100.0).is_none());
        assert!(region_around(&f, Point::new(5.0, 5.0), 0.0).is_none());
        // A display that does not start at the origin.
        let side = frame(Rect::new(1000.0, -200.0, 500.0, 500.0), 500, 500);
        let r = region_around(&side, Point::new(1250.0, 50.0), 100.0).unwrap();
        assert_eq!(r, IRect::new(200, 200, 100, 100));
    }

    #[test]
    fn quoted_text_is_found_in_a_description() {
        assert_eq!(quoted(r#"the "Submit order" button"#), Some("Submit order"));
        assert_eq!(quoted("the “Next” link"), Some("Next"));
        assert_eq!(quoted("the 'OK' button"), Some("OK"));
        assert_eq!(quoted("the user's 'Save' icon"), Some("Save"));
        assert_eq!(quoted("the user's avatar"), None);
        assert_eq!(quoted("the red circle top left"), None);
        assert_eq!(quoted(r#"an empty "" quote"#), None);
    }
}
