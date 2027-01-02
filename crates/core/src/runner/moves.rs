//! A page that moves while the steps of a plan are done.
//!
//! A scroll is done when it is sent, and the page shows it later: whoever looks
//! before that plans the next steps on the old view. And a page that is filled
//! in takes back a hint here and asks for more there, so that the fields after
//! that are in another place, or made anew, when it is their turn.

use super::*;

/// How long an app may take to show anything of a scroll, and then to come to
/// rest: browsers glide. At the end of a page nothing moves. How often to look,
/// and how many looks in a row find a page that rests where it was.
const SCROLL_SHOWS_WITHIN: Duration = Duration::from_millis(500);
const SCROLL_RESTS_WITHIN: Duration = Duration::from_millis(600);
const SCROLL_LOOK: Duration = Duration::from_millis(25);
const SCROLL_RESTS_FOR: u32 = 3;
/// The same, if it has not come as far as it was to go: it may be at its end,
/// or have so much to draw that it stands still on its way.
const SCROLL_HALTS_FOR: u32 = 8;
/// An app that goes this share of the way went all of it.
const ALL_THE_WAY: f64 = 0.9;

/// How many things in it tell whether it was scrolled. One alone may be in a
/// bar that stays at the top.
const LANDMARKS: usize = 5;

/// What is this many times less high than the window is something in what is
/// scrolled, and not that itself.
const SMALL: f64 = 4.0;

/// Of something that is cut off, this much is enough to go to with the pointer,
/// or all of it if it is no larger.
const ENOUGH: f64 = 8.0;

/// Where in that, as shares of it. A window may hang out of the screen.
const IN_IT: [(f64, f64); 9] = [
    (0.5, 0.5),
    (0.5, 0.2),
    (0.2, 0.5),
    (0.8, 0.5),
    (0.5, 0.8),
    (0.2, 0.2),
    (0.8, 0.2),
    (0.2, 0.8),
    (0.8, 0.8),
];

/// A line is narrower than this.
const LINE: f64 = 2.0;

/// Something in what is to be scrolled, where that was before, and where it is.
pub(super) struct Landmark {
    source: ElementSource,
    handle: NativeHandle,
    was: Rect,
    at: Rect,
}

impl Landmark {
    fn new(source: ElementSource, handle: NativeHandle, at: Rect) -> Self {
        Self {
            source,
            handle,
            was: at,
            at,
        }
    }

    /// How far it has come, to the side or up and down.
    fn went(&self) -> f64 {
        let (from, to) = (self.was.center(), self.at.center());
        (to.x - from.x).abs().max((to.y - from.y).abs())
    }
}

/// How far a scroll is to go, if an app goes so far for one `click` of the
/// wheel: that turns by whole ones in some places.
pub(super) fn goes(dx: i32, dy: i32, click: Option<f64>) -> f64 {
    let far = f64::from(dx.unsigned_abs().max(dy.unsigned_abs()));
    let clicks = |click: f64| (far / click).round().max(1.0) * click;
    click
        .filter(|c| *c > 0.0)
        .map_or(far, |c| clicks(c).min(far))
}

/// Some of `all` that is within `area`, from the top to the bottom, without what
/// is nearly as high as that. Nothing is in something small: then that `itself`.
fn some_within(
    all: impl Iterator<Item = (NativeHandle, Rect)>,
    area: Rect,
    itself: NativeHandle,
) -> Vec<NativeHandle> {
    let mut high = 0.0_f64;
    let all = all.inspect(|(_, frame)| high = high.max(frame.h));
    let mut its: Vec<(NativeHandle, Rect)> = all
        .filter(|(_, f)| !is_a_line(f) && f.h * 2.0 < area.h && area.contains(f.center()))
        .collect();
    its.sort_by(|(_, a), (_, b)| a.center().y.total_cmp(&b.center().y));
    let last = its.len().saturating_sub(1);
    let mut some: Vec<usize> = (0..LANDMARKS).map(|k| k * last / (LANDMARKS - 1)).collect();
    some.dedup();
    let some: Vec<NativeHandle> = some.iter().filter_map(|i| Some(its.get(*i)?.0)).collect();
    match some.is_empty() && area.h > 0.0 && area.h * SMALL < high {
        true => vec![itself],
        false => some,
    }
}

/// What to call `l`, which is known.
fn the(l: &LiveElement) -> String {
    match l.label.trim().is_empty() {
        true => format!("the {}", l.role.as_str().replace('_', " ")),
        false => called(l),
    }
}

/// Chromium on a Mac has a line, at the edge of what scrolls, for each thing that
/// is out of sight there. It stays when the rest moves.
fn is_a_line(f: &Rect) -> bool {
    f.w < LINE || f.h < LINE
}

/// Is it there to hold what somebody fills in or chooses?
fn holds_an_answer(role: &Role) -> bool {
    role.is_text_input()
        || role.is_number_box()
        || controls::of_a_date(role)
        || matches!(
            role,
            Role::CheckBox | Role::RadioButton | Role::PopUpButton | Role::Slider
        )
}

/// Does the step fill something in, or press it? A right-click opens a menu.
fn fills_in_or_presses(action: &Action) -> bool {
    match action {
        Action::SetValue { .. } | Action::Type { .. } | Action::FocusOrClick { .. } => true,
        Action::Click { .. } | Action::Press { .. } => presses(action) && !right_clicks(action),
        _ => false,
    }
}

/// Does the step, done `on` this, only fill something in? It does not lead on to
/// another part of the app then, which may ask for something of the same name.
pub(super) fn only_fills_in(action: &Action, on: Option<&LiveElement>) -> bool {
    match action {
        Action::SetValue { .. } | Action::Focus { .. } => true,
        Action::Type { text, .. } => !text.contains(['\n', '\r']),
        Action::Key { combo, .. } => combo.key == Key::Named(NamedKey::Tab),
        a => fills_in_or_presses(a) && on.is_some_and(|l| holds_an_answer(&l.role)),
    }
}

/// So is what `t` says of the element `l` right?
fn is_what_it_says(t: &Target, l: &LiveElement) -> bool {
    let (is, want) = (label_key(&l.label), t.label.as_deref().map(label_key));
    want.is_none_or(|w| !w.is_empty() && label_matches(&is, &w, false))
        && t.role
            .as_deref()
            .is_none_or(|r| Role::from_name(r) == l.role)
}

impl Engine {
    /// What the ref in `t` stands for, although it is void or the element is
    /// not where it was (`e`). A scroll is for whatever part of the window it
    /// was, wherever that is now. And what a step fills in may be somewhere else,
    /// or another object, once earlier steps of the plan have filled in something
    /// else ([`Self::moved_or_anew`]). For a button that is not enough: it may do
    /// something else by now. The first step of a plan is another matter
    /// ([`Self::as_it_was`]).
    pub(super) async fn still_there(
        &self,
        run: &mut Run,
        action: &Action,
        t: &Target,
        e: &StepError,
    ) -> Option<Resolved> {
        let void = matches!(e, StepError::Token(TokenError::Invalidated { .. }));
        let token = t
            .element
            .filter(|_| void || matches!(e, StepError::Shifted(_)))?;
        let (source, live) = match action {
            Action::Scroll { .. } => self.same_object(token).await?,
            a if fills_in_or_presses(a) => match self.moved_or_anew(run, token).await {
                Some(one) => one,
                None => self.as_it_was(run, token).await?,
            },
            _ => return None,
        };
        if !is_what_it_says(t, &live) {
            return None;
        }
        run.amid = Some(e.clone());
        Some(controls::found(source, live))
    }

    /// Where a drag goes `to`, after its page was scrolled to what is dragged: the
    /// same object is not where it was (`e`) then.
    pub(super) async fn moved_along(&self, to: &Target, e: &StepError) -> Option<Resolved> {
        let token = to.element.filter(|_| matches!(e, StepError::Shifted(_)))?;
        let (_, el, _) = self.was(token)?;
        let (source, live) = self.same_object(token).await?;
        let same = label_key(&live.label) == label_key(&el.label);
        (same && is_what_it_says(to, &live)).then(|| controls::found(source, live))
    }

    /// What `token` stood for when the screen was last looked at.
    pub(super) fn was(
        &self,
        token: ElementToken,
    ) -> Option<(Arc<Snapshot>, Element, NativeHandle)> {
        let reg = self.registry.lock().unwrap_or_else(|e| e.into_inner());
        let (el, handle) = reg.known(token)?;
        Some((reg.current()?, el, handle))
    }

    /// The same object with the same role, wherever it is now.
    async fn same_object(&self, token: ElementToken) -> Option<(ElementSource, LiveElement)> {
        let (_, el, handle) = self.was(token)?;
        let live = self.backend(el.source)?.read_live(handle).await.ok()?;
        (live.role == el.role && live.identity == el.identity).then_some((el.source, live))
    }

    /// What `token` stood for, if it is to hold an answer and the steps of the
    /// plan so far did nothing but fill in something else. Their page may have
    /// moved it then, or made it anew
    /// ([`SnapshotRegistry::moved_or_anew`]). One of the same name may be another
    /// one all the same: it is not taken while the one that was meant is still
    /// there, out of sight, say.
    async fn moved_or_anew(
        &self,
        run: &Run,
        token: ElementToken,
    ) -> Option<(ElementSource, LiveElement)> {
        let (_, el, handle) = self.was(token)?;
        if run.led_on || !holds_an_answer(&el.role) || !run.goes_on_with(&el, false) {
            return None;
        }
        let app = self.backend(el.source)?;
        // A look may end the handles of those before it.
        let itself = app.read_live(handle).await;
        let parts = self.raw_snapshot().await.ok()?;
        let (handle, identity) = {
            let reg = self.registry.lock().unwrap_or_else(|e| e.into_inner());
            let (_, now) = reg.moved_or_anew(token, &parts)?;
            (now.handle, now.identity)
        };
        let is_it = |l: &LiveElement, identity: u64| {
            l.identity == identity
                && l.role == el.role
                && label_key(&l.label) == label_key(&el.label)
        };
        let gone = match &itself {
            Ok(l) => !is_it(l, el.identity),
            Err(e) => *e == PlatformError::ElementGone,
        };
        if identity != el.identity && !gone {
            return None;
        }
        let live = app.read_live(handle).await.ok()?;
        is_it(&live, identity).then_some((el.source, live))
    }

    /// What `token` stood for, if no step has come between the look and this one
    /// and the screen changed of its own accord, but not about that. Either
    /// something else did, such as a clock ([`SnapshotRegistry::untouched`]), or
    /// a web page has pushed it aside ([`SnapshotRegistry::pushed_along`]). What
    /// the last step used may itself be why the screen changes, only later.
    async fn as_it_was(
        &self,
        run: &Run,
        token: ElementToken,
    ) -> Option<(ElementSource, LiveElement)> {
        let (screen, el, handle) = self.was(token)?;
        let again = {
            let used = self.used.lock().unwrap_or_else(|e| e.into_inner());
            used.contains(&(el.source, el.identity)) && !screen.is_key(&el)
        };
        if run.inputs > 0 || again || el.label.trim().is_empty() {
            return None;
        }
        let parts = self.raw_snapshot().await.ok()?;
        let (handle, unseen) = {
            let reg = self.registry.lock().unwrap_or_else(|e| e.into_inner());
            match reg.untouched(token, &parts) {
                Some((_, handle)) => (handle, Vec::new()),
                None => (handle, reg.pushed_along(token, &parts)?),
            }
        };
        let app = self.backend(el.source)?;
        let is_it = |e: &Element, l: &LiveElement| l.identity == e.identity && l.role == e.role;
        let called = |e: &Element, l: &LiveElement| label_key(&l.label) == label_key(&e.label);
        // A row may go by the text in it, and has no name then where only its
        // edge is in sight. That text is looked at as well.
        let half = |e: &Element, l: &LiveElement| {
            matches!(e.role, Role::Row | Role::Cell) && l.label.trim().is_empty()
        };
        for (e, handle) in &unseen {
            let now = app.read_live(*handle).await.ok()?;
            if !is_it(e, &now) || !called(e, &now) && !half(e, &now) {
                return None;
            }
        }
        let live = app.read_live(handle).await.ok();
        let live = live.filter(|l| is_it(&el, l) && called(&el, l))?;
        Some((el.source, live))
    }

    /// What cuts off what is in it, around `l` and up to its window, each with
    /// where it was at the last look. A long list may be what scrolls, and has
    /// all of its rows in it if not. A menu hangs out of its window, and so do
    /// the entries of a box to choose from, which has a list for them. In a
    /// page, a menu or a dialog is a part of that.
    fn edges(&self, source: ElementSource, l: &LiveElement) -> Vec<(NativeHandle, Rect)> {
        let reg = self.registry.lock().unwrap_or_else(|e| e.into_inner());
        let Some(screen) = reg.current().filter(|_| l.identity != 0) else {
            return Vec::new();
        };
        let around = |e: &Element| e.parent.and_then(|p| screen.get(p));
        let its = |e: &&Element| e.source == source && e.identity == l.identity;
        let first = screen.elements.iter().find(its).and_then(around);
        let all: Vec<_> = std::iter::successors(first, |e| around(e)).collect();
        let page = all.iter().rposition(|e| e.role == Role::WebArea);
        let (mut edges, mut lists) = (Vec::new(), Vec::new());
        for (i, e) in all.into_iter().enumerate() {
            let in_page = page.is_some_and(|p| i < p);
            let window = is_a_window(&e.role) && !in_page;
            let hangs = match e.role {
                Role::ComboBox | Role::PopUpButton => true,
                _ => is_layer(&e.role) && !window && !in_page,
            };
            if hangs {
                lists.clear();
                break;
            }
            if matches!(e.role, Role::List | Role::Table) {
                lists.extend(reg.handle_of(e).map(|h| (h, e.frame)));
            }
            if window || matches!(e.role, Role::WebArea | Role::ScrollArea) {
                edges.extend(reg.handle_of(e).map(|h| (h, e.frame)));
            }
            if window {
                break;
            }
        }
        edges.extend(lists);
        edges
    }

    /// Why the pointer cannot meet `t` at its place: no screen shows that, its app
    /// says that it is out of sight, or what it is in ends before it. Where the
    /// app says that `t` is there, it is. Not each one tells right how large all
    /// around it is.
    pub(super) async fn unseen(&self, t: &Resolved) -> Option<StepError> {
        let at = t.place()?;
        let hidden = || StepError::OutOfSight(t.live.as_ref().map_or("it".into(), the));
        match self.input.backend().reaches(at) {
            Ok(()) => {}
            Err(PlatformError::OffScreen { .. }) => return Some(hidden()),
            Err(e) => return Some(e.into()),
        }
        let live = t.live.as_ref().filter(|_| t.source != ElementSource::Cdp)?;
        let app = self.backend(t.source)?;
        if is_a_line(&live.frame) || matches!(app.out_of_sight(live.handle).await, Ok(true)) {
            return (!self.is_there(t, at).await).then(hidden);
        }
        for (handle, then) in self.edges(t.source, live) {
            if then.contains(at) {
                continue;
            }
            // It may have been moved since, or made larger.
            let now = app.read_live(handle).await.ok()?.frame;
            if !now.is_empty() && !now.contains(at) {
                return (!self.is_there(t, at).await).then(hidden);
            }
        }
        None
    }

    /// Does the app say that `t`, or something in it, is at `at`?
    async fn is_there(&self, t: &Resolved, at: Point) -> bool {
        let (Some(live), Ok(Some(hit))) = (&t.live, self.primary.hit_test(at).await) else {
            return false;
        };
        let is_it = |h: &Holder| h.identity != 0 && h.identity == live.identity;
        let all = self.holders(t.source, &hit).await;
        same_thing(&hit, live) || all.is_some_and(|all| all.iter().any(is_it))
    }

    /// A place in what is in view of `t`, if that is enough to go to: its
    /// middle, or the first of some others that a screen shows.
    async fn rest_of(&self, t: &Resolved) -> Option<Point> {
        let (live, app) = (t.live.as_ref()?, self.backend(t.source)?);
        let mut seen = live.frame;
        for (handle, _) in self.edges(t.source, live) {
            let edge = app.read_live(handle).await.ok()?.frame;
            if !edge.is_empty() {
                seen = seen.intersection(&edge)?;
            }
        }
        let enough = |has: f64, all: f64| has >= ENOUGH.min(all) && has >= LINE;
        if !enough(seen.w, live.frame.w) || !enough(seen.h, live.frame.h) {
            return None;
        }
        let place = |(x, y)| Point::new(seen.x + seen.w * x, seen.y + seen.h * y);
        let reaches = |p: &Point| self.input.backend().reaches(*p).is_ok();
        IN_IT.into_iter().map(place).find(reaches)
    }

    /// `t`, an element of an app that the pointer may go to, at a place where it
    /// is to be seen. It was when the step was planned, and may have been pushed
    /// out of view since. The pointer goes to what is left of it there. Else its
    /// app is asked to bring it back, and once more if it is then under
    /// something that stays at the edge of the page. Not for a scroll: that
    /// starts from what the screen shows.
    pub(super) async fn in_sight(
        &self,
        run: &Run,
        index: usize,
        action: &Action,
        t: Resolved,
    ) -> Result<Resolved, StepEnd> {
        let Some(live) = &t.live else {
            return Ok(t);
        };
        // A place in it that was pointed at is on the screen.
        let pointed_at = t.point.distance(live.frame.center()) > 1.0;
        if pointed_at || self.unseen(&t).await.is_none() {
            return Ok(t);
        }
        let scrolls = matches!(action, Action::Scroll { .. });
        if let Some(point) = self.rest_of(&t).await {
            let rest = Resolved { point, ..t.clone() };
            let seen = || async { self.unseen(&rest).await.is_none() };
            if scrolls || seen().await && self.landing(rest.clone()).await.is_ok() {
                return Ok(rest);
            }
        }
        if scrolls {
            // The app may do that without the pointer, wherever it is.
            return Ok(t);
        }
        let mut t = t;
        for clear in [false, true] {
            self.wait_resumed(run, index).await?;
            if run.cancel.is_cancelled() {
                let cause = self.abort_cause(run);
                return Err(StepEnd::Stop(BatchStatus::Aborted { cause }));
            }
            let (Some(live), Some(app)) = (&t.live, self.backend(t.source)) else {
                break;
            };
            let mark = Landmark::new(t.source, live.handle, live.frame);
            if !matches!(app.bring_into_view(live.handle, clear).await, Ok(true)) {
                continue;
            }
            self.has_scrolled(run, vec![mark], 0.0).await;
            let now = app.read_live(live.handle).await;
            let now = now.map_err(|e| refused(index, e.into()))?;
            if now.identity != live.identity || now.firewall_info() != live.firewall_info() {
                let e = format!("{} is another one now", the(live));
                return Err(refused(index, StepError::Shifted(e)));
            }
            t = Resolved {
                point: now.frame.center(),
                live: Some(now),
                ..t
            };
            let seen = self.unseen(&t).await.is_none();
            if seen && (clear || self.landing(t.clone()).await.is_ok()) {
                return Ok(t);
            }
        }
        match self.unseen(&t).await {
            Some(e) => Err(refused(index, e)),
            None => Ok(t),
        }
    }

    /// Some of what is in `t`, from the top to the bottom, and where it is now.
    /// A scroll can also be aimed at something small, such as a link in a page:
    /// that moves along.
    pub(super) async fn landmarks(&self, run: &Run, t: &Resolved) -> Vec<Landmark> {
        let (Some(live), Some(app)) = (t.live.as_ref(), self.backend(t.source)) else {
            return Vec::new();
        };
        let inside = match &run.looked {
            Some(parts) => {
                let its = parts.iter().filter(|p| p.source == t.source);
                let all = its.flat_map(|p| &p.elements).map(|e| (e.handle, e.frame));
                some_within(all, live.frame, live.handle)
            }
            None => {
                let reg = self.registry.lock().unwrap_or_else(|e| e.into_inner());
                let Some(screen) = reg.current() else {
                    return Vec::new();
                };
                let its = screen.elements.iter().filter(|e| e.source == t.source);
                let all = its.filter_map(|e| Some((reg.handle_of(e)?, e.frame)));
                some_within(all, live.frame, live.handle)
            }
        };
        let mut marks = Vec::new();
        for handle in inside {
            let now = tokio::select! {
                biased;
                () = run.cancel.cancelled() => break,
                now = app.read_live(handle) => now,
            };
            match now {
                Ok(l) => marks.push(Landmark::new(t.source, handle, l.frame)),
                // It has no time for any of them.
                Err(PlatformError::Timeout(_)) => break,
                Err(_) => {}
            }
        }
        marks
    }

    /// Wait until any of `marks` is elsewhere, or gone, and then until they
    /// rest. They were to go so `far`.
    pub(super) async fn has_scrolled(&self, run: &Run, mut marks: Vec<Landmark>, far: f64) {
        if marks.is_empty() {
            return;
        }
        let (mut moved, mut rests) = (false, 0);
        let mut end = Instant::now() + SCROLL_SHOWS_WITHIN;
        while Instant::now() < end {
            let next = Instant::now() + SCROLL_LOOK;
            tokio::select! {
                biased;
                () = run.cancel.cancelled() => return,
                () = tokio::time::sleep_until(next) => {}
            }
            let moves = tokio::select! {
                biased;
                () = run.cancel.cancelled() => return,
                moves = self.move_on(&mut marks) => moves,
            };
            if !moves {
                rests += 1;
                let there = |m: &Landmark| m.went() >= far * ALL_THE_WAY;
                let rested = match marks.is_empty() || marks.iter().any(there) {
                    true => SCROLL_RESTS_FOR,
                    false => SCROLL_HALTS_FOR,
                };
                match moved && rests >= rested {
                    true => return,
                    false => continue,
                }
            }
            rests = 0;
            if !moved {
                moved = true;
                end = Instant::now() + SCROLL_RESTS_WITHIN;
            }
        }
    }

    /// Is any of `marks` somewhere else than before, or gone? They have their
    /// new places then. None is left if their app has no time to tell.
    async fn move_on(&self, marks: &mut Vec<Landmark>) -> bool {
        let before = marks.len();
        let mut moved = false;
        let mut still = Vec::new();
        for mut m in marks.drain(..) {
            let Some(app) = self.backend(m.source) else {
                continue;
            };
            match app.read_live(m.handle).await {
                Ok(l) => {
                    moved |= !l.frame.approx_eq(&m.at, 0.5);
                    m.at = l.frame;
                    still.push(m);
                }
                Err(PlatformError::Timeout(_)) => return false,
                Err(_) => {}
            }
        }
        moved |= still.len() < before;
        *marks = still;
        moved
    }
}

#[cfg(test)]
mod tests;
