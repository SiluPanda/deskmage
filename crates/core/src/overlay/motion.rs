//! How the overlay's parts move, and what that repaints. The springs are
//! the ones macOS' overlay gives to Core Animation.

use crate::geometry::Rect;

/// What may move.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Motion {
    /// Everything: parts come, go and change smoothly.
    #[default]
    Full,
    /// Only the agent's cursor: the window is cut to what is drawn, not
    /// translucent, so nothing on it can fade.
    CursorOnly,
    /// Nothing: the user asked the desktop for no animations.
    None,
}

/// A value on its way to another one, on a damped spring.
#[derive(Clone, Copy, Debug)]
pub(super) struct Spring {
    pub at: f64,
    pub to: f64,
    vel: f64,
    /// Its angular frequency and damping ratio.
    pull: f64,
    damping: f64,
    /// So close to the end it is there.
    rest: f64,
}

impl Spring {
    /// From `at` to `to` in about `response` seconds, going past the end
    /// by `bounce` (0: not at all).
    fn new(at: f64, to: f64, response: f64, bounce: f64, rest: f64) -> Spring {
        Spring {
            at,
            to,
            vel: 0.0,
            pull: std::f64::consts::TAU / response,
            damping: 1.0 - bounce,
            rest,
        }
    }

    /// A length (points) that changes with a little swing.
    pub fn length(at: f64, to: f64) -> Spring {
        Spring::new(at, to, 0.42, 0.14, 0.1)
    }

    /// From 0 (gone) to 1 (there), without swing.
    pub fn coming() -> Spring {
        Spring::new(0.0, 1.0, 0.26, 0.0, 0.004)
    }

    /// Now to 0, faster than it came.
    pub fn leave(&mut self) {
        self.to = 0.0;
        self.pull = std::f64::consts::TAU / 0.18;
    }

    /// Back to 1, if it was leaving.
    pub fn stay(&mut self) {
        self.to = 1.0;
        self.pull = std::f64::consts::TAU / 0.26;
    }

    pub fn moving(&self) -> bool {
        self.at != self.to || self.vel != 0.0
    }

    pub fn finish(&mut self) {
        (self.at, self.vel) = (self.to, 0.0);
    }

    /// `dt` seconds on; was it moving?
    pub fn step(&mut self, dt: f64) -> bool {
        if !self.moving() {
            return false;
        }
        let mut left = dt;
        while left > 0.0 {
            let h = left.min(1.0 / 240.0);
            let pull = self.pull * self.pull * (self.to - self.at);
            self.vel += (pull - 2.0 * self.damping * self.pull * self.vel) * h;
            self.at += self.vel * h;
            left -= h;
        }
        // Slow enough not to leave the end again.
        if (self.at - self.to).abs() < self.rest && self.vel.abs() < self.rest * self.pull {
            self.finish();
        }
        true
    }

    /// Between 0 and 1, whatever the swing.
    pub fn share(&self) -> f64 {
        self.at.clamp(0.0, 1.0)
    }
}

/// What to repaint: rectangles that do not touch each other, so a cursor
/// at the bottom and a pill at the top do not repaint all between them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Dirty(Vec<Rect>);

impl Dirty {
    pub fn add(&mut self, mut r: Rect) {
        while let Some(i) = self.0.iter().position(|d| d.intersects(&r)) {
            r = r.union(&self.0.swap_remove(i));
        }
        self.0.push(r);
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// All of it, leaving nothing.
    pub fn take(&mut self) -> Vec<Rect> {
        std::mem::take(&mut self.0)
    }
}
