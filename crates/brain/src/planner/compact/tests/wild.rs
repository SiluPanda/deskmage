//! Screens that no app has. An app may say anything of itself, and a small model
//! anything of a screen: the rules that read both must come to an end without
//! falling over, and never name a part that is not there.

use super::*;
use crate::task::agreed::Agreed;

/// How many tasks are played. Each has its own number, which a failure names.
const TASKS: u64 = 120;
/// How many turns one has.
const TURNS: usize = 4;

/// Numbers that look random and are the same each time (SplitMix64).
struct Dice(u64);

impl Dice {
    fn throw(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let z = (self.0 ^ (self.0 >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        let z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.throw() % u64::try_from(n.max(1)).unwrap()).unwrap()
    }

    /// True once in `n` times.
    fn once_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }

    fn of<T: Copy>(&mut self, all: &[T]) -> T {
        all[self.below(all.len())]
    }
}

/// What the rules look for, and what looks like it and is not.
const SAID: &[&str] = &[
    "",
    " ",
    "0",
    "1",
    "true",
    "7",
    "9",
    "12",
    "15",
    "28",
    "29",
    "30",
    "31",
    "32",
    "59",
    "60",
    "2026",
    "2027",
    "00",
    "09:30 am",
    "7:30",
    "19:00",
    "25:61",
    "3 pm",
    "10:00 – 11:00",
    "12/28/26",
    "28.12.2026",
    "2027-02-30",
    "1/15/27",
    "13/13/13",
    "99999999999999999999",
    "Today",
    "Tomorrow",
    "Monday",
    "TUE",
    "January",
    "February 2027",
    "December–January",
    "2026–2027",
    "May",
    "Starts",
    "Ends",
    "Start Date",
    "End Date",
    "Start Time",
    "End Time",
    "Title",
    "All Day",
    "Time Slot",
    "Add Event",
    "Event Details",
    "New Event",
    "Save",
    "Done",
    "Cancel",
    "Close",
    "Delete",
    "Undo",
    "Edit…",
    "Next Month",
    "Previous Month",
    "Next",
    "Back",
    "‹",
    "›",
    "Home",
    "Documents",
    "Packing list.txt",
    "Name",
    "Email",
    "Phone",
    "First name",
    "Country",
    "Germany",
    "Yes",
    "No",
    "Send",
    "Submit",
    "Search",
    "\"",
    "\\",
    "\n",
    "a\nb",
    "“x”",
    "İ",
    "ß",
    "é",
    "😀",
    "日本語",
    "\u{202e}abc",
    "\u{feff}",
    "AM",
    "PM",
    ":",
    "=",
    "*",
    "(required)",
    "√",
    "1,000.5",
    "I'm not a robot",
    "Select…",
    "Month",
    "Day",
    "Year",
];

const ROLES: &[&str] = &[
    "window",
    "dialog",
    "button",
    "check_box",
    "radio_button",
    "text_field",
    "secure_text_field",
    "search_field",
    "text_area",
    "combo_box",
    "pop_up_button",
    "menu_item",
    "menu_button",
    "link",
    "static_text",
    "image",
    "group",
    "list",
    "row",
    "cell",
    "table",
    "tab",
    "tab_group",
    "slider",
    "scroll_area",
    "toolbar",
    "web_area",
    "heading",
    "application",
    "something",
];

/// What is asked for, with a word in the place of each `@`.
const ASKED: &[&str] = &[
    "@",
    "add Holiday to my calendar from @ to @",
    "put lunch with Kim on @ at @",
    "add a trip to my calendar on @",
    "fill in the form: name @, email @, phone @",
    "Fill in this form for Anna Berg, born @, country @. Don't send it.",
    "what is on @?",
    "set @ to @ and save it",
    "delete the event on @",
    "choose @ for @",
    "add @ at the end of Packing list.txt in @ and save it",
    "book a table for @ on @ at @",
    "move the event on @ to @ at @",
    "save this as @ in @",
];

/// Something that an app says: of its own, of another part, or a word.
fn says(dice: &mut Dice, others: &[Element]) -> String {
    match dice.below(12) {
        0 if !others.is_empty() => others[dice.below(others.len())].label.clone(),
        1 => format!("{} {}", dice.of(SAID), dice.of(SAID)),
        2 => format!("{}, {} {}", dice.of(SAID), dice.of(SAID), dice.of(SAID)),
        3 if dice.once_in(20) => dice.of(SAID).repeat(900),
        4 => dice.below(40).to_string(),
        _ => dice.of(SAID).into(),
    }
}

fn place(dice: &mut Dice) -> Rect {
    let mut at = |odd: f64| match dice.below(40) {
        0 => odd,
        1 => 0.0,
        2 => -40.0,
        n => f64::from(u32::try_from(n * 25).unwrap()),
    };
    Rect::new(at(1e12), at(-1e12), at(f64::NAN), at(f64::INFINITY))
}

/// A screen in which a few parts are others than they were.
fn another(dice: &mut Dice, was: &[Element]) -> Vec<Element> {
    let mut all = was.to_vec();
    // Some of it is gone, or there twice.
    if dice.once_in(3) && !all.is_empty() {
        let from = dice.below(all.len());
        let to = (from + 1 + dice.below(8)).min(all.len());
        if dice.once_in(2) {
            all.drain(from..to);
        } else {
            let again = all[from..to].to_vec();
            let at = dice.below(all.len() + 1);
            all.splice(at..at, again);
        }
    }
    for _ in 0..dice.below(7) {
        if all.is_empty() {
            break;
        }
        let i = dice.below(all.len());
        match dice.below(8) {
            0..=2 => all[i].label = says(dice, was),
            3 => {
                all[i].value = dice
                    .once_in(5)
                    .then(|| says(dice, was))
                    .or(all[i].value.take())
            }
            4 => all[i].value = Some(says(dice, was)),
            5 => all[i].role = Role::from_name(dice.of(ROLES)),
            6 => all[i].frame = place(dice),
            _ => all[i].parent = u32::try_from(dice.below(i + 1)).ok(),
        }
        match dice.below(12) {
            0 => all[i].enabled = !all[i].enabled,
            1 => all[i].focused = !all[i].focused,
            2 => all[i].selected = !all[i].selected,
            3 => all[i].source = ElementSource::Cdp,
            _ => {}
        }
    }
    // As a snapshot has them: numbered, and each after what it is in.
    for (i, e) in all.iter_mut().enumerate() {
        let i = u32::try_from(i).unwrap();
        e.token = ElementToken::new(7, i);
        e.parent = e.parent.filter(|p| *p < i);
        e.secure |= e.role == Role::SecureTextField;
        e.value = e.value.take().filter(|_| !e.secure);
    }
    all
}

/// A line of a reply, about a part that is there or not.
fn line(dice: &mut Dice, all: &[Element]) -> String {
    let named = |dice: &mut Dice| {
        let i = dice.below(all.len() + 2);
        let own = all.get(i).filter(|_| !dice.once_in(5));
        let label = own.map_or_else(|| says(dice, all), |e| short(&e.label));
        format!("{i} {}", quote(&label))
    };
    let (a, b) = (named(dice), named(dice));
    let text = quote(&says(dice, all));
    match dice.below(20) {
        0..=7 => format!("press {a}"),
        8..=11 => format!("set {a} = {text}"),
        12 => format!("double {a}"),
        13 => format!("menu {a}"),
        14 => format!("type {text}"),
        15 => dice
            .of(&[
                "key Return",
                "key ctrl+s",
                "key Escape",
                "wait",
                "scroll down",
                "scroll up",
            ])
            .into(),
        16 => format!("drag {a} to {b}"),
        17 => format!("open {text}"),
        18 => format!("note {text}"),
        _ => dice
            .of(&[
                "done It is saved.",
                "done",
                "ask Which day?",
                "press",
                "go \"example.com\"",
                "Title: x",
            ])
            .into(),
    }
}

/// A form in a browser.
fn a_form() -> Vec<Element> {
    let parts = [
        (0, "window", "Job Desk", None),
        (0, "button", "Reload", None),
        (0, "web_area", "Job Desk", None),
        (2, "tab", "CV", None),
        (2, "tab", "Application", Some("1")),
        (2, "static_text", "First name *", None),
        (2, "text_field", "First name *", None),
        (2, "text_field", "Email", Some("")),
        (2, "text_field", "Date of birth", Some("dd.mm.yyyy")),
        (2, "pop_up_button", "Country", Some("Choose one…")),
        (2, "combo_box", "Month", None),
        (2, "secure_text_field", "Password", None),
        (2, "group", "Languages", None),
        (12, "check_box", "English", Some("0")),
        (12, "check_box", "French", Some("1")),
        (2, "group", "Shift", None),
        (15, "radio_button", "Early", Some("0")),
        (15, "radio_button", "Late", Some("0")),
        (2, "text_area", "Message", None),
        (2, "check_box", "I agree to the terms", Some("0")),
        (2, "button", "Save draft", None),
        (2, "button", "Submit application", None),
    ];
    let parts = parts.into_iter().enumerate();
    let part = |(i, (parent, role, label, value)): (usize, (u32, &str, &str, Option<&str>))| {
        let y = f64::from(u32::try_from(i).unwrap()) * 40.0;
        Element {
            value: value.map(str::to_string),
            parent: (i > 0).then_some(parent),
            frame: Rect::new(20.0, y, 300.0, 30.0),
            ..element(i, role, label)
        }
    };
    parts.map(part).collect()
}

/// Screens to begin with: those that training shares, the calendar's and a form.
fn begins() -> Vec<Vec<Element>> {
    let all = shared();
    let prompts = all["prompts"].as_array().unwrap().iter();
    let mut out: Vec<Vec<Element>> = prompts
        .filter_map(|p| elements_of(&p["elements"]))
        .collect();
    out.retain(|e| e.len() < 300);
    let midnight = ["12", "00", "AM"];
    for s in [
        event_46(true, ["12/28/26"; 2], Some(("Ends", midnight)), true),
        event_46(false, ["12/28/26"; 2], Some(("Starts", midnight)), false),
        event_46(true, ["Today"; 2], None, false),
        event_50(None),
        event_50(Some(["10:00", "11:00"])),
        month_50(&["Dentist", "Holiday"], &[("text_field", "Event name")]),
        little_month(&["February 2027"], &[31..=31, 1..=28, 1..=13]),
        mail(),
    ] {
        out.push(s.elements.clone());
        out.push(s.elements.clone());
    }
    for _ in 0..2 {
        out.push(weeks_of_january());
    }
    for _ in 0..12 {
        out.push(a_form());
    }
    out
}

/// What the closed lists say can be chosen in them.
fn entries(dice: &mut Dice, all: &[Element]) -> Vec<(ElementToken, Vec<String>)> {
    let lists = |e: &&Element| matches!(e.role, Role::PopUpButton | Role::ComboBox);
    let some = all.iter().filter(lists).filter(|_| dice.once_in(2));
    let some: Vec<ElementToken> = some.map(|e| e.token).collect();
    let mut of = |_| (0..dice.below(14)).map(|_| says(dice, all)).collect();
    some.into_iter().map(|t| (t, of(t))).collect()
}

/// Why a step failed.
fn why(dice: &mut Dice, all: &[Element]) -> StepError {
    match dice.below(6) {
        0 => StepError::NotFound("x".into()),
        1 => StepError::Shifted("x".into()),
        2 => StepError::Disabled,
        3 => StepError::Timeout { op: "x", ms: 1 },
        4 => StepError::Unsupported(says(dice, all)),
        _ => StepError::Platform(PlatformError::NoSuchChoice {
            value: says(dice, all),
            choices: (0..dice.below(9)).map(|_| says(dice, all)).collect(),
        }),
    }
}

fn request(dice: &mut Dice) -> String {
    if dice.once_in(4) {
        // What people wrote of forms.
        let all = include_str!("../filling/requests.txt");
        let n = dice.below(all.lines().count());
        let line = all.lines().nth(n).unwrap();
        return line.split_once('\t').map_or(line, |(_, said)| said).into();
    }
    let mut out = String::new();
    for (i, part) in dice.of(ASKED).split('@').enumerate() {
        if i > 0 {
            out.push_str(&says(dice, &[]));
        }
        out.push_str(part);
    }
    out
}

async fn play(number: u64, begin: &[Element]) {
    let mut dice = Dice(number);
    let asked = request(&mut dice);
    let mut been = Been::default();
    let mut agreed = Agreed::default();
    let mut did: Vec<Did> = Vec::new();
    let mut all = begin.to_vec();
    // What the model says: to the question for the next steps, and to that for
    // the fields of a form.
    let answer = Arc::new(Mutex::new([String::new(), String::new()]));
    let said = answer.clone();
    let inner = ScriptedPlanner::new("small", move |req: &PlanRequest| {
        let of_a_form = matches!(req.grammar, Some(Grammar::Answer(_)));
        Ok(lock(&said)[usize::from(of_a_form)].clone())
    });
    let planner = CompactPlanner::new(Arc::new(inner));
    for _ in 0..TURNS {
        all = another(&mut dice, &all);
        let app = dice.of(&["Calendar", "Firefox", "Text Editor", "Files", ""]);
        let now = screen(app, all.clone());
        let hint = been.look(&now);
        let left = been.without_what_led_nowhere(&now, hint.as_deref());
        let left = agreed.without_a_way_back(left, &asked);
        let view = TaskView {
            request: asked.clone(),
            today: dice
                .of(&[None, Some("Friday, January 1, 2027"), Some("x")])
                .map(str::to_string),
            apps: vec![app.into()],
            did: did.clone(),
            hint,
            screen: (!dice.once_in(20)).then_some(left),
            text: dice.once_in(4).then(|| says(&mut dice, &all).into()),
            entries: entries(&mut dice, &all),
            next: None,
            ends: None,
            vain: been.in_vain(),
        };
        let told = user_text(&view, dice.of(&["Linux", "macOS", "Windows"]));
        assert!(told.len() < 200_000, "{} characters", told.len());
        let lines: Vec<String> = (0..1 + dice.below(4))
            .map(|_| line(&mut dice, &all))
            .collect();
        let fields = (1..1 + dice.below(12)).map(|n| format!("{n}: {}\n", says(&mut dice, &all)));
        *lock(&answer) = [lines.join("\n") + "\n", fields.collect()];
        planner.reads(&view);
        let req = PlanRequest {
            system: String::new(),
            turns: Vec::new(),
            max_tokens: 4096,
            task: Some(view),
            grammar: None,
        };
        let reply = planner.plan(&req).await.unwrap().finish().await.unwrap();
        let text = &reply.reply.text;
        let plan = parse_plan(text).unwrap_or_else(|e| panic!("{e}: {text}"));
        for a in &plan {
            a.validate().unwrap_or_else(|e| panic!("{e}: {a:?}"));
            let to = match a {
                Action::Drag { to, .. } => Some(to),
                _ => None,
            };
            for t in a.target().into_iter().chain(to) {
                let Some(token) = t.element else {
                    continue;
                };
                let i = token.index as usize;
                let right = all.get(i).is_some_and(|e| {
                    t.label
                        .as_ref()
                        .is_none_or(|l| *l == cut(&e.label, MAX_LABEL_LEN))
                });
                // What the model named and is not there goes on as it is: the
                // runner refuses it, and the model hears why.
                let its_own = || reply.asked && lines.iter().any(|l| l.contains(&format!(" {i} ")));
                assert!(right || its_own(), "{a:?} of {} in {text}", all.len());
            }
        }
        let steps: Vec<Did> = plan
            .into_iter()
            .map(|a| Did::Step {
                action: Box::new(a),
                failed: dice.once_in(5).then(|| why(&mut dice, &all)),
                idle: dice.once_in(4),
            })
            .collect();
        been.ran(&steps);
        if dice.once_in(4) {
            agreed.done(Some(now));
        }
        did.extend(steps);
        match dice.below(8) {
            0 => did.push(Did::NotDone),
            1 => did.push(Did::Said(says(&mut dice, &all))),
            _ => {}
        }
    }
}

#[tokio::test]
async fn whatever_a_screen_says_the_rules_come_to_an_end() {
    let begins = Arc::new(begins());
    for number in 0..TASKS {
        let all = begins.clone();
        let task = tokio::spawn(async move {
            let n = usize::try_from(number).unwrap() % all.len();
            play(number, &all[n]).await;
        });
        let ended = tokio::time::timeout(Duration::from_secs(20), task).await;
        ended
            .unwrap_or_else(|_| panic!("task {number} does not end"))
            .unwrap_or_else(|e| panic!("task {number}: {e}"));
    }
}
