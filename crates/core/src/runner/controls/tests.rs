use std::collections::VecDeque;
use std::sync::OnceLock;
use std::sync::atomic::AtomicUsize;

use super::*;
use crate::gate::{DenyAllGate, Scripted, ScriptedGate};
use crate::input::recording::RecordingInput;
use crate::platform::{MouseEvent, MouseEventKind, PlatformFuture};

/// How a browser, or a toolkit, has a form.
#[derive(Clone, Copy)]
struct Ways {
    list: Role2,
    /// What comes of a value for the list or a box.
    set: Told,
    /// Its controls take a press. Else only a click does it.
    presses: bool,
    /// How long the list is still there once an entry of it was pressed. For
    /// good, if there is none.
    closes: Option<Duration>,
    /// How long the list takes to open. Never, if there is none.
    opens: Option<Duration>,
    /// Somebody has opened it before.
    is_open: bool,
    /// It opens below what is in view.
    away: bool,
    /// What its entries are.
    entries: Role3,
    /// The key to close it does nothing to it.
    stubborn: bool,
    /// Something else comes when it is opened, and stays: a hint, or the rows
    /// of a table.
    brings: Option<Role3>,
    /// A box that is pressed stays as it was.
    stuck: bool,
    /// The parts of a date take the focus. Else only a click does it.
    focuses: bool,
    /// The focus goes on to the next part by itself.
    goes_on: bool,
    /// Keys do nothing in them.
    deaf: bool,
    /// They tell nothing as long as they are empty, as in Firefox on Windows.
    blank: bool,
    /// The page empties the first of them again once all are there.
    undoes: bool,
    /// They are of a date, or of a time.
    parts: Parts,
    /// Something comes after the last of them, and the page hears of it only
    /// once that has lost the focus.
    ends: bool,
    /// So far one arrow key moves the slider.
    step: f64,
    /// So long the page does not get to the keys once that has the focus.
    busy: Duration,
    /// The slider tells "50 of 100".
    in_words: bool,
    /// And the number beside it.
    beside: bool,
    /// The page is a chat's.
    chat: bool,
    /// Its editor puts back what it did not do itself.
    puts_back: bool,
    /// Others take it up so much later, and add it to what was typed by then.
    /// (Or [`WITH_THE_NEXT_LETTER`].)
    takes_up: Option<Duration>,
    /// The page hears of what is put in there, but only one line can be.
    one_line: bool,
    /// The browser is Safari, which puts a text in as if it was typed. (This one
    /// is strict: an editor that a key has emptied loses what is typed before it
    /// is drawn anew.)
    safari: bool,
    /// An editor there that had a text shows none once it was given another
    /// one, as Draft.js does. Is that known of it?
    blanks: Option<bool>,
    /// How long an editor takes to draw a new line. What is typed before that
    /// goes in front of all that is there.
    draws: Duration,
    /// Or each letter of it gets a line of its own.
    tears: bool,
    /// It is a text box of the browser's own.
    plain: bool,
    /// The page adds what the box for a name gets to a list, and empties it.
    adds: bool,
    /// Or it never tells what is in it, as some do outside of a page.
    silent: bool,
    /// After so many looks nobody gets to see all that is there.
    unseen: Option<usize>,
    /// How long it takes to learn that all is selected. What is to be deleted
    /// before that stays, and the next words go in front of it.
    learns: Duration,
    /// So many of the letters that are typed after it was emptied are lost, and
    /// how often that is so.
    loses: (usize, usize),
    /// It is asked over DevTools, where a list is not opened.
    devtools: bool,
    /// The list there has its entries only once it was asked for one.
    late: bool,
    /// Another app comes to the front once this has the focus, or was pressed.
    lost: Option<u64>,
    /// The box for a number takes only what is typed, as in Firefox on a Mac:
    /// what comes of that.
    typed: Option<Told>,
    /// What that box is, and a date.
    fields: Fields,
    /// Whether its boxes say if they are on.
    boxes: Boxes,
    /// Only the edge of a date is in view, until one of its parts has the focus.
    edge: bool,
    /// Its list has the next entry where one was seen, or chooses that.
    next: Option<Next>,
    /// The box for a number goes up to that.
    most: Option<f64>,
}

impl Ways {
    fn source(&self) -> ElementSource {
        match self.devtools {
            true => ElementSource::Cdp,
            false => ElementSource::Ax,
        }
    }
}

/// [`Role`] is not `Copy`.
#[derive(Clone, Copy, PartialEq)]
enum Role2 {
    PopUp,
    Combo,
}

#[derive(Clone, Copy, PartialEq)]
enum Role3 {
    MenuItem,
    Row,
    /// Texts, in a list that a page made by itself.
    Text,
}

#[derive(Clone, Copy, PartialEq)]
enum Told {
    /// It was done, and nothing is.
    Lie,
    /// It can't be.
    No,
    /// It is a text, and there.
    Text,
}

/// What a browser has for a number, and for each part of a date.
#[derive(Clone, Copy, PartialEq)]
enum Fields {
    /// One for a number. It refuses a text.
    Mac,
    /// A text field. It says that it took any text, drops one that is no
    /// number, and tells nothing as long as it is empty.
    Windows,
    /// A text field that is only typed into, and that leaves out most letters.
    /// Those of a date are in a group of their own.
    Linux,
}

#[derive(Clone, Copy, PartialEq)]
enum Next {
    IsThere,
    IsChosen,
}

#[derive(Clone, Copy, PartialEq)]
enum Boxes {
    Tell,
    /// Once that is asked for, as in Chrome on a Mac.
    Asked,
    /// Then the page is told anew: the box is another element.
    Anew,
    Never,
}

const WITH_THE_NEXT_LETTER: Duration = Duration::from_secs(3_600);

/// Chrome and Safari on a Mac.
const MAC: Ways = Ways {
    list: Role2::PopUp,
    set: Told::Lie,
    presses: true,
    closes: Some(Duration::from_millis(610)),
    opens: Some(Duration::from_millis(30)),
    is_open: false,
    away: false,
    entries: Role3::MenuItem,
    stubborn: false,
    brings: None,
    stuck: false,
    focuses: true,
    goes_on: true,
    deaf: false,
    blank: false,
    undoes: false,
    parts: DAY,
    ends: false,
    step: 1.0,
    busy: Duration::ZERO,
    in_words: false,
    beside: false,
    chat: false,
    puts_back: false,
    takes_up: None,
    one_line: false,
    safari: false,
    blanks: None,
    draws: Duration::ZERO,
    tears: false,
    plain: false,
    adds: false,
    silent: false,
    unseen: None,
    learns: Duration::ZERO,
    loses: (0, 0),
    devtools: false,
    late: false,
    lost: None,
    typed: None,
    fields: Fields::Mac,
    boxes: Boxes::Tell,
    edge: false,
    next: None,
    most: None,
};
/// Chrome and Edge on Windows.
const WINDOWS: Ways = Ways {
    closes: None,
    entries: Role3::Row,
    fields: Fields::Windows,
    ..MAC
};
/// A page's own list, in Chrome and Safari on a Mac.
const OWN: Ways = Ways {
    list: Role2::Combo,
    set: Told::No,
    closes: Some(Duration::ZERO),
    entries: Role3::Text,
    stubborn: true,
    ..MAC
};
/// Chrome and Firefox on Linux.
const LINUX: Ways = Ways {
    list: Role2::Combo,
    set: Told::No,
    fields: Fields::Linux,
    ..MAC
};
/// GTK 4.
const CLICKED: Ways = Ways {
    list: Role2::Combo,
    set: Told::No,
    presses: false,
    ..MAC
};

const LIST: u64 = 2;
const BOX: u64 = 3;
const YES: u64 = 4;
const NO: u64 = 5;
const DATE: u64 = 6;
/// Each with its name, and how much is typed into it.
type Parts = [(u64, &'static str, usize); 3];
const DAY: Parts = [
    (7, "Month Start", 2),
    (8, "Day Start", 2),
    (9, "Year Start", 4),
];
const TIME: Parts = [
    (7, "Hours Start", 2),
    (8, "Minutes Start", 2),
    (9, "AM/PM Start", 1),
];
const SAFARIS: Parts = [(7, "hour", 2), (8, "minutes", 2), (9, "", 1)];
/// "2027. 01. 18.", in Firefox.
const KOREAN_DAY: Parts = [(7, "년", 4), (8, "월", 2), (9, "일", 2)];
/// In Korean the half of the day comes first. In Chrome, Safari, Firefox, and
/// Chrome on Windows:
const KOREAN: [Parts; 4] = [
    [
        (7, "오전/오후 Start", 1),
        (8, "시간 Start", 2),
        (9, "분 Start", 2),
    ],
    [(7, "", 1), (8, "시간", 2), (9, "분", 2)],
    [(7, IN_WORDS, 1), (8, "시간", 2), (9, "분", 2)],
    [
        (7, COUNTED_IN_WORDS, 1),
        (8, "시간 Begin", 2),
        (9, "분 Begin", 2),
    ],
];
/// Firefox shows it in words. The others count it, but on Windows only while
/// there is none.
const IN_WORDS: &str = "오전/오후";
const COUNTED_IN_WORDS: &str = "오전/오후 Begin";
const NAME: u64 = 10;
const HOURS: u64 = 11;
const VOLUME: u64 = 12;
const COLOR: u64 = 13;
const DAYS: u64 = 14;
/// An editor in the page. Only keys tell that of its text.
const BODY: u64 = 15;
/// The group that the parts of a date are in.
const WITHIN: u64 = 16;
const MENU: u64 = 20;
const ENTRIES: [&str; 6] = ["Austria", "Brazil", "Delete", "Norway", "Peru", "Ukraine"];
/// So many are in view when it opens.
const IN_VIEW: usize = 4;
/// The text field and the rows of the other app.
const OTHERS: u64 = 200;

/// The entry for a value: a page may have a number for it.
fn entry_by(value: &str) -> Option<&'static str> {
    let mut named = ENTRIES.into_iter().filter(|e| same_name(e, value));
    let numbered = || ENTRIES.get(value.parse::<usize>().ok()?).copied();
    named.next().or_else(numbered)
}

struct State {
    country: String,
    /// When the list is there, and when it is gone by itself.
    open: Option<Instant>,
    gone: Option<Instant>,
    boxed: bool,
    /// Its boxes were asked whether they are on.
    probed: bool,
    yes: bool,
    no: bool,
    parts: [String; 3],
    /// What the page has heard of them.
    date: String,
    name: String,
    added: Vec<String>,
    hours: String,
    volume: f64,
    /// What the editor shows, whether all of it is selected, and what its page
    /// knows of it.
    body: (String, bool, String),
    /// What it shows from then on.
    soon: Option<(Instant, String)>,
    /// What it takes up then.
    late: Option<(Instant, String)>,
    /// When it is drawn anew, and how many letters went in front till then.
    drawn: Option<Instant>,
    ahead: usize,
    /// When it knows what is selected.
    learnt: Option<Instant>,
    /// So many letters are to be lost, and it was emptied so often.
    loses: usize,
    emptied: usize,
    /// What was typed into the part that has the focus, since it came there.
    typed: String,
    focus: u64,
    /// What the arrow keys do to the slider, and when.
    moves: VecDeque<(Instant, f64)>,
    /// When the page gets to the next one.
    ready: Instant,
    /// The key for it is down.
    shift: bool,
    /// What was pressed or clicked.
    pressed: Vec<u64>,
    /// How often it was asked for an entry.
    asked: usize,
    /// The other app is in front, and got so many keys.
    behind: bool,
    strays: usize,
}

impl State {
    fn tell_date(&mut self) {
        if self.parts.iter().all(|p| !p.is_empty()) {
            self.date = self.parts.join("/");
        }
    }

    /// What was to come by now is there.
    fn settle(&mut self) {
        if let Some((_, text)) = self.soon.take_if(|(at, _)| *at <= Instant::now()) {
            self.body.0 = text;
        }
        if let Some((_, text)) = self.late.take_if(|(at, _)| *at <= Instant::now()) {
            self.body.2.insert_str(0, &text);
            self.body.0 = self.body.2.clone();
        }
        while let Some((at, by)) = self.moves.pop_front() {
            if at > Instant::now() {
                self.moves.push_front((at, by));
                break;
            }
            self.volume = (self.volume + by).clamp(0.0, 100.0);
        }
    }
}

struct Page {
    its: Ways,
    state: Mutex<State>,
    looks: AtomicUsize,
    input: RecordingInput,
    router: OnceLock<Arc<EventRouter>>,
}

impl Page {
    fn new(its: Ways) -> (Arc<Self>, Arc<Engine>) {
        Self::with(its, Arc::new(DenyAllGate))
    }

    fn with(its: Ways, gate: Arc<dyn ConfirmationGate>) -> (Arc<Self>, Arc<Engine>) {
        let page = Arc::new(Self {
            its,
            state: Mutex::new(State {
                country: "Austria".into(),
                open: its.is_open.then(Instant::now),
                gone: None,
                boxed: false,
                probed: false,
                yes: true,
                no: false,
                parts: Default::default(),
                date: String::new(),
                name: String::new(),
                added: Vec::new(),
                hours: String::new(),
                volume: 50.0,
                body: Default::default(),
                soon: None,
                late: None,
                drawn: None,
                ahead: 0,
                learnt: None,
                loses: 0,
                emptied: 0,
                typed: String::new(),
                focus: NAME,
                moves: VecDeque::new(),
                ready: Instant::now(),
                shift: false,
                pressed: Vec::new(),
                asked: 0,
                behind: false,
                strays: 0,
            }),
            looks: AtomicUsize::new(0),
            input: RecordingInput::default(),
            router: OnceLock::new(),
        });
        let engine = Engine::new(EngineParts {
            primary: page.clone(),
            primary_source: its.source(),
            extra: Vec::new(),
            input: page.clone(),
            overlay: None,
            audio: None,
            capture: None,
            tools: None,
            grounder: None,
            decisions: None,
            gate,
            firewall: Firewall::default(),
            config: EngineConfig::default(),
        });
        let _ = page.router.set(engine.router().clone());
        (page, engine)
    }

    fn app(&self) -> AppContext {
        AppContext {
            bundle_id: self.its.safari.then(|| "com.apple.Safari".into()),
            name: "Browser".into(),
            pid: Some(7),
            window_title: None,
            url: self.its.chat.then(|| "https://web.whatsapp.com/".into()),
        }
    }

    /// What is in the other app: a field with the focus, and a list whose rows
    /// are called as the entries are.
    fn others(&self) -> RawSnapshot {
        let rows = ENTRIES.into_iter().map(|name| (Role::Row, name));
        let all = [(Role::Window, "Other"), (Role::TextField, "Search")];
        let element = |(i, (role, label)): (usize, (Role, &str))| RawElement {
            handle: NativeHandle(OTHERS + i as u64),
            identity: OTHERS + i as u64,
            focused: role == Role::TextField,
            role,
            label: label.into(),
            value: None,
            frame: Rect::new(10.0, 40.0 * i as f64, 100.0, 20.0),
            enabled: true,
            selected: false,
            secure: false,
            parent: (i > 0).then_some(0),
        };
        RawSnapshot {
            source: self.its.source(),
            app: AppContext {
                name: "Other".into(),
                pid: Some(8),
                ..AppContext::default()
            },
            elements: all
                .into_iter()
                .chain(rows)
                .enumerate()
                .map(element)
                .collect(),
        }
    }

    fn is_behind(&self) -> bool {
        self.state.lock().unwrap().behind
    }

    fn is_open(&self) -> bool {
        let mut s = self.state.lock().unwrap();
        if s.gone.take_if(|t| *t <= Instant::now()).is_some() {
            s.open = None;
        }
        s.open.is_some_and(|t| t <= Instant::now())
    }

    fn elements(&self, all: bool) -> Vec<RawElement> {
        let open = self.is_open();
        let mut s = self.state.lock().unwrap();
        s.settle();
        let tells = match self.its.boxes {
            Boxes::Tell => true,
            Boxes::Asked | Boxes::Anew => s.probed,
            Boxes::Never => false,
        };
        let on = |b: bool| tells.then(|| String::from(if b { "1" } else { "0" }));
        let list = match self.its.list {
            Role2::PopUp => Role::PopUpButton,
            Role2::Combo => Role::ComboBox,
        };
        let (date, part) = match self.its.fields {
            Fields::Mac => ("timefield", Role::Other("incrementor".into())),
            _ => ("date_field", Role::TextField),
        };
        let date = Role::Other(date.into());
        let mut is = vec![
            (1, Role::Window, "Form", None, None),
            (LIST, list, "Country", Some(s.country.clone()), Some(0)),
            (BOX, Role::CheckBox, "Newsletter", on(s.boxed), Some(0)),
            (YES, Role::RadioButton, "Yes", on(s.yes), Some(0)),
            (NO, Role::RadioButton, "No", on(s.no), Some(0)),
            (DATE, date, "Start", None, Some(0)),
        ];
        if self.its.fields == Fields::Linux {
            is.push((WITHIN, Role::Group, ":", None, Some(5)));
        }
        let within = is.len() as u32 - 1;
        let parts = self.its.parts;
        let in_view = all || !self.its.edge || parts.iter().any(|p| p.0 == s.focus);
        let parts = parts.into_iter().enumerate().filter(|_| in_view);
        for (i, (id, name, _)) in parts {
            let shows = match (s.parts[i].as_str(), name) {
                ("", _) if self.its.blank => "",
                ("a", _) if self.its.fields == Fields::Windows => "AM",
                ("p", _) if self.its.fields == Fields::Windows => "PM",
                ("00", _) if self.its.fields == Fields::Linux => "0",
                ("", IN_WORDS) => "--",
                ("a", IN_WORDS | COUNTED_IN_WORDS) => "오전",
                ("p", IN_WORDS | COUNTED_IN_WORDS) => "오후",
                ("", "") => "-1",
                ("a", "") | ("", _) => "0",
                ("p", "") | ("a", _) => "1",
                ("p", _) => "2",
                (typed, _) => typed,
            };
            is.push((id, part.clone(), name, Some(shows.into()), Some(within)));
        }
        let name = (!self.its.silent).then(|| s.name.clone());
        is.push((NAME, Role::TextField, "Name", name, Some(0)));
        let (number, hours) = match self.its.fields {
            Fields::Mac => (part, Some(s.hours.clone())),
            Fields::Windows => {
                let hours = Some(s.hours.clone()).filter(|h| !h.is_empty());
                (Role::TextField, hours)
            }
            Fields::Linux => (Role::TextField, Some(s.hours.clone())),
        };
        is.push((HOURS, number, "Hours a week", hours, Some(0)));
        let volume = Some(match self.its.in_words {
            true => format!("{} of 100", s.volume),
            false => s.volume.to_string(),
        });
        is.push((VOLUME, Role::Slider, "Volume", volume, Some(0)));
        is.push((COLOR, Role::Button, "Color", Some("#000".into()), Some(0)));
        is.push((DAYS, Role::List, "Days", None, Some(0)));
        let body = match (self.its.safari, s.body.0.as_str()) {
            (true, "") => "\n".into(),
            (_, text) => text.into(),
        };
        is.push((BODY, Role::TextArea, "Body", Some(body), Some(0)));
        if open && (all || !self.its.away) {
            is.push((MENU, Role::Other("menu".into()), "", None, Some(0)));
            let menu = is.len() as u32 - 1;
            let many = match self.its.entries {
                Role3::Text => ENTRIES.len(),
                _ if all => ENTRIES.len(),
                _ => IN_VIEW,
            };
            for (i, name) in ENTRIES.into_iter().enumerate().take(many) {
                let id = MENU + 1 + i as u64;
                let role = match self.its.entries {
                    Role3::MenuItem => Role::MenuItem,
                    Role3::Row => Role::Row,
                    Role3::Text => Role::StaticText,
                };
                is.push((id, role, name, None, Some(menu)));
            }
        }
        if let Some(brings) = self.its.brings.filter(|_| s.pressed.contains(&LIST)) {
            is.push((95, Role::Group, "", None, Some(0)));
            let within = is.len() as u32 - 1;
            let role = match brings {
                Role3::Row => Role::Row,
                _ => Role::StaticText,
            };
            is.push((96, role, "Six countries", None, Some(within)));
        }
        // The whole page has another list, which is closed.
        if all {
            is.push((90, Role::Group, "", None, Some(0)));
            let group = is.len() as u32 - 1;
            is.push((91, Role::MenuItem, "Ukraine", None, Some(group)));
        }
        let place = |id: u64| Rect::new(10.0, 40.0 * id as f64, 100.0, 20.0);
        is.into_iter()
            .map(|(id, role, label, value, parent)| RawElement {
                handle: NativeHandle(id),
                identity: id,
                role,
                label: label.into(),
                value,
                frame: match id {
                    1 => Rect::new(0.0, 0.0, 4_000.0, 4_000.0),
                    // As much as its parts.
                    DATE | WITHIN => Rect::new(10.0, 270.0, 100.0, 120.0),
                    // So Firefox has it.
                    91 => Rect::default(),
                    _ => place(id),
                },
                enabled: true,
                focused: s.focus == id,
                selected: false,
                secure: false,
                parent,
            })
            .collect()
    }

    fn live(&self, h: u64) -> Option<LiveElement> {
        let (all, app) = match h {
            OTHERS.. => (self.others().elements, self.others().app),
            _ => (self.elements(true), self.app()),
        };
        let mut e = all.into_iter().find(|e| e.handle.0 == h)?;
        if h > MENU && h < OTHERS && self.its.next == Some(Next::IsThere) {
            e.label = ENTRIES[(h - MENU) as usize % ENTRIES.len()].into();
        }
        Some(LiveElement {
            role: e.role,
            label: e.label,
            value: e.value,
            frame: e.frame,
            placed: true,
            enabled: true,
            focused: e.focused,
            secure: false,
            parent_label: None,
            autocomplete: None,
            input_type: (h == HOURS && self.its.fields != Fields::Mac).then(|| "number".into()),
            by_keys: self.its.safari && h == BODY,
            identity: h,
            handle: e.handle,
            app,
        })
    }

    /// Its page hears only of what is typed.
    fn is_typed(&self, s: &State) -> bool {
        let known = !self.its.safari || self.its.blanks == Some(true);
        known && !s.body.0.is_empty()
    }

    fn focus_on(&self, h: u64) {
        let mut s = self.state.lock().unwrap();
        if s.focus != h {
            s.behind |= self.its.lost == Some(h);
            s.tell_date();
            s.focus = h;
            s.ready = Instant::now() + self.its.busy;
            s.typed.clear();
        }
    }

    fn does(&self, h: u64) {
        let open = self.is_open();
        let mut s = self.state.lock().unwrap();
        s.pressed.push(h);
        s.behind |= self.its.lost == Some(h);
        match h {
            // While it closes, it hears nothing. Then it opens again.
            LIST if s.gone.is_some() => {
                let gone = s.gone.take();
                s.open = gone.zip(self.its.opens).map(|(t, opens)| t + opens);
            }
            LIST if open => s.open = None,
            LIST => s.open = self.its.opens.map(|t| Instant::now() + t),
            BOX => s.boxed ^= !self.its.stuck,
            YES | NO => (s.yes, s.no) = (h == YES, h == NO),
            h if h > MENU && open => {
                let next = u64::from(self.its.next == Some(Next::IsChosen));
                s.country = ENTRIES[(h - MENU - 1 + next) as usize].into();
                s.gone = self.its.closes.map(|t| Instant::now() + t);
            }
            _ => {}
        }
    }

    fn at(&self, at: Point) -> u64 {
        // What lies in another one is on top of it.
        let all = self.elements(false).into_iter().rev();
        let mut there = all.filter(|e| e.frame.contains(at));
        there.next().map_or(1, |e| e.handle.0)
    }

    fn date(&self) -> String {
        self.state.lock().unwrap().parts.join("/")
    }

    /// Tells of a change in it, `at` some time.
    fn tells(&self, at: Instant) {
        let router = self.router.get().unwrap().clone();
        tokio::spawn(async move {
            tokio::time::sleep_until(at).await;
            let n = crate::events::AxNotification::ValueChanged;
            router.ax_notification(ElementSource::Ax, n, None, Some(7));
        });
    }
}

impl PlatformAccessibility for Page {
    fn name(&self) -> &'static str {
        "page"
    }
    fn snapshot<'a>(&'a self, scope: &'a ObserveScope) -> PlatformFuture<'a, Vec<RawSnapshot>> {
        let looks = self.looks.fetch_add(1, Ordering::SeqCst);
        if self.its.unseen.is_some_and(|most| looks >= most) {
            return Box::pin(async { Err(PlatformError::Backend("no answer".into())) });
        }
        let page = match self.is_behind() && scope.pid.is_none() {
            true => self.others(),
            false => RawSnapshot {
                source: self.its.source(),
                app: self.app(),
                elements: self.elements(!scope.visible_only),
            },
        };
        Box::pin(async move { Ok(vec![page]) })
    }
    fn read_live(&self, h: NativeHandle) -> PlatformFuture<'_, LiveElement> {
        Box::pin(async move { self.live(h.0).ok_or(PlatformError::ElementGone) })
    }
    fn read_box(&self, h: NativeHandle) -> PlatformFuture<'_, LiveElement> {
        let was = std::mem::replace(&mut self.state.lock().unwrap().probed, true);
        if self.its.boxes == Boxes::Anew && !was {
            return Box::pin(async { Err(PlatformError::ElementGone) });
        }
        self.read_live(h)
    }
    fn perform(&self, h: NativeHandle, op: ElementOp) -> PlatformFuture<'_, ()> {
        let is_part = self.its.parts.iter().any(|p| p.0 == h.0);
        Box::pin(async move {
            match op {
                ElementOp::Focus if self.its.focuses || !is_part => self.focus_on(h.0),
                ElementOp::Press if self.its.presses => self.does(h.0),
                ElementOp::SetValue(v) if h.0 == BODY => {
                    let mut s = self.state.lock().unwrap();
                    let refuses = match self.its.one_line {
                        true => v.contains('\n'),
                        false => self.is_typed(&s),
                    };
                    if refuses {
                        return Err(PlatformError::unsupported("only keys"));
                    }
                    if self.its.one_line || self.its.safari {
                        let blank = self.its.blanks.is_some() && !s.body.0.is_empty();
                        let shows = if blank { String::new() } else { v.clone() };
                        s.body = (shows, false, v);
                        return Ok(());
                    }
                    // A browser takes the call, and shows the text later.
                    let after = |ms| Instant::now() + Duration::from_millis(ms);
                    if let Some(later) = self.its.takes_up {
                        s.late = Some((Instant::now() + later, v.clone()));
                    }
                    if !self.its.puts_back {
                        s.soon = Some((after(80), v));
                    }
                }
                ElementOp::SetValue(v) if h.0 == LIST && self.its.devtools => {
                    let entry = entry_by(&v).ok_or_else(|| PlatformError::NoSuchChoice {
                        value: v,
                        choices: ENTRIES.map(String::from).into(),
                    })?;
                    self.state.lock().unwrap().country = entry.into();
                }
                ElementOp::SetValue(v) if h.0 == NAME && self.its.adds => {
                    self.state.lock().unwrap().added.push(v);
                }
                ElementOp::SetValue(v) if h.0 == NAME && self.its.silent => {
                    self.state.lock().unwrap().name = v;
                }
                ElementOp::SetValue(v) if h.0 == HOURS && self.its.fields == Fields::Windows => {
                    let n = v.parse::<f64>().ok();
                    let v = match (n, self.its.most) {
                        (Some(n), Some(most)) if n > most => most.to_string(),
                        (Some(_), _) => v,
                        (None, _) => String::new(),
                    };
                    self.state.lock().unwrap().hours = v;
                }
                ElementOp::SetValue(v) => match self.its.set {
                    Told::Lie => {}
                    Told::Text if h.0 == HOURS && v.parse::<f64>().is_err() => {
                        return Err(PlatformError::NotTaken("it takes a number".into()));
                    }
                    Told::Text if h.0 == VOLUME => {
                        self.state.lock().unwrap().volume = v.parse().unwrap();
                    }
                    Told::Text if h.0 == LIST => self.state.lock().unwrap().country = v,
                    Told::Text if h.0 == HOURS => {
                        let over = |most: &f64| v.parse::<f64>().is_ok_and(|n| n > *most);
                        let most = self.its.most.filter(over).map(|most| most.to_string());
                        self.state.lock().unwrap().hours = most.unwrap_or(v);
                    }
                    _ => return Err(PlatformError::unsupported("a value")),
                },
                _ => return Err(PlatformError::unsupported("it does not do that")),
            }
            Ok(())
        })
    }
    fn offers<'a>(&'a self, h: NativeHandle, op: &'a ElementOp) -> PlatformFuture<'a, bool> {
        let mut s = self.state.lock().unwrap();
        s.settle();
        let edits = h.0 == BODY && self.is_typed(&s);
        let one_line = h.0 == BODY && self.its.one_line;
        drop(s);
        Box::pin(async move {
            Ok(match op {
                ElementOp::Press => self.its.presses,
                ElementOp::SetValue(v) if one_line => !v.contains('\n'),
                ElementOp::SetValue(_) if h.0 == HOURS => {
                    self.its.typed.is_none() && self.its.fields != Fields::Linux
                }
                ElementOp::SetValue(_) => !edits,
                _ => true,
            })
        })
    }
    fn entry_for<'a>(
        &'a self,
        h: NativeHandle,
        value: &'a str,
    ) -> PlatformFuture<'a, Option<String>> {
        let is_list = h.0 == LIST && self.its.devtools;
        let mut s = self.state.lock().unwrap();
        s.asked += usize::from(is_list);
        let has = is_list && !(self.its.late && s.asked == 1);
        let entry = has.then(|| entry_by(value)).flatten();
        Box::pin(async move { Ok(entry.map(String::from)) })
    }
    fn taken(&self, h: NativeHandle) -> PlatformFuture<'_, Taken> {
        let chromium = !self.its.safari && !self.its.one_line && !self.its.silent;
        Box::pin(async move {
            Ok(match h.0 {
                BODY if chromium => Taken::MayBeUndone,
                NAME if chromium => Taken::MayBeUnheard,
                _ => Taken::Heard,
            })
        })
    }
    fn draws_at_once(&self, h: NativeHandle) -> PlatformFuture<'_, bool> {
        Box::pin(async move { Ok(self.its.plain && h.0 == BODY) })
    }
    fn range(&self, h: NativeHandle) -> PlatformFuture<'_, Option<SliderRange>> {
        let at = self.its.beside.then(|| self.state.lock().unwrap().volume);
        let volume = SliderRange {
            from: 0.0,
            to: 100.0,
            at,
        };
        Box::pin(async move { Ok((h.0 == VOLUME).then_some(volume)) })
    }
    fn focused(&self) -> PlatformFuture<'_, Option<LiveElement>> {
        let on = match self.is_behind() {
            true => OTHERS + 1,
            false => self.state.lock().unwrap().focus,
        };
        Box::pin(async move { Ok(self.live(on)) })
    }
    fn hit_test(&self, at: Point) -> PlatformFuture<'_, Option<LiveElement>> {
        let there = self.live(self.at(at));
        Box::pin(async move { Ok(there) })
    }
    fn frontmost(&self) -> PlatformFuture<'_, AppContext> {
        Box::pin(async {
            Ok(match self.is_behind() {
                true => self.others().app,
                false => self.app(),
            })
        })
    }
}

impl PlatformInput for Page {
    fn post_key(&self, key: Key, down: bool, dest: KeyDest) -> PlatformResult<()> {
        let mut s = self.state.lock().unwrap();
        if s.behind && dest == KeyDest::Hid {
            s.strays += 1;
            return Ok(());
        }
        let step = self.its.step;
        match (key, s.focus) {
            (Key::Modifier(Modifier::Shift), _) => s.shift = down,
            _ if !down => {}
            (Key::Named(NamedKey::Escape), _) if !self.its.stubborn => {
                let closes = self.its.closes.unwrap_or_default();
                s.gone = s.open.map(|_| Instant::now() + closes);
            }
            (Key::Named(way @ (NamedKey::Up | NamedKey::Down)), VOLUME) if !self.its.deaf => {
                let by = if way == NamedKey::Up { step } else { -step };
                let at = s.ready.max(Instant::now());
                s.moves.push_back((at, by));
                self.tells(at);
                s.settle();
            }
            (Key::Named(NamedKey::Delete), HOURS)
                if self.its.typed == Some(Told::Text) || self.its.fields == Fields::Linux =>
            {
                s.hours.clear();
            }
            (Key::Char('a'), BODY) => {
                s.settle();
                let learnt = Instant::now() + self.its.learns;
                let known = s.body.1.then_some(s.learnt).flatten();
                s.learnt = Some(known.map_or(learnt, |at| at.min(learnt)));
                s.body.1 = true;
                self.tells(learnt);
            }
            (Key::Named(NamedKey::Delete), BODY)
                if s.learnt.is_some_and(|t| t > Instant::now()) => {}
            (Key::Named(NamedKey::Delete), BODY) if s.body.1 => {
                s.body = Default::default();
                let anew = Instant::now() + Duration::from_millis(80);
                s.drawn = self.its.safari.then_some(anew);
                let (letters, times) = self.its.loses;
                s.loses = if s.emptied < times { letters } else { 0 };
                s.emptied += 1;
            }
            (Key::Named(NamedKey::Return), BODY) if s.shift => {
                s.body.0.push('\n');
                s.body.2 = s.body.0.clone();
                let drawn = Instant::now() + self.its.draws;
                (s.drawn, s.ahead) = (Some(drawn), 0);
                // It tells of the letters before that.
                self.tells(drawn - self.its.draws / 5);
                self.tells(drawn);
            }
            // It is sent.
            (Key::Named(NamedKey::Return), BODY) => s.body = Default::default(),
            _ => {}
        }
        drop(s);
        self.input.post_key(key, down, dest)
    }
    fn post_text(&self, text: &str, dest: KeyDest) -> PlatformResult<()> {
        let mut s = self.state.lock().unwrap();
        if s.behind && dest == KeyDest::Hid {
            s.strays += 1;
            return Ok(());
        }
        let drawn = s.drawn.is_none_or(|t| t <= Instant::now());
        if s.focus == HOURS && self.its.typed == Some(Told::Text) {
            let digits = text.chars().filter(char::is_ascii_digit);
            s.hours.extend(digits);
        } else if s.focus == HOURS && self.its.fields == Fields::Linux {
            let fits = |c: &char| c.is_ascii_digit() || "+-.eE".contains(*c);
            s.hours.extend(text.chars().filter(fits));
        }
        if s.focus == BODY && s.loses > 0 {
            s.loses -= 1;
        } else if s.focus == BODY && (drawn || !self.its.safari) {
            match drawn {
                false if self.its.tears => s.body.0 += &format!("\n{text}"),
                false => {
                    let at = s.ahead;
                    s.body.0.insert_str(at, text);
                    s.ahead += text.len();
                }
                true => s.body.0 += text,
            }
            s.body.2 = s.body.0.clone();
            if self.its.takes_up == Some(WITH_THE_NEXT_LETTER) {
                s.late = s.late.take().map(|(_, text)| (Instant::now(), text));
                s.settle();
            }
        }
        for c in text.chars().filter(|_| !self.its.deaf) {
            let parts = self.its.parts;
            let Some(i) = parts.iter().position(|p| p.0 == s.focus) else {
                continue;
            };
            let (_, name, long) = parts[i];
            // Letters are for the words of the language, but in Firefox.
            let c = match (long, name, c) {
                (1, IN_WORDS, 'a' | 'p') | (2.., _, '0'..='9') => c,
                (1, IN_WORDS, _) => continue,
                (1, _, '1') => 'a',
                (1, _, '2') => 'p',
                _ => continue,
            };
            if s.typed.len() == long {
                s.typed.clear();
            }
            s.typed.push(c);
            s.parts[i] = s.typed.clone();
            // There the hour brings its half of the day.
            if long == 2 && i == 1 && parts[0].1 == IN_WORDS {
                match &*s.typed {
                    "12" => s.parts[0] = "p".into(),
                    _ if s.parts[0].is_empty() => s.parts[0] = "a".into(),
                    _ => {}
                }
            }
            if self.its.goes_on && s.typed.len() == long && i + 1 < parts.len() {
                s.tell_date();
                s.focus = parts[i + 1].0;
                s.behind |= self.its.lost == Some(s.focus);
                s.typed.clear();
            } else if s.typed.len() == long && !self.its.ends {
                s.tell_date();
                if self.its.undoes {
                    s.parts[0].clear();
                }
            }
        }
        drop(s);
        self.input.post_text(text, dest)
    }
    fn post_mouse(&self, ev: MouseEvent) -> PlatformResult<()> {
        let there = self.at(ev.at);
        match ev.kind {
            MouseEventKind::Down(_) => self.focus_on(there),
            MouseEventKind::Up(_) => self.does(there),
            _ => {}
        }
        self.input.post_mouse(ev)
    }
    fn post_scroll(&self, at: Point, dx: i32, dy: i32) -> PlatformResult<()> {
        self.input.post_scroll(at, dx, dy)
    }
    fn cursor_position(&self) -> PlatformResult<Point> {
        self.input.cursor_position()
    }
}

async fn set(e: &Engine, mode: ExecMode, name: &str, value: &str) -> BatchStatus {
    e.observe().await.unwrap();
    let batch = Batch {
        id: None,
        mode,
        actions: vec![Action::SetValue {
            target: Target::label(name),
            value: value.into(),
        }],
    };
    let done = e.run_batch(batch, None, None).await;
    assert_eq!(done.steps[0].op, "set_value");
    done.status
}

fn error(status: &BatchStatus) -> String {
    match status {
        BatchStatus::Failed { error, .. } | BatchStatus::Diverged { error, .. } => {
            error.to_string()
        }
        other => panic!("{other:?}"),
    }
}

/// Apps say that a value for a box was set, and it stays as it was.
#[tokio::test(start_paused = true)]
async fn a_box_is_ticked_by_a_press() {
    use ExecMode::{Auto, Background, Drive};
    for its in [MAC, LINUX] {
        for mode in [Auto, Background, Drive] {
            let (page, e) = Page::new(its);
            for (value, on) in [("1", true), ("true", true), ("off", false), ("yes", true)] {
                let done = set(&e, mode, "Newsletter", value).await;
                assert_eq!(done, BatchStatus::Completed, "{value}");
                assert_eq!(page.state.lock().unwrap().boxed, on, "{value}");
            }
            // It is as it is to be: not pressed.
            assert_eq!(page.state.lock().unwrap().pressed, [BOX; 3]);
            // One of two, by its name or by what it is to be.
            assert_eq!(set(&e, mode, "No", "No").await, BatchStatus::Completed);
            assert!(page.state.lock().unwrap().no);
            assert_eq!(set(&e, mode, "Yes", "1").await, BatchStatus::Completed);
            assert!(!page.state.lock().unwrap().no);
            let error = error(&set(&e, mode, "Yes", "0").await);
            assert!(error.contains("press that one"), "{error}");
        }
    }
    let (_, e) = Page::new(MAC);
    let no_value = error(&set(&e, Auto, "Newsletter", "monthly").await);
    assert_eq!(no_value, "this is on or off: it takes 1 or 0");
    // Only a click does it, where the pointer may be used.
    let (page, e) = Page::new(CLICKED);
    assert_eq!(
        set(&e, Auto, "Newsletter", "1").await,
        BatchStatus::Completed
    );
    assert!(page.state.lock().unwrap().boxed);
    assert_ne!(
        set(&e, Background, "Newsletter", "0").await,
        BatchStatus::Completed
    );
    assert!(page.state.lock().unwrap().boxed);
    // A press that does nothing is no success.
    let (_, e) = Page::new(Ways { stuck: true, ..MAC });
    let stays = error(&set(&e, Auto, "Newsletter", "1").await);
    assert_eq!(stays, "this was pressed, and stays as it was");
}

/// Chrome on a Mac says whether a box is on only to those who ask for more
/// than its place and its name.
#[tokio::test(start_paused = true)]
async fn a_box_is_asked_whether_it_is_on() {
    use ExecMode::{Auto, Background, Drive};
    for boxes in [Boxes::Asked, Boxes::Anew] {
        for mode in [Auto, Background, Drive] {
            let (page, e) = Page::new(Ways { boxes, ..MAC });
            assert_eq!(
                set(&e, mode, "Newsletter", "1").await,
                BatchStatus::Completed
            );
            assert!(page.state.lock().unwrap().boxed);
            // It is on already, which only the box itself can tell.
            page.state.lock().unwrap().probed = false;
            assert_eq!(
                set(&e, mode, "Newsletter", "1").await,
                BatchStatus::Completed
            );
            assert_eq!(page.state.lock().unwrap().pressed, [BOX]);
            assert_eq!(set(&e, mode, "No", "1").await, BatchStatus::Completed);
            assert!(page.state.lock().unwrap().no);
        }
        // A press that does nothing is no success there either.
        let its = Ways {
            boxes,
            stuck: true,
            ..MAC
        };
        let (_, e) = Page::new(its);
        let stays = error(&set(&e, Auto, "Newsletter", "1").await);
        assert_eq!(stays, "this was pressed, and stays as it was");
    }
    // Nothing is asked for a look, or for a press.
    let (page, e) = Page::new(Ways {
        boxes: Boxes::Asked,
        ..MAC
    });
    let _ = set(&e, ExecMode::DryRun, "Newsletter", "1").await;
    assert!(!page.state.lock().unwrap().probed);
    // One that never tells may be on: a press could take that away. One of
    // several is on after a press, whatever it was.
    let (page, e) = Page::new(Ways {
        boxes: Boxes::Never,
        ..MAC
    });
    let error = error(&set(&e, Auto, "Newsletter", "1").await);
    assert!(error.contains("does not tell"), "{error}");
    assert!(page.state.lock().unwrap().pressed.is_empty());
    assert_eq!(set(&e, Auto, "No", "1").await, BatchStatus::Completed);
    assert_eq!(page.state.lock().unwrap().pressed, [NO]);
}

/// The list is opened, and the entry of that name pressed. Then the list is
/// closed again, whoever has to do that.
#[tokio::test(start_paused = true)]
async fn an_entry_is_chosen_from_a_list() {
    use ExecMode::{Auto, Background, Drive};
    let slow = Ways {
        opens: Some(Duration::from_millis(900)),
        ..MAC
    };
    let open = |its| Ways {
        is_open: true,
        ..its
    };
    let all = [
        MAC,
        WINDOWS,
        LINUX,
        CLICKED,
        OWN,
        slow,
        open(MAC),
        open(WINDOWS),
        open(LINUX),
        open(OWN),
    ];
    for (i, its) in all.into_iter().enumerate() {
        for mode in [Auto, Background, Drive] {
            if !its.presses && mode == Background {
                continue;
            }
            // In view, further down, and in other letters.
            for (value, entry) in [
                ("Norway", "Norway"),
                ("Ukraine", "Ukraine"),
                (" bRazil ", "Brazil"),
            ] {
                let case = format!("{i} {mode:?} {value}");
                let (page, e) = Page::new(its);
                if !its.presses && entry == "Ukraine" {
                    // Nothing is clicked that is not in view.
                    let error = error(&set(&e, mode, "Country", value).await);
                    assert!(error.contains("scroll to it"), "{case}: {error}");
                    assert_eq!(page.state.lock().unwrap().pressed, [LIST], "{case}");
                    continue;
                }
                let done = set(&e, mode, "Country", value).await;
                assert_eq!(done, BatchStatus::Completed, "{case}");
                assert_eq!(page.state.lock().unwrap().country, entry, "{case}");
                tokio::time::advance(Duration::from_secs(3)).await;
                assert!(!page.is_open(), "{case}");
                // It shows that already.
                let before = page.state.lock().unwrap().pressed.len();
                let done = set(&e, mode, "Country", entry).await;
                assert_eq!(done, BatchStatus::Completed, "{case}");
                let after = page.state.lock().unwrap().pressed.len();
                assert_eq!(before, after, "{case}");
            }
        }
    }
}

/// A menu on a Mac takes its time to close. Another press by then would open it
/// again, and the next click, such as one to save the form, would only close it.
#[tokio::test(start_paused = true)]
async fn a_menu_that_is_closing_is_not_pressed_again() {
    use ExecMode::{Auto, Background, Drive};
    for closes in [0, 450, 520, 610, 1_500] {
        for mode in [Auto, Background, Drive] {
            for (value, pressed) in [("Norway", 2), ("Ukraine", 2), ("Atlantis", 1)] {
                let case = format!("{closes} {mode:?} {value}");
                let (page, e) = Page::new(Ways {
                    closes: Some(Duration::from_millis(closes)),
                    ..MAC
                });
                let done = set(&e, mode, "Country", value).await;
                assert_eq!(done == BatchStatus::Completed, pressed == 2, "{case}");
                tokio::time::advance(Duration::from_secs(3)).await;
                assert!(!page.is_open(), "{case}");
                let s = page.state.lock().unwrap();
                assert_eq!(s.pressed.len(), pressed, "{case}: {:?}", s.pressed);
            }
        }
    }
}

/// What else has come with a list, and stays, is no list that is still open.
/// Another press would open that again.
#[tokio::test(start_paused = true)]
async fn a_list_that_has_closed_stays_closed() {
    for its in [MAC, WINDOWS, OWN] {
        for brings in [Role3::Text, Role3::Row] {
            // (Then only the rows are taken for a list.)
            if its.entries == Role3::Text && brings == Role3::Row {
                continue;
            }
            for (value, done) in [("Norway", true), ("Ukraine", true), ("Atlantis", false)] {
                let (page, e) = Page::new(Ways {
                    brings: Some(brings),
                    ..its
                });
                let status = set(&e, ExecMode::Auto, "Country", value).await;
                assert_eq!(status == BatchStatus::Completed, done, "{status:?}");
                tokio::time::advance(Duration::from_secs(3)).await;
                assert!(!page.is_open(), "{value}");
            }
        }
    }
}

/// A box with a list may take any text.
#[tokio::test(start_paused = true)]
async fn a_box_with_a_text_takes_it() {
    let (page, e) = Page::new(Ways {
        set: Told::Text,
        ..LINUX
    });
    let done = set(&e, ExecMode::Auto, "Country", "Atlantis").await;
    assert_eq!(done, BatchStatus::Completed);
    let s = page.state.lock().unwrap();
    assert_eq!((s.country.as_str(), s.pressed.len()), ("Atlantis", 0));
}

/// Whoever plans the next step is told what there is to choose from.
#[tokio::test(start_paused = true)]
async fn a_list_without_the_entry_names_those_that_it_has() {
    let stubborn = Ways {
        stubborn: true,
        ..MAC
    };
    for its in [MAC, WINDOWS, LINUX, OWN, stubborn] {
        let (page, e) = Page::new(its);
        let none = error(&set(&e, ExecMode::Auto, "Country", "Atlantis").await);
        assert_eq!(
            none,
            "no entry of the list is called \"Atlantis\"; it has \"Austria\", \"Brazil\", \
             \"Delete\", \"Norway\", \"Peru\", \"Ukraine\""
        );
        assert_eq!(page.state.lock().unwrap().country, "Austria");
        assert!(!page.is_open());
        // The key for it could close the dialog that a list is in.
        let keyed = !page.input.posted().is_empty();
        assert_eq!(keyed, its.entries == Role3::MenuItem);
        let empty = error(&set(&e, ExecMode::Auto, "Country", " ").await);
        assert!(empty.contains("the name of one of its entries"), "{empty}");
    }
    let away = Ways { away: true, ..MAC };
    for (its, value, says) in [
        (
            Ways { opens: None, ..MAC },
            "Peru",
            "no list to choose from",
        ),
        (
            Ways { opens: None, ..MAC },
            "Ukraine",
            "no list to choose from",
        ),
        (away, "Peru", "a list that is out of view: scroll to it"),
        (away, "Atlantis", "no list to choose from"),
    ] {
        let (_, e) = Page::new(its);
        let nothing = error(&set(&e, ExecMode::Auto, "Country", value).await);
        assert_eq!(nothing, format!("this opens {says}"), "{value}");
    }
}

/// A list may use its rows for other entries while it is looked at, and a page may
/// choose another one than was pressed.
#[tokio::test(start_paused = true)]
async fn another_entry_is_not_taken_for_the_one_that_was_asked_for() {
    for its in [MAC, WINDOWS, OWN, LINUX, CLICKED] {
        for mode in [ExecMode::Auto, ExecMode::Drive] {
            let next = Some(Next::IsThere);
            let (page, e) = Page::new(Ways { next, ..its });
            let why = error(&set(&e, mode, "Country", "Brazil").await);
            assert!(why.contains("\"Brazil\" became \"Delete\""), "{why}");
            assert_eq!(page.state.lock().unwrap().country, "Austria");

            let next = Some(Next::IsChosen);
            let (page, e) = Page::new(Ways { next, ..its });
            let why = error(&set(&e, mode, "Country", "Brazil").await);
            assert_eq!(
                why,
                "this entry was pressed, and the list shows another one"
            );
            assert_eq!(page.state.lock().unwrap().country, "Delete");
        }
    }
}

/// An entry may do something, as those of a menu do. What a person is asked
/// about when it is pressed, they are asked about when it is chosen.
#[tokio::test(start_paused = true)]
async fn an_entry_that_asks_first_is_not_chosen_without() {
    let (page, e) = Page::new(MAC);
    let done = set(&e, ExecMode::Auto, "Country", "Delete").await;
    assert_eq!(done, BatchStatus::Denied { step: 0 });
    assert!(page.state.lock().unwrap().pressed.is_empty());
    let gate = Arc::new(ScriptedGate::new([Scripted::Approve]));
    let (page, e) = Page::with(MAC, gate.clone());
    let done = set(&e, ExecMode::Auto, "Country", "Delete").await;
    assert_eq!(done, BatchStatus::Completed);
    assert_eq!(page.state.lock().unwrap().country, "Delete");
    assert_eq!(gate.requests().len(), 1);
    // A box that may take a text: known only once the list is open.
    let (page, e) = Page::new(LINUX);
    let asks = error(&set(&e, ExecMode::Auto, "Country", "Delete").await);
    assert!(asks.contains("press it, the list is open"), "{asks}");
    assert_eq!(page.state.lock().unwrap().pressed, [LIST]);
    assert!(page.is_open());
}

/// A list in a page that is asked over DevTools is not opened. What asks first
/// when it is pressed asks first there, whatever the page calls it by.
#[tokio::test(start_paused = true)]
async fn an_entry_that_is_chosen_unseen_asks_first() {
    let devtools = Ways {
        devtools: true,
        ..LINUX
    };
    let late = Ways {
        late: true,
        ..devtools
    };
    for (its, value, entry, asks) in [
        (devtools, "norway", "Norway", false),
        (devtools, "3", "Norway", false),
        (devtools, "Delete", "Delete", true),
        (devtools, "2", "Delete", true),
        // It is there by the time it is chosen.
        (late, "Norway", "Norway", false),
        (late, "2", "Delete", true),
    ] {
        for mode in [ExecMode::Auto, ExecMode::Background, ExecMode::Drive] {
            let (page, e) = Page::new(its);
            let done = set(&e, mode, "Country", value).await;
            let (want, shows) = match asks {
                true => (BatchStatus::Denied { step: 0 }, "Austria"),
                false => (BatchStatus::Completed, entry),
            };
            assert_eq!(done, want, "{value} {mode:?}");
            assert_eq!(page.state.lock().unwrap().country, shows, "{value}");
            let gate = Arc::new(ScriptedGate::new([Scripted::Approve]));
            let (page, e) = Page::with(its, gate.clone());
            let done = set(&e, mode, "Country", value).await;
            assert_eq!(done, BatchStatus::Completed, "{value} {mode:?}");
            assert_eq!(page.state.lock().unwrap().country, entry, "{value}");
            assert_eq!(gate.requests().len(), usize::from(asks), "{value}");
            // Whoever is asked reads its name.
            let named = gate.requests().iter().all(|r| r.summary.contains(entry));
            assert!(named, "{:?}", gate.requests());
        }
    }
    let (page, e) = Page::new(devtools);
    let none = error(&set(&e, ExecMode::Auto, "Country", "Atlantis").await);
    assert!(none.contains("no entry of the list is called"), "{none}");
    assert_eq!(page.state.lock().unwrap().country, "Austria");
}

/// Keys of the Drive mode go to the app in front, whatever they are for. Once
/// another one is there, a date gets no more of them, and a slider neither. A
/// list there is not the one that was opened.
#[tokio::test(start_paused = true)]
async fn another_app_that_comes_to_the_front_gets_nothing() {
    let lost = |lost, its| Ways {
        lost: Some(lost),
        ..its
    };
    for (its, name, value) in [
        (lost(7, MAC), "Start", "2027-01-18"),
        (lost(8, MAC), "Start", "2027-01-18"),
        (lost(9, WINDOWS), "Start", "2027-01-18"),
        (lost(VOLUME, MAC), "Volume", "80"),
        (lost(LIST, MAC), "Country", "Norway"),
        (lost(LIST, WINDOWS), "Country", "Norway"),
        (lost(LIST, OWN), "Country", "Atlantis"),
    ] {
        let (page, e) = Page::new(its);
        let why = error(&set(&e, ExecMode::Drive, name, value).await);
        let s = page.state.lock().unwrap();
        assert_eq!(s.strays, 0, "{name} {:?}: {why}", its.lost);
        assert!(s.pressed.iter().all(|h| *h < OTHERS), "{:?}", s.pressed);
        assert_eq!(s.country, "Austria");
        let says = if name == "Country" {
            "no list"
        } else {
            "Other"
        };
        assert!(why.contains(says), "{name} {:?}: {why}", its.lost);
    }
    // The others go to the app itself, wherever it is.
    let (page, e) = Page::new(lost(8, MAC));
    let done = set(&e, ExecMode::Background, "Start", "2027-01-18").await;
    assert_eq!(done, BatchStatus::Completed);
    assert_eq!(page.date(), "01/18/2027");
}

/// Browsers have a field for each part of a date. A value for the whole says
/// that it was set, and is lost.
#[tokio::test(start_paused = true)]
async fn a_date_is_typed_part_by_part() {
    use ExecMode::{Auto, Background, Drive};
    let safari = Ways {
        goes_on: false,
        ..MAC
    };
    let clicked = Ways {
        focuses: false,
        ..MAC
    };
    for (i, its) in [MAC, safari, LINUX, clicked].into_iter().enumerate() {
        for mode in [Auto, Background, Drive] {
            if !its.focuses && mode == Background {
                continue;
            }
            let (page, e) = Page::new(its);
            for (value, shows) in [("2027-01-18", "01/18/2027"), ("2026-12-18", "12/18/2026")] {
                let done = set(&e, mode, "Start", value).await;
                assert_eq!(done, BatchStatus::Completed, "{i} {mode:?}");
                assert_eq!(page.date(), shows, "{i} {mode:?}");
            }
        }
    }
    let (page, e) = Page::new(MAC);
    for wrong in ["01/18/2027", "2027-02-29", "2027-01", "14:30", "soon"] {
        let takes = error(&set(&e, Auto, "Start", wrong).await);
        assert_eq!(takes, "this takes a date, as in 2027-01-31", "{wrong}");
    }
    assert_eq!(page.date(), "//");
    // Each part by itself.
    for (part, value, shows) in [
        ("Year Start", "2027", "//2027"),
        ("Month Start", "January", "01//2027"),
        ("Month Start", "2", "02//2027"),
        ("Day Start", "2027-02-18", "02/18/2027"),
    ] {
        let done = set(&e, Auto, part, value).await;
        assert_eq!(done, BatchStatus::Completed, "{part}");
        assert_eq!(page.date(), shows, "{part}");
    }
    // Nothing arrives.
    let (_, e) = Page::new(Ways { deaf: true, ..MAC });
    let lost = error(&set(&e, Auto, "Start", "2027-01-18").await);
    assert!(lost.contains("shows something else"), "{lost}");
    let firefox = Ways { blank: true, ..MAC };
    let (page, e) = Page::new(firefox);
    let done = set(&e, Auto, "Start", "2027-01-18").await;
    assert_eq!(done, BatchStatus::Completed);
    assert_eq!(page.date(), "01/18/2027");
    for its in [
        Ways {
            deaf: true,
            ..firefox
        },
        Ways {
            undoes: true,
            ..firefox
        },
        Ways {
            undoes: true,
            ..MAC
        },
    ] {
        let (_, e) = Page::new(its);
        let lost = error(&set(&e, Auto, "Start", "2027-01-18").await);
        let says = if its.undoes { "again" } else { "shows nothing" };
        assert!(lost.contains(says), "{lost}");
    }
}

/// At the edge of the window there may be the frame of a date, and none of its
/// parts.
#[tokio::test(start_paused = true)]
async fn a_date_is_set_though_its_parts_are_out_of_view() {
    use ExecMode::{Auto, Background, Drive};
    for its in [MAC, WINDOWS, LINUX] {
        for mode in [Auto, Background, Drive] {
            let (page, e) = Page::new(Ways { edge: true, ..its });
            let done = set(&e, mode, "Start", "2027-01-18").await;
            assert_eq!(done, BatchStatus::Completed, "{mode:?}");
            assert_eq!(page.date(), "01/18/2027", "{mode:?}");
        }
    }
    let (page, e) = Page::new(Ways {
        edge: true,
        ..LINUX
    });
    let takes = error(&set(&e, Auto, "Start", "14:30").await);
    assert_eq!(takes, "this takes a date, as in 2027-01-31");
    assert_eq!(page.date(), "//");
}

/// Firefox may tell a page of a date only once its last part has lost the
/// focus. Whoever goes on from there has it where they left it.
#[tokio::test(start_paused = true)]
async fn a_page_hears_of_a_date_though_something_comes_after_it() {
    use ExecMode::{Auto, Background, Drive};
    for (focuses, chat, mode) in [
        (true, true, Auto),
        (true, true, Background),
        (true, true, Drive),
        (false, true, Auto),
        // In no page, it has the focus as it is.
        (true, false, Auto),
    ] {
        let (page, e) = Page::new(Ways {
            parts: KOREAN_DAY,
            ends: true,
            focuses,
            chat,
            ..MAC
        });
        for (name, value, hears) in [
            ("Start", "2027-01-18", "2027/01/18"),
            ("Start", "2026-12-05", "2026/12/05"),
            ("일", "31", "2026/12/31"),
            ("월", "10", "2026/10/31"),
        ] {
            let done = set(&e, mode, name, value).await;
            assert_eq!(done, BatchStatus::Completed, "{value} {mode:?}");
            let s = page.state.lock().unwrap();
            assert_eq!(s.date == hears, chat || name == "월", "{value} {mode:?}");
            assert_eq!(s.focus, 9, "{value} {mode:?}");
        }
    }
}

/// Where the clock has twelve hours, a time has a field with AM and PM. Safari
/// has no name for it.
#[tokio::test(start_paused = true)]
async fn a_time_goes_with_its_half_of_the_day() {
    let all = [TIME, SAFARIS].into_iter().chain(KOREAN);
    for (parts, hour) in all.map(|p| (p, p[usize::from(p[0].2 == 1)].1)) {
        let (page, e) = Page::new(Ways { parts, ..MAC });
        for (name, value, shows) in [
            ("Start", "14:30", "02/30/p"),
            ("Start", "9:05", "09/05/a"),
            // In Firefox, 12 makes it PM.
            ("Start", "00:15", "12/15/a"),
            ("Start", "12:15 pm", "12/15/p"),
            // The hour alone: 16 can only be in the afternoon.
            (hour, "16", "04/15/p"),
            (hour, "7", "07/15/p"),
            (hour, "0", "12/15/a"),
            (hour, "4 PM", "04/15/p"),
            (hour, "4 AM", "04/15/a"),
            (hour, "13:45", "01/45/p"),
        ] {
            let done = set(&e, ExecMode::Auto, name, value).await;
            assert_eq!(done, BatchStatus::Completed, "{parts:?}: {value}");
            let mut date = page.date();
            if parts[0].2 == 1 {
                date = format!("{}/{}", &date[2..], &date[..1]);
            }
            assert_eq!(date, shows, "{parts:?}: {value}");
        }
        let takes = error(&set(&e, ExecMode::Auto, hour, "24").await);
        assert!(
            takes.starts_with("this takes an hour, as in 14; "),
            "{takes}"
        );
    }
}

/// Chrome has the parts of a date as boxes for a number on a Mac, as text
/// fields on Windows, and one level further in on Linux. One that takes no such
/// value says what sets all of it, and that does.
#[tokio::test(start_paused = true)]
async fn a_part_says_what_sets_all_of_the_date() {
    let time = [
        ("AM/PM Start", "7", "AM or PM"),
        ("Hours Start", "25", "an hour, as in 14"),
        ("Minutes Start", "7 pm sharp", "the minutes, as in 30"),
    ];
    let day = [
        ("Month Start", "13", "a month, as in 01"),
        ("Day Start", "Monday", "a day, as in 31"),
        ("Year Start", "27", "a year, as in 2027"),
    ];
    for its in [MAC, WINDOWS, LINUX] {
        for (parts, wrong, example, shows) in [
            (TIME, time, "14:30", "02/30/p"),
            (DAY, day, "2027-01-31", "01/31/2027"),
        ] {
            let (page, e) = Page::new(Ways { parts, ..its });
            for (part, value, takes) in wrong {
                let why = error(&set(&e, ExecMode::Auto, part, value).await);
                let all = format!(r#"set "Start" = "{example}" sets all of it"#);
                assert_eq!(why, format!("this takes {takes}; {all}"));
                assert_eq!(page.date(), "//", "{part}: {value}");
            }
            let done = set(&e, ExecMode::Auto, "Start", example).await;
            assert_eq!(done, BatchStatus::Completed, "{example}");
            assert_eq!(page.date(), shows, "{example}");
        }
        // One that is empty may say 0.
        let (page, e) = Page::new(Ways { parts: TIME, ..its });
        let done = set(&e, ExecMode::Auto, "Start", "19:00").await;
        assert_eq!(done, BatchStatus::Completed);
        assert_eq!(page.date(), "07/00/p");
    }
}

/// The local model gave all of a time to the field for AM and PM. That took PM,
/// said that it was done, and got the same again until the model gave up.
#[tokio::test(start_paused = true)]
async fn a_part_that_gets_all_of_the_date_sets_all_of_it() {
    for its in [MAC, WINDOWS, LINUX] {
        for (parts, part, value, shows) in [
            (TIME, "AM/PM Start", "7:30 PM", "07/30/p"),
            (TIME, "AM/PM Start", "7 PM", "07/00/p"),
            (TIME, "AM/PM Start", "PM", "//p"),
            (TIME, "Minutes Start", "19:30", "07/30/p"),
            (TIME, "Minutes Start", "30", "/30/"),
            (TIME, "Hours Start", "19:30", "07/30/p"),
            // This is an hour, and no more.
            (TIME, "Hours Start", "7 PM", "07//p"),
            (DAY, "Day Start", "2027-02-18", "02/18/2027"),
            (DAY, "Month Start", "2027-02", "02//2027"),
        ] {
            let (page, e) = Page::new(Ways { parts, ..its });
            let done = set(&e, ExecMode::Auto, part, value).await;
            assert_eq!(done, BatchStatus::Completed, "{part}: {value}");
            assert_eq!(page.date(), shows, "{part}: {value}");
        }
    }
}

#[test]
fn what_sets_all_of_a_date_is_taken() {
    use Part::{Day, Half, Hour, Minute, Month, Week, Year};
    for (kinds, is) in [
        (&[Hour, Minute, Half][..], "14:30"),
        (&[Hour, Minute], "14:30"),
        (&[Year, Month, Day], "2027-01-31"),
        (&[Year, Month], "2027-01"),
        (&[Year, Week], "2027-W03"),
        (&[Month, Day, Year, Hour, Minute], "2027-01-31 14:30"),
    ] {
        let all = written(is).unwrap();
        assert!(all.iter().all(|(part, _)| kinds.contains(part)), "{is}");
        for part in kinds {
            assert!(typed_as(*part, &all, true).is_some(), "{is}: {part:?}");
            let why = not_for(*part, "Pick-up\n time", kinds).to_string();
            let set = format!(r#"; set "Pick-up time" = "{is}" sets all of it"#);
            assert!(why.ends_with(&set), "{why}");
        }
    }
    // Nobody can set what has no name.
    let why = not_for(Half, " ", &[Hour, Minute, Half]);
    assert_eq!(why, not_taken("this takes AM or PM"));
}

/// A text field said that it took a value, and shows its old one.
#[tokio::test(start_paused = true)]
async fn a_field_that_takes_nothing_is_no_success() {
    let (page, e) = Page::new(MAC);
    // One that shows nothing may never do so.
    let done = set(&e, ExecMode::Auto, "Name", "Dana").await;
    assert_eq!(done, BatchStatus::Completed);
    page.state.lock().unwrap().name = "Dana".into();
    let same = set(&e, ExecMode::Auto, "Name", "dana.").await;
    assert_eq!(same, BatchStatus::Completed);
    let old = error(&set(&e, ExecMode::Auto, "Name", "Robin").await);
    assert!(old.contains("shows what was there before"), "{old}");
    // The page writes an amount in its own way, and so the same as before.
    page.state.lock().unwrap().name = "$5.00".into();
    let same = set(&e, ExecMode::Auto, "Name", "5").await;
    assert_eq!(same, BatchStatus::Completed);
    // A box for a number tells that nothing is in it.
    for (was, says) in [
        ("", "shows an empty field now"),
        ("7", "shows what was there before"),
    ] {
        page.state.lock().unwrap().hours = was.into();
        let now = error(&set(&e, ExecMode::Auto, "Hours a week", "12").await);
        assert!(now.contains(says), "{now}");
    }
    let same = set(&e, ExecMode::Auto, "Hours a week", "7.0").await;
    assert_eq!(same, BatchStatus::Completed);
    let (page, e) = Page::new(Ways {
        set: Told::Text,
        ..MAC
    });
    let done = set(&e, ExecMode::Auto, "Hours a week", "12").await;
    assert_eq!(done, BatchStatus::Completed);
    assert_eq!(page.state.lock().unwrap().hours, "12");
    // Nor is it one where it is typed.
    for (typed, value, says) in [
        (Told::Text, "12", "done"),
        (Told::Text, "", "done"),
        (Told::Text, "twelve", "takes a number, and shows none"),
        (Told::Lie, "12", "shows what was there before"),
        (Told::Lie, "", "shows what was there before"),
        (Told::Lie, "7.0", "done"),
    ] {
        let (page, e) = Page::new(Ways {
            typed: Some(typed),
            chat: true,
            ..MAC
        });
        page.state.lock().unwrap().hours = "7".into();
        let says_now = match set(&e, ExecMode::Auto, "Hours a week", value).await {
            BatchStatus::Completed => "done".into(),
            other => error(&other),
        };
        assert!(says_now.contains(says), "{value:?}: {says_now}");
    }
}

/// What a text has besides its number does not fit in a box for that.
#[test]
fn a_text_has_one_number_or_it_has_none() {
    for (text, number) in [
        ("6 years", "6"),
        ("6", "6"),
        (" 6 ", "6"),
        ("6.", "6"),
        ("about 6.5 kg", "6.5"),
        ("1,5 kg", "1.5"),
        ("0,250 kg", "0.250"),
        ("$1,200", "1200"),
        ("1,234,567.89 USD", "1234567.89"),
        ("50%", "50"),
        ("30 m²", "30"),
        ("#12", "12"),
        ("6-year", "6"),
        ("+6", "6"),
        ("-5 °C", "-5"),
        ("−5", "-5"),
        ("full-time, 40 hours", "40"),
        ("経験6年", "6"),
    ] {
        assert_eq!(only_number(text).as_deref(), Some(number), "{text:?}");
    }
    for text in [
        "",
        "six",
        "6 or 7",
        "6-7 years",
        "1/2",
        "6½",
        "7:30",
        "2027-01-31",
        "1 200",
        "1.200,50 €",
        "1e5",
        "B12",
        "No.12",
        ".5 miles",
        "-$5",
        "minus 5",
        "Temperature - 5",
        "6 and a half years",
        "1.5 million",
        "2 dozens",
        "50k",
        "7 am",
        "7 p.m.",
    ] {
        assert_eq!(only_number(text), None, "{text:?}");
    }
}

/// "6 years" is 6 to a box for a number, in the page of a browser on each
/// system. What is no number leaves it empty, and that is no success.
#[tokio::test(start_paused = true)]
async fn a_box_for_a_number_gets_only_that() {
    const NONE: &str = "this takes a number, and shows none now";
    let mac = Ways {
        set: Told::Text,
        ..MAC
    };
    let typed = Ways {
        typed: Some(Told::Text),
        ..MAC
    };
    for (its, six, several) in [
        (mac, "it takes a number", "it takes a number"),
        (typed, NONE, "it shows another number now"),
        (WINDOWS, NONE, NONE),
        (LINUX, NONE, "it shows another number now"),
    ] {
        for mode in [ExecMode::Auto, ExecMode::Drive] {
            let (page, e) = Page::new(Ways { chat: true, ..its });
            for (value, shows) in [("6 years", "6"), ("$1,200", "1200"), ("7", "7")] {
                let done = set(&e, mode, "Hours a week", value).await;
                assert_eq!(done, BatchStatus::Completed, "{value}");
                assert_eq!(page.state.lock().unwrap().hours, shows, "{value}");
                // It has that now.
                let done = set(&e, mode, "Hours a week", value).await;
                assert_eq!(done, BatchStatus::Completed, "{value}");
            }
            for (value, why) in [("six", six), ("6 or 7", several)] {
                let no = error(&set(&e, mode, "Hours a week", value).await);
                assert_eq!(no, why, "{value}");
            }
        }
    }
    // A text field has all of it.
    let (page, e) = Page::new(Ways {
        silent: true,
        ..MAC
    });
    let done = set(&e, ExecMode::Auto, "Name", "6 years").await;
    assert_eq!(done, BatchStatus::Completed);
    assert_eq!(page.state.lock().unwrap().name, "6 years");
}

/// One that goes up to 60 has another number than it was to have.
#[tokio::test(start_paused = true)]
async fn a_box_for_a_number_that_takes_less_is_not_set() {
    let mac = Ways {
        set: Told::Text,
        ..MAC
    };
    for its in [mac, WINDOWS] {
        let most = Some(60.0);
        let (page, e) = Page::new(Ways { most, ..its });
        for mode in [ExecMode::Auto, ExecMode::Drive] {
            let done = set(&e, mode, "Hours a week", "40").await;
            assert_eq!(done, BatchStatus::Completed);
            let no = error(&set(&e, mode, "Hours a week", "200").await);
            assert_eq!(no, "it shows another number now");
            assert_eq!(page.state.lock().unwrap().hours, "60");
        }
    }
}

/// What a box for a number has been given, and what it shows then.
#[test]
fn a_number_is_told_by_what_is_shown() {
    for (text, was, now, right) in [
        ("200", "40", "200", true),
        ("200", "40", "200.00", true),
        ("200", "40", "1,200", false),
        ("200", "40", "100", false),
        ("200", "40", "40", false),
        ("200", "40", "", false),
        // It shows fewer digits.
        ("3.14159", "", "3.14", true),
        ("3.14159", "", "3.15", false),
        ("2.5", "", "3", false),
        ("0.1", "", "0.10000000149011612", true),
        ("$1,200", "", "1200", true),
        ("$1,200", "1200", "1200", true),
        // Parts of a date, in words and not.
        ("3", "1", "March", true),
        ("March", "1", "3", true),
        ("March", "3", "3", true),
        ("pm", "1", "2", true),
        // No number, and it has the one that it had.
        ("two", "5", "5", false),
        ("two", "5", "2", true),
        ("", "5", "", true),
        ("", "5", "5", false),
    ] {
        let why = not_the_number(text, was, now);
        assert_eq!(why.is_none(), right, "{text:?}, {was:?}, {now:?}: {why:?}");
    }
}

/// Some sliders take a number, and some say so and stay where they are. The
/// arrow keys move those.
#[tokio::test(start_paused = true)]
async fn a_slider_is_set_to_a_number_or_a_share() {
    let steps = |set, step| Ways { set, step, ..MAC };
    for (its, value, is) in [
        (steps(Told::Text, 1.0), "80", 80.0),
        (steps(Told::Text, 1.0), " 25 %", 25.0),
        (steps(Told::Lie, 1.0), "80", 80.0),
        (steps(Told::No, 1.0), "25%", 25.0),
        (steps(Told::Lie, 5.0), "100%", 100.0),
        // As near as it goes.
        (steps(Told::Lie, 5.0), "33", 35.0),
        (steps(Told::Lie, 5.0), "42.5", 45.0),
        (steps(Told::No, 0.5), "51.5", 51.5),
    ] {
        for mode in [ExecMode::Auto, ExecMode::Background, ExecMode::Drive] {
            let (page, e) = Page::new(its);
            let done = set(&e, mode, "Volume", value).await;
            assert_eq!(done, BatchStatus::Completed, "{value} {mode:?}");
            assert_eq!(page.state.lock().unwrap().volume, is, "{value} {mode:?}");
            // Where it has moved to, it stays.
            page.input.log.lock().unwrap().clear();
            let done = set(&e, mode, "Volume", &is.to_string()).await;
            assert_eq!(done, BatchStatus::Completed);
            assert!(page.input.posted().is_empty());
        }
    }
    // The page is busy with the focus first.
    let (page, e) = Page::new(Ways {
        busy: Duration::from_millis(3_400),
        ..MAC
    });
    let done = set(&e, ExecMode::Auto, "Volume", "53").await;
    assert_eq!(done, BatchStatus::Completed);
    assert_eq!(page.state.lock().unwrap().volume, 53.0);
    let in_words = |set| Ways {
        set,
        in_words: true,
        ..MAC
    };
    let both = |set| Ways {
        beside: true,
        ..in_words(set)
    };
    for its in [
        in_words(Told::Text),
        both(Told::Text),
        both(Told::Lie),
        both(Told::No),
    ] {
        let (page, e) = Page::new(its);
        let done = set(&e, ExecMode::Auto, "Volume", "80%").await;
        assert_eq!(done, BatchStatus::Completed);
        assert_eq!(page.state.lock().unwrap().volume, 80.0);
    }
    let deaf = Ways { deaf: true, ..MAC };
    let small = Ways { step: 0.1, ..MAC };
    for (its, value, why) in [
        (in_words(Told::Lie), "80", "shows what was there before"),
        (MAC, "101", "a number from 0 to 100"),
        (MAC, "loud", "a number from 0 to 100"),
        (deaf, "80", "the arrow keys do not move it"),
        (small, "100", "too little to get there"),
    ] {
        let (page, e) = Page::new(its);
        let no = error(&set(&e, ExecMode::Auto, "Volume", value).await);
        assert!(no.contains(why), "{value}: {no}");
        assert!((page.state.lock().unwrap().volume - 50.0).abs() < 1.0);
    }
}

/// Browsers say that these took a value, too.
#[tokio::test(start_paused = true)]
async fn what_takes_no_value_says_what_to_do_instead() {
    let (page, e) = Page::new(MAC);
    for (name, value, why) in [
        ("Color", "#1d5fd6", "press it instead"),
        ("Days", "Tuesday", "press one of its entries instead"),
    ] {
        let no = error(&set(&e, ExecMode::Auto, name, value).await);
        assert!(no.contains(why), "{name}: {no}");
    }
    assert!(page.state.lock().unwrap().pressed.is_empty());
}

/// An editor in a page shows a text that is put in there, and the page hears
/// of nothing. One with nothing in it looks like any other field.
#[tokio::test(start_paused = true)]
async fn an_editor_gets_its_text_by_keys() {
    let stays_empty = Ways {
        puts_back: true,
        chat: true,
        ..WINDOWS
    };
    let takes_it_up = Ways {
        takes_up: Some(Duration::from_millis(150)),
        ..WINDOWS
    };
    for (its, old) in [
        (WINDOWS, "Old words."),
        (WINDOWS, ""),
        (stays_empty, ""),
        (takes_it_up, ""),
    ] {
        for mode in [ExecMode::Auto, ExecMode::Drive, ExecMode::Background] {
            let (page, e) = Page::new(its);
            page.state.lock().unwrap().body = (old.into(), false, old.into());
            let done = set(&e, mode, "Body", "New words.").await;
            let before = page.state.lock().unwrap().body.2.clone();
            tokio::time::advance(Duration::from_secs(1)).await;
            page.state.lock().unwrap().settle();
            let knows = page.state.lock().unwrap().body.2.clone();
            if mode == ExecMode::Background {
                assert_ne!(done, BatchStatus::Completed, "{old:?}");
                assert!(before == old || its.takes_up.is_some(), "{before:?}");
            } else {
                assert_eq!(done, BatchStatus::Completed, "{old:?} {mode:?}");
                assert_eq!(knows, "New words.", "{old:?} {mode:?}");
            }
        }
    }
}

/// A box for what is to be added has the text, and is empty again. If that was
/// typed once more, it would be added twice.
#[tokio::test(start_paused = true)]
async fn a_box_that_is_empty_again_gets_its_text_once() {
    use ExecMode::{Auto, Background, Drive};
    for (its, mode) in [(MAC, Auto), (WINDOWS, Auto), (WINDOWS, Drive)]
        .into_iter()
        .chain([(LINUX, Auto), (MAC, Background)])
    {
        let (page, e) = Page::new(Ways {
            adds: true,
            chat: true,
            ..its
        });
        let done = set(&e, mode, "Name", "Milk").await;
        assert_eq!(done, BatchStatus::Completed, "{mode:?}");
        assert_eq!(page.state.lock().unwrap().added, ["Milk"], "{mode:?}");
        assert!(page.input.posted().is_empty(), "{mode:?}");
    }
}

/// Outside of a page some fields never tell what is in them. Nobody waits for
/// that.
#[tokio::test(start_paused = true)]
async fn a_field_that_never_tells_costs_no_time() {
    let (page, e) = Page::new(Ways {
        silent: true,
        ..MAC
    });
    let began = Instant::now();
    let done = set(&e, ExecMode::Auto, "Name", "Dana").await;
    assert_eq!(done, BatchStatus::Completed);
    assert_eq!(page.state.lock().unwrap().name, "Dana");
    let took = began.elapsed().as_millis();
    assert!(took < 100, "{took} ms");
}

/// An address may be a date, for all that its digits say. Its field is none,
/// whether or not somebody gets to look at all that is around it. A phone number
/// needs no such look.
#[tokio::test(start_paused = true)]
async fn what_is_hardly_a_date_is_written_as_it_is() {
    let ways = |unseen| Ways {
        silent: true,
        unseen,
        ..MAC
    };
    let mut looks = Vec::new();
    for value in ["Dana", "12 Main St, Apt 4", "(555) 123-4567"] {
        let (page, e) = Page::new(ways(None));
        let done = set(&e, ExecMode::Auto, "Name", value).await;
        assert_eq!(done, BatchStatus::Completed, "{value}");
        looks.push(page.looks.load(Ordering::SeqCst));
    }
    let [few, more, phone] = looks[..] else {
        panic!("{looks:?}")
    };
    assert_eq!((more, phone), (few + 1, few));

    let (page, e) = Page::new(ways(Some(few)));
    let done = set(&e, ExecMode::Auto, "Name", "12 Main St, Apt 4").await;
    assert_eq!(done, BatchStatus::Completed);
    assert_eq!(page.looks.load(Ordering::SeqCst), more);
    assert_eq!(page.state.lock().unwrap().name, "12 Main St, Apt 4");
}

/// Whoever presses two keys is slower than a page that has to learn of the
/// first. Deskmage is not.
#[tokio::test(start_paused = true)]
async fn an_editor_is_emptied_once_it_knows_that_all_is_selected() {
    for learns in [0, 15, 100, 400].map(Duration::from_millis) {
        let late = Some(Duration::from_millis(150));
        for (takes_up, old, chat) in [
            (late, "", false),
            (late, "", true),
            (None, "Old words.", false),
            (None, "Old words.", true),
        ] {
            for mode in [ExecMode::Auto, ExecMode::Drive] {
                let (page, e) = Page::new(Ways {
                    takes_up,
                    learns,
                    chat,
                    ..WINDOWS
                });
                let value = "New words.";
                page.state.lock().unwrap().body = (old.into(), false, old.into());
                let done = set(&e, mode, "Body", value).await;
                assert_eq!(done, BatchStatus::Completed, "{learns:?} {mode:?}");
                let known = page.state.lock().unwrap().body.2.clone();
                assert_eq!(known, value, "{old:?} {learns:?} {mode:?}");

                // The same where it is asked for by its own name.
                let typed = "Other words.";
                let write = Action::Type {
                    text: typed.into(),
                    clear_first: true,
                    target: Some(Target::label("Body")),
                };
                page.state.lock().unwrap().body.1 = false;
                let batch = Batch {
                    id: None,
                    mode,
                    actions: vec![write],
                };
                let done = e.run_batch(batch, None, None).await;
                assert!(done.is_completed(), "{mode:?}: {:?}", done.status);
                let known = page.state.lock().unwrap().body.2.clone();
                assert_eq!(known, typed, "{old:?} {learns:?} {mode:?}");
            }
        }
    }
}

/// The first letters may be typed before an editor is ready for them, and what
/// was put in there before may come after all.
#[tokio::test(start_paused = true)]
async fn an_editor_that_lost_letters_or_has_them_twice_gets_its_text_again() {
    let loses = |letters, times| Ways {
        loses: (letters, times),
        chat: true,
        ..WINDOWS
    };
    let late = |after| Ways {
        takes_up: Some(after),
        chat: true,
        ..WINDOWS
    };
    let two = "New words.\nAnd more.";
    for (its, old, value, knows, why) in [
        (loses(1, 1), "Old words.", "New words.", "New words.", None),
        (loses(2, 1), "Old words.", two, two, None),
        (
            loses(1, 9),
            "Old words.",
            two,
            &two[1..],
            Some("lost the first"),
        ),
        // Whether these are lost nobody can tell: an editor may show only the
        // last word, and a page may have sent the first line.
        (loses(3, 1), "Old words.", "New words.", " words.", None),
        (loses(10, 1), "Old words.", two, "\nAnd more.", None),
        (
            late(Duration::from_millis(700)),
            "",
            "New words.",
            "New words.",
            None,
        ),
        (
            late(WITH_THE_NEXT_LETTER),
            "",
            "New words.",
            "New words.",
            None,
        ),
    ] {
        for mode in [ExecMode::Auto, ExecMode::Drive] {
            let (page, e) = Page::new(its);
            page.state.lock().unwrap().body = (old.into(), false, old.into());
            let done = set(&e, mode, "Body", value).await;
            tokio::time::advance(Duration::from_secs(1)).await;
            page.state.lock().unwrap().settle();
            let known = page.state.lock().unwrap().body.2.clone();
            assert_eq!(known, knows, "{old:?} {mode:?}");
            match why {
                None => assert_eq!(done, BatchStatus::Completed, "{knows:?}"),
                Some(why) => assert!(error(&done).contains(why), "{done:?}"),
            }
        }
    }
}

/// Safari puts a text in as if it was typed, and the page hears of it. If there
/// was another one, Draft.js shows nothing from then on: there it is typed.
#[tokio::test(start_paused = true)]
async fn an_editor_in_safari_shows_its_new_text() {
    use ExecMode::{Auto, Background, Drive};
    let safari = Ways {
        safari: true,
        chat: true,
        ..MAC
    };
    let draft = Ways {
        blanks: Some(true),
        ..safari
    };
    let old = String::from("Old words.");
    for (its, mode) in [
        (safari, Auto),
        (safari, Drive),
        (draft, Auto),
        (draft, Drive),
    ] {
        let (page, e) = Page::new(its);
        page.state.lock().unwrap().body = (old.clone(), false, old.clone());
        let done = set(&e, mode, "Body", "New words.").await;
        assert_eq!(done, BatchStatus::Completed, "{mode:?}");
        let body = page.state.lock().unwrap().body.clone();
        assert_eq!((&*body.0, &*body.2), ("New words.", "New words."));
        assert_eq!(page.input.posted().is_empty(), its.blanks.is_none());

        let write = Action::Type {
            text: "Other words.".into(),
            clear_first: true,
            target: Some(Target::label("Body")),
        };
        let batch = Batch {
            id: None,
            mode,
            actions: vec![write],
        };
        let done = e.run_batch(batch, None, None).await;
        assert!(done.is_completed(), "{mode:?}: {:?}", done.status);
        let body = page.state.lock().unwrap().body.clone();
        assert_eq!((&*body.0, &*body.2), ("Other words.", "Other words."));
    }
    // Nobody types in the background, and nobody knows it of every editor.
    let other = Ways {
        blanks: Some(false),
        ..safari
    };
    // (Of a longer one nobody compares the words. Many of them are only taken
    // away once a person has said so.)
    let long = "Old".repeat(80);
    for (its, mode, was, says, has) in [
        (safari, Background, &old, None, "New words."),
        (draft, Background, &old, Some("only keys"), &*old),
        (
            other,
            Auto,
            &old,
            Some("shows an empty field"),
            "New words.",
        ),
        (
            other,
            Background,
            &long,
            Some("an empty field"),
            "New words.",
        ),
    ] {
        let (page, e) = Page::new(its);
        page.state.lock().unwrap().body = (was.clone(), false, was.clone());
        let done = set(&e, mode, "Body", "New words.").await;
        match says {
            Some(why) => assert!(error(&done).contains(why), "{done:?}"),
            None => assert_eq!(done, BatchStatus::Completed),
        }
        assert_eq!(page.state.lock().unwrap().body.2, has, "{mode:?}");
    }
}

/// Return may send what is written so far. A new line is only started where it
/// is known how.
#[tokio::test(start_paused = true)]
async fn an_editor_gets_lines_where_none_is_sent() {
    for (chat, value, knows) in [
        (true, "Hi Dana,\n\nsee you", "Hi Dana,\n\nsee you"),
        (true, "Hi Dana,\nsee you\n", "Hi Dana,\nsee you"),
        (false, "Hi Dana,\nsee you", "Old words."),
        (false, "Hi Dana\n", "Hi Dana"),
    ] {
        // (As in Chrome and as in Firefox.)
        for (mode, one_line) in [
            (ExecMode::Auto, false),
            (ExecMode::Drive, false),
            (ExecMode::Auto, true),
            (ExecMode::Drive, true),
        ] {
            let (page, e) = Page::new(Ways {
                chat,
                one_line,
                ..WINDOWS
            });
            let old = String::from("Old words.");
            page.state.lock().unwrap().body = (old.clone(), false, old);
            let done = set(&e, mode, "Body", value).await;
            let known = page.state.lock().unwrap().body.2.clone();
            assert_eq!(known, knows, "{value:?} {mode:?}");
            let arrived = knows != "Old words.";
            assert_eq!(done == BatchStatus::Completed, arrived, "{done:?}");
        }
    }
}

/// A page may be busy, and draw a new line late.
#[tokio::test(start_paused = true)]
async fn an_editor_gets_its_lines_in_their_order() {
    for draws in [0, 30, 100, 220].map(Duration::from_millis) {
        for one_line in [false, true] {
            let (page, e) = Page::new(Ways {
                chat: true,
                one_line,
                draws,
                ..WINDOWS
            });
            let old = String::from("Old words.");
            page.state.lock().unwrap().body = (old.clone(), false, old);
            let done = set(&e, ExecMode::Auto, "Body", "One.\nTwo.\n\nThree.").await;
            assert_eq!(done, BatchStatus::Completed, "{draws:?}");
            let known = page.state.lock().unwrap().body.2.clone();
            assert_eq!(known, "One.\nTwo.\n\nThree.", "{draws:?}");
        }
    }
}

/// Nobody waits for that in a text box of the browser's own.
#[tokio::test(start_paused = true)]
async fn a_plain_text_box_gets_its_lines_without_a_wait() {
    let text = "Line.\n".repeat(20) + "End.";
    for (plain, least, most) in [(true, 0, 100), (false, 1_000, 10_000)] {
        let (page, e) = Page::new(Ways {
            chat: true,
            plain,
            ..WINDOWS
        });
        e.observe().await.unwrap();
        let batch = Batch {
            id: None,
            mode: ExecMode::Drive,
            actions: vec![Action::Type {
                text: text.clone(),
                clear_first: false,
                target: Some(Target::label("Body")),
            }],
        };
        let began = Instant::now();
        let done = e.run_batch(batch, None, None).await;
        let took = began.elapsed().as_millis();
        assert!(done.is_completed(), "{:?}", done.status);
        assert_eq!(page.state.lock().unwrap().body.2, text);
        assert!((least..most).contains(&took), "{plain}: {took} ms");
    }
}

/// One that is so late that it mixes them up gets them again, with more time.
#[tokio::test(start_paused = true)]
async fn lines_that_an_editor_mixed_up_are_typed_again() {
    for (draws, tears, done) in [
        (700, false, true),
        (700, true, true),
        (5_000, false, false),
        (5_000, true, false),
    ] {
        let (page, e) = Page::new(Ways {
            chat: true,
            draws: Duration::from_millis(draws),
            tears,
            ..WINDOWS
        });
        let old = String::from("Old words.");
        page.state.lock().unwrap().body = (old.clone(), false, old);
        let status = set(&e, ExecMode::Auto, "Body", "One.\nTwo.").await;
        match done {
            true => {
                assert_eq!(status, BatchStatus::Completed, "{draws} {tears}");
                assert_eq!(page.state.lock().unwrap().body.2, "One.\nTwo.");
            }
            false => assert!(error(&status).contains("mixed up the lines"), "{status:?}"),
        }
    }
}

/// A stop ends it, wherever it is.
#[tokio::test(start_paused = true)]
async fn a_stop_ends_the_wait_for_a_list() {
    let (page, e) = Page::new(Ways { opens: None, ..MAC });
    e.observe().await.unwrap();
    let abort = BatchCancel::new();
    let batch = Batch {
        id: None,
        mode: ExecMode::Auto,
        actions: vec![Action::SetValue {
            target: Target::label("Country"),
            value: "Peru".into(),
        }],
    };
    let run = e.run_batch_with(batch, None, None, abort.clone());
    let stop = async {
        tokio::time::sleep_until(Instant::now() + Duration::from_millis(500)).await;
        abort.cancel(AbortCause::ClientRequest);
    };
    let (done, ()) = tokio::join!(run, stop);
    assert!(matches!(done.status, BatchStatus::Aborted { .. }));
    assert_eq!(page.state.lock().unwrap().pressed, [LIST]);
}

#[test]
fn names_are_compared_strictly() {
    let el = |id: u64, role: Role, label: &str, parent| RawElement {
        handle: NativeHandle(id),
        identity: id,
        role,
        label: label.into(),
        value: None,
        frame: Rect::new(0.0, 0.0, 10.0, 10.0),
        enabled: true,
        focused: false,
        selected: false,
        secure: false,
        parent,
    };
    let looks = [RawSnapshot {
        source: ElementSource::Ax,
        app: AppContext::default(),
        elements: vec![
            el(1, Role::List, "Languages", None),
            el(2, Role::Row, "C", Some(0)),
            el(3, Role::StaticText, "C", Some(1)),
            el(4, Role::Row, "C++", Some(0)),
            el(5, Role::Row, "C#", Some(0)),
            el(6, Role::Row, "Java", Some(0)),
            el(7, Role::Row, "JavaScript", Some(0)),
            el(8, Role::Row, "Bachelor’s degree", Some(0)),
            el(9, Role::Row, "Other", Some(0)),
            el(10, Role::Row, "Other", Some(0)),
            // A text in a text, as Safari has it.
            el(11, Role::StaticText, "Evening", Some(0)),
            el(12, Role::StaticText, "Evening", Some(10)),
        ],
    }];
    let all = come(&looks, &[]);
    let id = |want: &str| called_so(&all, want).map(|x| x.map(|x| x.e.identity));
    for (want, is) in [
        ("C", Some(2)),
        ("C++", Some(4)),
        ("c#", Some(5)),
        ("java", Some(6)),
        ("Javascript", Some(7)),
        ("Bachelor's degree", Some(8)),
        ("Evening", Some(11)),
        ("Rust", None),
    ] {
        assert_eq!(id(want), Ok(is), "{want}");
    }
    // Where the one that is asked for is not there, another one is not it.
    for (have, want, is) in [
        ("C", "C++", false),
        ("C++", "C", false),
        ("C#", "C", false),
        ("A-", "A+", false),
        ("A", "A*", false),
        ("GMT+2", "GMT-2", false),
        ("GMT\u{2212}2", "gmt-2", true),
        ("> 50", "< 50", false),
        ("$50", "€50", false),
        ("-5", "5", false),
        ("1\u{2013}5 people", "1-5 people", true),
        ("Check-in", "check in", true),
        ("-- Please select --", "Please select", true),
        ("-- 1-5 people --", "1-5 people", true),
        ("50 %", "50", true),
        ("50", "50%", false),
        ("Large*", "large", true),
        ("Bachelor’s degree", "Bachelors degree", false),
        ("United States (US)", "united states us", true),
        ("Côte d’Ivoire", "Cote d'Ivoire", true),
    ] {
        let list = [RawSnapshot {
            source: ElementSource::Ax,
            app: AppContext::default(),
            elements: vec![el(1, Role::List, "", None), el(2, Role::Row, have, Some(0))],
        }];
        let found = called_so(&come(&list, &[]), want).unwrap().is_some();
        assert_eq!(found, is, "{want:?} for {have:?}");
    }
    let twice = StepError::Ambiguous {
        label: "Other".into(),
        count: 2,
    };
    assert_eq!(id("Other"), Err(twice));
    assert_eq!(names(&all)[..3], ["C", "C++", "C#"]);
}

/// What a browser says of the numbers in a group tells whether it is a date.
#[test]
fn a_date_is_told_by_its_parts() {
    for names in [
        &["Month", "Day", "Year"][..],
        &["Hours Preferred time", "Minutes Preferred time"],
        &["Hour", "Minute", "AM/PM"],
        &["Tag", "Monat", "Jahr"],
        &["Hodiny", "Minuty"],
        &["年", "月", "日"],
    ] {
        assert!(are_a_date(names.iter().copied()), "{names:?}");
    }
    for names in [
        &[][..],
        &["Year"],
        &["Adults", "Children"],
        &["Day", "Nights"],
        &["Hours worked", "Hours planned"],
    ] {
        assert!(!are_a_date(names.iter().copied()), "{names:?}");
    }
}

/// A name of two parts would be taken for the first of them.
#[test]
fn each_name_is_of_one_part() {
    for (part, all) in names::NAMES {
        for name in all.split('|') {
            assert_eq!(Part::called(name), Some(part), "{name}");
        }
    }
}

/// Chrome and Safari count the halves of the day, and Firefox shows "PM" or
/// what that is in its language.
#[test]
fn a_half_of_the_day_is_told_in_three_ways() {
    let (page, _) = Page::new(MAC);
    let live = |label: &str, value: &str| LiveElement {
        label: label.into(),
        value: Some(value.into()),
        ..page.live(NAME).unwrap()
    };
    for (label, value, half) in [
        ("AM/PM Start", "0", None),
        ("AM/PM Start", "1", Some("a")),
        ("오전/오후 Start", "2", Some("p")),
        ("", "-1", None),
        ("", "0", Some("a")),
        ("", "1", Some("p")),
        ("AM/PM", "--", None),
        ("AM/PM", "PM", Some("p")),
        ("A.M./P.M.", "a. m.", Some("a")),
        ("오전/오후", "오전", Some("a")),
        ("오전/오후", "오후", Some("p")),
        ("صباحًا/مساءً", "م", Some("p")),
        // In Malay both begin with a "p".
        ("PG / P/M", "PG", Some("a")),
        ("PG / P/M", "PTG", Some("p")),
        // The name may be English, and the word in it not.
        ("AM/PM Start", "下午", Some("p")),
        ("AM/PM Start", "上午", Some("a")),
        ("AM/PM Start", "ص", Some("a")),
        ("AM/PM Start", "soon", None),
    ] {
        assert_eq!(half_told(&live(label, value)), half, "{label}: {value}");
    }
    assert_eq!(number_told(&live("سال", "۲۰۲۷")), Some(2027));
    assert_eq!(number_told(&live("Month", "mm")), None);
    for (value, typed, keys) in [
        ("0", "a", ("1", None)),
        ("0", "p", ("2", None)),
        ("--", "p", ("p", None)),
        ("p. m.", "a", ("a", None)),
        ("下午", "a", ("1", Some("a"))),
        ("--", "05", ("05", None)),
    ] {
        assert_eq!(keys_for(&live("AM/PM", value), typed), keys, "{value}");
    }
}

#[test]
fn dates_and_times_are_taken_apart() {
    use Part::{Day, Half, Hour, Minute, Month, Year};
    let day = vec![(Year, 2027), (Month, 1), (Day, 8)];
    assert_eq!(written("2027-01-08"), Some(day.clone()));
    assert_eq!(written("2027-01"), Some(day[..2].to_vec()));
    let time = vec![(Hour, 14), (Minute, 5)];
    assert_eq!(written(" 14:05 "), Some(time.clone()));
    assert_eq!(written("14:05:30"), Some(time.clone()));
    let both = [day, time].concat();
    assert_eq!(written("2027-01-08 14:05"), Some(both.clone()));
    assert_eq!(written("2027-01-08T14:05"), Some(both.clone()));
    assert_eq!(written("2027-01-08 2:05 PM"), Some(both.clone()));
    for (as_people_say, hour, minute) in [
        ("9:05", 9, 5),
        ("2:05 pm", 14, 5),
        ("2:05pm", 14, 5),
        ("12:30 a.m.", 0, 30),
        ("12 PM", 12, 0),
        ("9 am", 9, 0),
    ] {
        let time = vec![(Hour, hour), (Minute, minute)];
        assert_eq!(written(as_people_say), Some(time), "{as_people_say}");
    }
    for no in [
        "14",
        "pm",
        "14:05 PM",
        "0:05 AM",
        "9:5",
        "noon",
        "",
        "2027",
        "27-01-08",
        "2027-1-8",
        "2027-04-31",
        "24:00",
        "8 January 2027",
    ] {
        assert_eq!(written(no), None, "{no}");
    }
    assert!(written("2028-02-29").is_some() && written("2100-02-29").is_none());
    assert_eq!(
        written("2027-W03"),
        Some(vec![(Year, 2027), (Part::Week, 3)])
    );
    // Of these years, only the first and the last have a week more.
    for (year, last) in [(2026, 53), (2027, 52), (2028, 52), (2032, 53)] {
        assert!(written(&format!("{year}-W{last}")).is_some(), "{year}");
        assert!(written(&format!("{year}-W{}", last + 1)).is_none());
    }
    for no in ["2027-W3", "2027-W00", "2027-W03-1", "2027-01-08-09"] {
        assert_eq!(written(no), None, "{no}");
    }
    let typed = |part, halves| typed_as(part, &both, halves).unwrap();
    assert_eq!(typed(Year, false), "2027");
    assert_eq!(typed(Day, false), "08");
    assert_eq!(
        (typed(Hour, false), typed(Hour, true)),
        ("14".into(), "02".into())
    );
    assert_eq!(typed(Half, true), "p");
    let noon = |h| typed_as(Hour, &[(Hour, h)], true).unwrap();
    assert_eq!([noon(0), noon(12), noon(23)], ["12", "12", "11"]);
    for (part, value, is) in [
        (Month, "9", Some("09")),
        (Month, "Sept", Some("09")),
        (Month, "ma", None),
        (Day, "May", None),
        (Day, "32", None),
        (Year, "27", None),
        (Year, "2027-01-08", Some("2027")),
        (Half, "p.m.", Some("p")),
        (Half, "14", None),
        (Hour, "14", Some("14")),
    ] {
        assert_eq!(typed_alone(part, value, false).as_deref(), is, "{value}");
    }
    for (label, part) in [
        ("Month Earliest start date", Some(Month)),
        ("year", Some(Year)),
        ("Hours", Some(Hour)),
        ("AM/PM Start", Some(Half)),
        ("Jahr Frühester Beginn", Some(Year)),
        ("A.M./P.M. Hora", Some(Half)),
        ("月 入职日期", Some(Month)),
        ("Week Week of the stay", Some(Part::Week)),
        ("Weekend", None),
        ("\u{200f}\u{200f}دقائق", Some(Minute)),
        ("Amount", None),
        ("Daytime phone", None),
        ("Tagesgeld", None),
        ("年龄", None),
        ("", None),
    ] {
        assert_eq!(Part::called(label), part, "{label}");
    }
    assert!(may_be_a_date("04/21/2027") && may_be_a_date("April 21, 2027"));
    assert!(!may_be_a_date("Dana") && !may_be_a_date("2027"));
    assert!(may_be_a_date("2027-W03") && may_be_a_date("2:30 PM"));
    assert!(!may_be_a_date("+1 (555) 123-4567") && !may_be_a_date("94107-1234"));
}
