//! Which one of several a step is for, by what its row says ([`crate::rows`]).
//!
//! That is read before the step is done, and once more after a person was asked
//! about it: the same button may be another row's by then.

use std::pin::Pin;
use std::task::Poll;

use super::*;
use crate::platform::PlatformFuture;
use crate::rows::{has_letters, heading_over, may_go_on, went_on};

/// How far (in points) something may be from where it was beside the target, and
/// count as there.
const THERE: f64 = 2.0;

/// Something beside the target of a step.
#[derive(Clone, Debug)]
struct Mark {
    handle: NativeHandle,
    role: Role,
    label: String,
    at: Point,
    /// It comes before the target. What belongs to the next row comes after it,
    /// where the app tells of no rows.
    before: bool,
    /// How many on the screen were called so.
    times: usize,
}

impl Mark {
    fn is(&self, role: &Role, label: &str) -> bool {
        self.role == *role && label_key(&self.label) == label_key(label)
    }
}

/// What tells the target of a step from the others of its name, by the look that
/// the step was planned on.
#[derive(Clone, Debug)]
pub(super) struct Which {
    target: Element,
    marks: Vec<Mark>,
    /// There are others. Else the mark is the heading over it.
    several: bool,
}

/// What comes of all of these, read at the same time.
async fn all_of<T>(reads: Vec<PlatformFuture<'_, T>>) -> Vec<PlatformResult<T>> {
    let mut reads: Vec<_> = reads.into_iter().map(|read| (read, None)).collect();
    std::future::poll_fn(|cx| {
        for (read, out) in reads.iter_mut().filter(|(_, out)| out.is_none()) {
            if let Poll::Ready(r) = Pin::as_mut(read).poll(cx) {
                *out = Some(r);
            }
        }
        match reads.iter().all(|(_, out)| out.is_some()) {
            true => Poll::Ready(()),
            false => Poll::Pending,
        }
    })
    .await;
    reads.into_iter().filter_map(|(_, out)| out).collect()
}

impl Engine {
    /// What tells the target `t` of a step from the others of its name. `None`, if
    /// it is the only one, or nothing tells that. If a person is to be `asked`
    /// about the step, the heading over the only one tells what it is about.
    pub(super) fn which(&self, action: &Action, t: &Resolved, asked: bool) -> Option<Which> {
        if matches!(action, Action::Scroll { .. } | Action::Highlight { .. }) {
            return None;
        }
        let live = t.live.as_ref()?;
        let reg = self.registry.lock().unwrap_or_else(|e| e.into_inner());
        let screen = reg.current()?;
        let all = &screen.elements;
        let planned = action.target().and_then(|t| t.element);
        let planned = planned.filter(|t| t.generation == screen.generation);
        let is_it = |e: &Element| {
            e.source == t.source
                && e.identity != 0
                && e.identity == live.identity
                && e.role == live.role
                && label_key(&e.label) == label_key(&live.label)
        };
        let i = match planned {
            Some(token) => token.index as usize,
            None => all.iter().position(is_it)?,
        };
        let target = all.get(i)?.clone();
        let here = |k: usize| all[k].source == target.source;
        let beside = crate::rows::beside(all, i, here);
        let several = beside.is_some();
        let marks = match beside {
            Some(beside) => beside.telling,
            None if asked && target.role != Role::MenuItem => vec![heading_over(all, i)?],
            None => return None,
        };
        let times = |e: &Element| {
            let same = |o: &&Element| {
                o.source == e.source
                    && o.role == e.role
                    && label_key(&o.label) == label_key(&e.label)
            };
            all.iter().filter(same).count()
        };
        let mark = |k: &usize| {
            let e = &all[*k];
            Some(Mark {
                handle: reg.handle_of(e)?,
                role: e.role.clone(),
                label: e.label.clone(),
                at: Point::new(e.frame.x, e.frame.y),
                before: *k < i,
                times: times(e),
            })
        };
        let marks: Vec<Mark> = marks.iter().filter_map(mark).collect();
        (!marks.is_empty()).then_some(Which {
            target,
            marks,
            several,
        })
    }

    /// What is beside the target of a step, which is read again as `live`, of all
    /// that told `which` one it is. An error, if it is another one by now.
    ///
    /// The number of a download may go on meanwhile. Then something else still has
    /// to tell which one it is, that nothing else on the screen is called.
    pub(super) async fn beside(
        &self,
        live: &LiveElement,
        which: &Which,
    ) -> Result<Vec<String>, StepError> {
        let source = which.target.source;
        let app = self.backend(source).ok_or(StepError::NoBackend(source))?;
        let reads = which.marks.iter().map(|m| app.read_live(m.handle));
        let now = all_of(reads.collect()).await;
        let went = (
            live.frame.x - which.target.frame.x,
            live.frame.y - which.target.frame.y,
        );
        let there = |m: &Mark, l: &LiveElement| {
            let place = Point::new(l.frame.x - went.0, l.frame.y - went.1);
            m.is(&l.role, &l.label) && place.distance(m.at) <= THERE
        };
        let same = |(m, now): (&Mark, &PlatformResult<LiveElement>)| {
            now.as_ref().is_ok_and(|l| there(m, l))
        };
        // What goes on by itself is not for somebody to approve.
        let says = |kept: Vec<&Mark>| -> Vec<String> {
            let stays = |m: &&Mark| !may_go_on(&m.label);
            let some = kept.iter().any(stays);
            let kept = kept.iter().filter(|m| !some || stays(m));
            kept.map(|m| m.label.clone()).collect()
        };
        if which.marks.iter().zip(&now).all(same) {
            return Ok(says(which.marks.iter().collect()));
        }

        let parts = self.raw_snapshot().await?;
        let is = |e: &RawElement, role: &Role, label: &str, identity: u64, frame: &Rect| {
            e.role == *role
                && label_key(&e.label) == label_key(label)
                && match identity {
                    0 => e.frame.approx_eq(frame, THERE),
                    id => e.identity == id,
                }
        };
        let find = |p: &RawSnapshot| {
            let t = &which.target;
            let was = |e: &RawElement| is(e, &t.role, &t.label, t.identity, &live.frame);
            let now = |e: &RawElement| is(e, &live.role, &live.label, live.identity, &live.frame);
            let all = &p.elements;
            all.iter()
                .position(was)
                .or_else(|| all.iter().position(now))
        };
        let parts = parts.iter().filter(|p| p.source == source);
        let found = parts
            .into_iter()
            .find_map(|p| Some((&p.elements, find(p)?)));
        let (all, n) = found.ok_or_else(no_longer_there)?;
        let row = crate::rows::beside(all, n, |_| true).map(|b| b.row);
        // If the others are gone, all there is.
        let row = row.unwrap_or_else(|| (0..all.len()).collect());
        let times = |m: &Mark| all.iter().filter(|e| m.is(&e.role, &e.label)).count();
        let (mut kept, mut ran_on) = (Vec::new(), None);
        for (m, now) in which.marks.iter().zip(&now) {
            let mut its = row.iter().filter(|k| (**k < n) == m.before);
            if its.clone().any(|k| m.is(&all[*k].role, &all[*k].label)) {
                kept.push(m);
                continue;
            }
            let gone = || format!("{:?} is not beside it any more", truncate(&m.label, 40));
            if its.any(|k| all[*k].role == m.role && went_on(&m.label, &all[*k].label)) {
                ran_on = Some(gone());
                continue;
            }
            let other = now.as_ref().ok().filter(|l| l.role == m.role);
            let other = other.filter(|l| has_letters(&l.label) && !m.is(&l.role, &l.label));
            match other {
                Some(l) => {
                    return Err(StepError::Shifted(format!(
                        "{:?} beside it became {:?}",
                        truncate(&m.label, 40),
                        truncate(&l.label, 40)
                    )));
                }
                None if which.several => return Err(StepError::Shifted(gone())),
                None => {}
            }
        }
        let holds = |m: &&Mark| m.times == 1 && times(m) == 1 && has_letters(&m.label);
        if let Some(gone) = ran_on.filter(|_| which.several && !kept.iter().any(holds)) {
            return Err(StepError::Shifted(gone));
        }
        Ok(says(kept))
    }
}
