//! Where things are in the pages of an app made with Chromium.
//!
//! A page tells the app where things are in it, and takes its time with that:
//! while it scrolls it does so about three times a second, and as long as it
//! is still loading only along with the next change in it. Until then the app
//! says that everything is where it was before. Asked what is at a point in
//! the page, it has the page look there, and hears along with that where
//! everything is now, some milliseconds later.
//!
//! So a backend has the pages asked before it reads such an app, and when it
//! has read it, it looks up again where some of what is in them is.

use std::collections::HashMap;
use std::hash::Hash;
use std::time::{Duration, Instant};

use crate::geometry::{Point, Rect};

/// How many times at most an app is read for one look, if something in its
/// pages moves meanwhile. In some pages something always does.
pub const WALKS: u32 = 3;
/// How many times a page is asked, one after the other. The app answers at
/// once, with what it knew before. By its second answer it has most often
/// heard from the page.
pub const ASKS: u32 = 2;
/// For so long after a page was asked it is good enough for a single element
/// where the app says that it is.
pub const LAST: Duration = Duration::from_millis(20);
/// How many pages of an app are asked, at most.
const MOST: usize = 4;
/// For how many things in them it is looked up again where they are.
const MARKS: usize = 5;

/// An element of an app, as it was read.
#[derive(Clone, Debug)]
pub struct Told<E> {
    pub element: E,
    /// What it is in. That was read before it.
    pub parent: Option<u32>,
    /// Is it a page?
    pub page: bool,
    pub place: Option<Rect>,
}

/// The pages that an app shows, and where some of what is in them was.
#[derive(Clone, Debug)]
pub struct Pages<E> {
    /// Each page, and the middle of it.
    pages: Vec<(E, Point)>,
    marks: Vec<(E, Rect)>,
}

impl<E: Clone + PartialEq> Pages<E> {
    /// Those of an app that was read. A page in a page is no other one.
    pub fn of(app: impl IntoIterator<Item = Told<E>>) -> Option<Self> {
        let (mut pages, mut inside) = (Vec::new(), Vec::new());
        let mut in_page = Vec::new();
        for told in app {
            let up = told.parent.and_then(|p| in_page.get(p as usize));
            let within = up.is_some_and(|within| *within);
            in_page.push(within || told.page);
            let Some(place) = told.place.filter(|r| !r.is_empty()) else {
                continue;
            };
            if within {
                inside.push((told.element, place));
            } else if told.page {
                pages.push((told.element, place.center()));
            }
        }
        pages.truncate(MOST);
        let last = inside.len().checked_sub(1).filter(|_| !pages.is_empty())?;
        let mut some: Vec<usize> = (0..MARKS).map(|k| k * last / (MARKS - 1)).collect();
        some.dedup();
        let marks = some.into_iter().map(|i| inside[i].clone()).collect();
        Some(Self { pages, marks })
    }

    /// Each page, and the point to ask it about.
    pub fn pages(&self) -> &[(E, Point)] {
        &self.pages
    }

    /// Some of what is in them, and where that was.
    pub fn marks(&self) -> &[(E, Rect)] {
        &self.marks
    }

    /// Is something elsewhere that `was` there when the app was read?
    pub fn has_moved(was: &Rect, now: &Rect) -> bool {
        !now.approx_eq(was, 0.5)
    }
}

/// The pages of each app, by what `A` names it, as they were last seen, and
/// when they were asked.
#[derive(Debug)]
pub struct Shown<A, E>(HashMap<A, (Pages<E>, Instant)>);

impl<A, E> Default for Shown<A, E> {
    fn default() -> Self {
        Self(HashMap::new())
    }
}

impl<A: Eq + Hash, E: Clone + PartialEq> Shown<A, E> {
    /// The pages of `app` are `now` these. Do they have to be asked, as they
    /// are others than before, or elsewhere?
    pub fn are(&mut self, app: A, now: &Pages<E>) -> bool {
        if self.0.len() > 256 {
            self.0.clear();
        }
        match self.0.get_mut(&app).filter(|(p, _)| p.pages == now.pages) {
            Some((before, _)) => {
                before.marks.clone_from(&now.marks);
                false
            }
            None => {
                self.0.insert(app, (now.clone(), Instant::now()));
                true
            }
        }
    }

    /// Those of `app` to ask now: none, if they were asked within `fresh`.
    pub fn to_ask(&mut self, app: &A, fresh: Duration) -> Option<Pages<E>> {
        let (pages, asked) = self.0.get_mut(app)?;
        if !fresh.is_zero() && asked.elapsed() < fresh {
            return None;
        }
        *asked = Instant::now();
        Some(pages.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pages are asked in their middle, and what is looked up again is spread
    /// over all that is in them.
    #[test]
    fn the_pages_of_an_app_and_some_of_what_is_in_them() {
        let read = |app: &[(bool, Option<u32>, Rect)]| {
            let told = |(element, (page, parent, place)): (usize, &(bool, Option<u32>, Rect))| {
                let (page, parent, place) = (*page, *parent, Some(*place));
                Told {
                    element,
                    parent,
                    page,
                    place,
                }
            };
            Pages::of(app.iter().enumerate().map(told))
        };
        let none = Rect::default();
        let at = |y: f64| Rect::new(10.0, y, 100.0, 20.0);
        let window = (false, Some(0), Rect::new(0.0, 0.0, 800.0, 600.0));
        let page = (true, Some(1), Rect::new(0.0, 100.0, 800.0, 500.0));
        let mut app = vec![(false, None, none), window, (false, Some(1), at(5.0)), page];
        // A page with nothing in it, and no page: nothing to go by.
        assert!(read(&app).is_none());
        assert!(read(&app[..3]).is_none());
        // A page in the page, twenty things in both, and one of no size.
        app.push((true, Some(3), Rect::new(50.0, 150.0, 200.0, 200.0)));
        app.extend((0..20).map(|i| (false, Some(3 + i % 2), at(f64::from(i) * 30.0))));
        app.push((false, Some(3), none));
        let found = read(&app).unwrap();
        assert_eq!(found.pages(), [(3, Point::new(400.0, 350.0))]);
        let marks: Vec<usize> = found.marks().iter().map(|(e, _)| *e).collect();
        assert_eq!(marks, [4, 9, 14, 19, 24]);
        let few = read(&app[..6]).unwrap();
        assert_eq!(few.marks().len(), 2);

        let (now, later) = (Duration::ZERO, Duration::from_secs(60));
        let mut shown = Shown::default();
        assert!(shown.to_ask(&"Chrome", now).is_none());
        assert!(shown.are("Chrome", &found));
        assert!(shown.to_ask(&"Chrome", later).is_none());
        assert!(shown.to_ask(&"Chrome", now).is_some());
        assert!(shown.to_ask(&"Slack", now).is_none());
        // What is in the page has scrolled, and it is still the same page.
        app[4].2 = at(-40.0);
        assert!(!shown.are("Chrome", &read(&app).unwrap()));
        let marks = shown.to_ask(&"Chrome", now).unwrap().marks;
        assert_eq!(marks[0], (4, at(-40.0)));
        // It has another place: the window is smaller now.
        app[3].2 = Rect::new(0.0, 100.0, 800.0, 300.0);
        assert!(shown.are("Chrome", &read(&app).unwrap()));
    }
}
