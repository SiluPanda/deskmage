//! The screens are from tests with real browsers, and shortened.

use deskmage_core::action::Target;
use deskmage_core::snapshot::{AppContext, NativeHandle};

use super::*;
use crate::planner::compact::form::tests::{page, tree};

fn screen(mut elements: Vec<Element>) -> Snapshot {
    for (e, id) in elements.iter_mut().zip(1..) {
        e.identity = id;
    }
    Snapshot {
        generation: 7,
        apps: vec![(ElementSource::Ax, AppContext::default())],
        elements,
    }
}

/// Where the last one with this name is.
fn at(screen: &Snapshot, role: &Role, label: &str) -> usize {
    let is = |e: &Element| e.role == *role && e.label == label;
    let at = screen.elements.iter().rposition(is);
    at.unwrap_or_else(|| panic!("{label}"))
}

impl Forms {
    /// What the planner hears if it presses `button`. Empty: it is pressed.
    fn press(&self, screen: &Snapshot, button: &str) -> String {
        let button = at(screen, &Role::Button, button);
        self.holds(screen, button, None).unwrap_or_default()
    }

    /// A step did this to `i` of the screen.
    fn did(&self, action: &Action, screen: &Snapshot, i: usize) {
        let e = &screen.elements[i];
        let on = LiveElement {
            role: e.role.clone(),
            label: e.label.clone(),
            value: e.value.clone(),
            frame: e.frame,
            placed: true,
            enabled: true,
            focused: false,
            secure: false,
            parent_label: None,
            autocomplete: None,
            input_type: None,
            by_keys: false,
            identity: e.identity,
            handle: NativeHandle(e.identity),
            app: AppContext::default(),
        };
        self.done(action, e.source, &on);
    }

    fn set(&self, screen: &Snapshot, role: &Role, label: &str) {
        let set = Action::SetValue {
            target: Target::label(label),
            value: "x".into(),
        };
        self.did(&set, screen, at(screen, role, label));
    }
}

fn a_press() -> Action {
    Action::Press {
        target: Target::label("x"),
    }
}

const JOB_ON_WINDOWS: &str = r#"
        window "Baker wanted - Google Chrome"
          button "Reload"
          text_field "Address and search bar" = "127.0.0.1:64654/37"
          web_area "Baker wanted"
            heading "Baker wanted"
            static_text "Full time, from March."
            static_text "Name"
            text_field "Name"
            static_text "Email"
            text_field "Email"
            static_text "Years of experience"
            text_field "Years of experience"
            button "Apply now"
          button "New Tab"
        "#;
const JOB_ON_A_MAC: &str = r#"
        window "Baker wanted - Google Chrome"
          pop_up_button "View site information" = ""
          text_field "Address and search bar" = ""
          web_area "Baker wanted"
            heading "Baker wanted"
            group ""
              static_text "Full time, from March."
            group ""
              static_text "Name"
              text_field "Name" = ""
            group ""
              static_text "Email"
              text_field "Email" = ""
            group ""
              static_text "Years of experience"
              incrementor "Years of experience" = ""
            button "Apply now"
          pop_up_button "Tab search" = ""
        "#;
const RSVP: &str = r#"
        web_area "Anna's birthday"
          heading "Anna's birthday"
          static_text "Saturday, 16 January, 7 pm, at Anna's. Please tell us if you can make it."
          static_text "Your name"
          text_field "Your name" = ""
          group "Will you come?"
            static_text "Will you come?"
            radio_button "Yes" = "0"
            radio_button "No" = "0"
          static_text "Number of guests"
          incrementor "Number of guests" = ""
          button "RSVP"
        "#;
const TABLE: &str = r#"
        web_area "A table at Luigi's"
          heading "A table at Luigi's"
          static_text "We are open from 5 pm to 11 pm."
          static_text "Name"
          text_field "Name"
          static_text "Guests"
          text_field "Guests"
          static_text "Time"
          date_field "Time"
            text_field "Hours Time" = "0"
            static_text ":"
            text_field "Minutes Time" = "0"
            static_text " "
            text_field "AM/PM Time" = "0"
            button "Show time picker Time"
          static_text "Phone"
          text_field "Phone"
          button "Book a table"
        "#;
const TABLE_ON_A_MAC: &str = r#"
        web_area "A table at Luigi's"
          static_text "Name"
          text_field "Name" = ""
          static_text "Guests"
          incrementor "Guests" = ""
          static_text "Time"
          timefield "Time"
            group ""
              incrementor "Hours Time" = ""
              static_text ":"
              incrementor "Minutes Time" = ""
              static_text " "
              incrementor "AM/PM Time" = ""
            pop_up_button "Show time picker Time" = ""
          static_text "Phone"
          text_field "Phone" = ""
          button "Book a table"
        "#;
const COURSE: &str = r#"
        web_area "Pottery for beginners"
          heading "Pottery for beginners"
          static_text "Six evenings, from 2 February. Two places are left. Register now!"
          static_text "Name"
          text_field "Name" = "Dana"
          static_text "Email"
          text_field "Email" = "dana@example.com"
          group "Evening"
            static_text "Evening"
            radio_button "Monday" = "0"
            radio_button "Wednesday" = "0"
          button "Register"
        "#;

#[test]
fn a_form_waits_until_it_is_filled_in() {
    let job = r#"still empty: "Name", "Email", "Years of experience""#;
    let table = r#"still empty: "Name", "Guests", "Time", "Phone""#;
    for (lines, button, want) in [
        (JOB_ON_WINDOWS, "Apply now", job),
        (JOB_ON_A_MAC, "Apply now", job),
        (
            RSVP,
            "RSVP",
            r#"still empty: "Your name", "Will you come?", "Number of guests""#,
        ),
        (TABLE, "Book a table", table),
        (TABLE_ON_A_MAC, "Book a table", table),
        (COURSE, "Register", r#"still empty: "Evening""#),
    ] {
        let screen = screen(page(lines));
        assert_eq!(Forms::default().press(&screen, button), want);
    }
    // What has a value needs nothing more.
    let full = RSVP.replace(r#"" = """#, r#"" = "2""#);
    let full = full.replace(r#""Yes" = "0""#, r#""Yes" = "1""#);
    let full = screen(page(&full));
    assert_eq!(Forms::default().press(&full, "RSVP"), "");
}

/// One form as the trees of six browsers have it, in two halves. The button is
/// below the last one.
#[test]
fn every_browser_shows_what_is_empty() {
    let first = [
        "First name",
        "Last name",
        "Email",
        "Phone",
        "Street",
        "ZIP code",
        "Hours per week",
    ];
    let second = [
        "Highest level of education",
        "Earliest start date",
        "Do you have a driving licence?",
        "Preferred shift",
        "Why do you want to help?",
    ];
    let all = include_str!("../../../tests/data/forms.txt");
    for form in all.split("== ").filter(|p| !p.is_empty()) {
        let (which, text) = form.split_once('\n').unwrap();
        let button = "Send application";
        let text = match text.contains(button) {
            true => text.to_string(),
            false => format!(
                "{}\n  button [0, 2000, 90, 30] \"{button}\"",
                text.trim_end()
            ),
        };
        let screen = screen(tree(&text));
        let button = at(&screen, &Role::Button, button);
        let got = Known::default().empty(&screen.elements, button, None);
        let want: Vec<&str> = match which {
            "Chrome on macOS, 1" => first.iter().chain(&second).copied().collect(),
            w if w.ends_with('1') => first.to_vec(),
            _ => second.to_vec(),
        };
        // There the last fields were out of view.
        let seen = match which.contains("Windows") {
            true => got.len(),
            false => want.len(),
        };
        assert!(got.len() > 2, "{which}: {got:?}");
        assert_eq!(got, want[..seen], "{which}");
    }
}

/// Some fields can stay empty, and the page does not say so. So a second press
/// is not in the way of anybody.
#[test]
fn a_form_waits_once_for_the_same_fields() {
    let forms = Forms::default();
    let empty = screen(page(RSVP));
    let all = r#"still empty: "Your name", "Will you come?", "Number of guests""#;
    assert_eq!(forms.press(&empty, "RSVP"), all);
    assert_eq!(forms.press(&empty, "RSVP"), "");
    // These are others, and then the same again.
    let named = RSVP.replace(r#""Your name" = """#, r#""Your name" = "Dana""#);
    let named = screen(page(&named));
    let rest = r#"still empty: "Will you come?", "Number of guests""#;
    assert_eq!(forms.press(&named, "RSVP"), rest);
    assert_eq!(forms.press(&named, "RSVP"), "");
    assert_eq!(forms.press(&empty, "RSVP"), "");
    // And so is this button.
    let other = screen(page(&RSVP.replace(r#"button "RSVP""#, r#"button "Send""#)));
    assert_eq!(forms.press(&other, "Send"), all);
}

/// Chrome on a Mac says the same of a radio button whether it is chosen or not,
/// and there are fields that do not tell what was written in them.
#[test]
fn what_the_task_filled_in_is_not_empty() {
    let lines = r#"
        web_area "How was your stay?"
          group "Was the room clean?"
            radio_button "Yes" = ""
            radio_button "No" = ""
          group "Was it quiet?"
            radio_button "Yes" = ""
            radio_button "No" = ""
          static_text "Arrival"
          timefield "Arrival"
            incrementor "Hours Arrival" = ""
            incrementor "Minutes Arrival" = ""
          static_text "Room"
          text_field "Room"
          button "Submit"
        "#;
    let screen = screen(page(lines));
    let radio = |n: usize| {
        let all = (0..screen.elements.len())
            .filter(|i| screen.elements[*i].role == Role::RadioButton)
            .collect::<Vec<usize>>();
        all[n]
    };
    let forms = Forms::default();
    let (clean, quiet) = (r#""Was the room clean?""#, r#""Was it quiet?""#);
    // A menu was opened on it, and that is no answer.
    let menu = Action::Click {
        target: Target::label("Yes"),
        button: MouseButton::Right,
        count: 1,
        modifiers: Vec::new(),
    };
    forms.did(&menu, &screen, radio(0));
    let want = format!(r#"still empty: {clean}, {quiet}, "Arrival", "Room""#);
    assert_eq!(forms.press(&screen, "Submit"), want);
    // The other question has a "Yes" as well.
    forms.did(&a_press(), &screen, radio(0));
    let want = format!(r#"still empty: {quiet}, "Arrival", "Room""#);
    assert_eq!(forms.press(&screen, "Submit"), want);
    forms.did(&a_press(), &screen, radio(3));
    forms.set(&screen, &Role::Other("timefield".into()), "Arrival");
    assert_eq!(forms.press(&screen, "Submit"), r#"still empty: "Room""#);
    // To press a field is not to fill it in.
    let room = at(&screen, &Role::TextField, "Room");
    forms.did(&a_press(), &screen, room);
    let known = forms.known();
    let empty = known.empty(&screen.elements, screen.elements.len() - 1, None);
    assert_eq!(empty, ["Room"]);
    drop(known);
    forms.set(&screen, &Role::TextField, "Room");
    let known = forms.known();
    let empty = known.empty(&screen.elements, screen.elements.len() - 1, None);
    assert!(empty.is_empty(), "{empty:?}");
    drop(known);
    // A part of a time is the time.
    let forms = Forms::default();
    let hours = Role::Other("incrementor".into());
    forms.set(&screen, &hours, "Hours Arrival");
    let want = format!(r#"still empty: {clean}, {quiet}, "Room""#);
    assert_eq!(forms.press(&screen, "Submit"), want);
}

#[test]
fn what_can_stay_empty_is_not_waited_for() {
    let lines = r#"
        web_area "Join us"
          search_field "Find a club"
          text_field "Search this site" = ""
          static_text "Phone (optional)"
          text_field "Phone" = ""
          text_field "Company (optional)" = ""
          static_text "Telefon (freiwillig)"
          text_field "Telefon" = ""
          static_text "Téléphone - optionnel"
          text_field "Téléphone" = ""
          static_text "Teléfono (opcional)"
          text_field "Teléfono" = ""
          static_text "Telefono: facoltativo"
          text_field "Telefono" = ""
          group "How did you hear of us? (optional)"
            radio_button "Friends" = "0"
            radio_button "Radio" = "0"
          text_area "Comments"
            static_text "Optional"
          check_box "Send me news" = "0"
          group "Days"
            check_box "Monday" = "0"
            check_box "Tuesday" = "0"
          secure_text_field "Password" = ""
          text_field "Member number" = ""
          pop_up_button "More" = ""
          combo_box "Country" = "Argentina"
          text_field "" = ""
          button "Sign up"
        "#;
    let mut form = screen(page(lines));
    let member = at(&form, &Role::TextField, "Member number");
    let want = r#"still empty: "Member number""#;
    assert_eq!(Forms::default().press(&form, "Sign up"), want);
    form.elements[member].enabled = false;
    assert_eq!(Forms::default().press(&form, "Sign up"), "");
    // What is right below a field is about that, and not about the next.
    let below = tree(
        r#"
web_area [0, 0, 500, 900] "Join us"
  text_field [20, 100, 300, 30] "Referrer" = ""
  static_text [20, 132, 300, 16] "Optional. Who told you about us?"
  static_text [20, 180, 300, 20] "Town"
  text_field [20, 202, 300, 30] "Town" = ""
  button [20, 300, 90, 30] "Sign up"
"#,
    );
    let said = Forms::default().press(&screen(below), "Sign up");
    assert_eq!(said, r#"still empty: "Town""#);
}

#[test]
fn a_list_is_empty_while_it_asks_to_choose() {
    for (shown, is_empty) in [
        ("Please choose", true),
        ("Choose one…", true),
        ("- Select -", true),
        ("Select a country", true),
        ("Bitte auswählen", true),
        ("Choisissez une option", true),
        ("Seleccione…", true),
        ("Selecione", true),
        ("Scegli una voce", true),
        ("-- Auswahl --", true),
        ("Por favor, elige", true),
        ("Veuillez choisir", true),
        ("Kies…", true),
        ("Maak een keuze", true),
        ("Proszę wybrać", true),
        ("Pick one", true),
        ("--", true),
        ("…", true),
        ("", true),
        ("Argentina", false),
        ("Selected items", false),
        ("Pick up in the shop", false),
        ("Kies, 25 kg", false),
        ("None", false),
        ("1", false),
        ("日本", false),
    ] {
        let lines = format!(
            r#"
        web_area "Order"
          static_text "Country"
          combo_box "Country" = "{shown}"
          button "Place order"
        "#
        );
        let screen = screen(page(&lines));
        let said = Forms::default().press(&screen, "Place order");
        let want = if is_empty {
            r#"still empty: "Country""#
        } else {
            ""
        };
        assert_eq!(said, want, "{shown:?}");
    }
}

/// The fields of a button are before it, after the last one that sends
/// something, and in the same page or dialog.
#[test]
fn a_button_sends_its_own_fields() {
    let screen = screen(page(
        r#"
        window "Mill Lane"
          text_field "Address and search bar" = ""
          web_area "Mill Lane"
            static_text "Your email"
            text_field "Your email" = ""
            button "Subscribe"
            static_text "Name"
            text_field "Name" = ""
            button "Show more"
            web_area "Map"
              text_field "From" = ""
            static_text "Message"
            text_area "Message" = ""
            button "Send"
            static_text "Town"
            text_field "Town" = ""
            dialog "Book a room"
              static_text "Nights"
              text_field "Nights" = ""
              button "Book now"
            button "Submit"
          button "Register"
        "#,
    ));
    for (button, want) in [
        ("Subscribe", r#"still empty: "Your email""#),
        ("Send", r#"still empty: "Name", "Message""#),
        ("Book now", r#"still empty: "Nights""#),
        ("Submit", r#"still empty: "Town""#),
        // This is in no page, and in no dialog.
        ("Register", ""),
    ] {
        assert_eq!(Forms::default().press(&screen, button), want, "{button}");
    }
}

#[test]
fn a_few_fields_are_named_and_the_others_counted() {
    let form = |n: usize| {
        let fields = (1..=n).map(|i| format!("  text_field \"Line {i}:\" = \"\"\n"));
        let fields: String = fields.collect();
        screen(page(&format!(
            "web_area \"Form\"\n{fields}  button \"Submit\"\n"
        )))
    };
    let four = r#"still empty: "Line 1", "Line 2", "Line 3", "Line 4""#;
    assert_eq!(Forms::default().press(&form(4), "Submit"), four);
    let more = format!("{four} and 1 more");
    assert_eq!(Forms::default().press(&form(5), "Submit"), more);
    let more = format!("{four} and 3 more");
    assert_eq!(Forms::default().press(&form(7), "Submit"), more);
    // They are called as in the steps.
    let long = screen(page(
        r#"
        web_area "Form"
          text_field "What is your \"first\" name, as in your passport? *" = ""
          button "Submit"
        "#,
    ));
    let want = r#"still empty: "What is your \"first\"""#;
    assert_eq!(Forms::default().press(&long, "Submit"), want);
}

/// What a step writes into the field from which it sends the form.
#[test]
fn what_is_written_with_the_same_step_is_not_empty() {
    let screen = screen(page(JOB_ON_WINDOWS));
    let email = at(&screen, &Role::TextField, "Email");
    let button = at(&screen, &Role::Button, "Apply now");
    let said = Forms::default().holds(&screen, button, Some(email));
    let want = r#"still empty: "Name", "Years of experience""#;
    assert_eq!(said.as_deref(), Some(want));
}

/// Who fills in a form by rules of their own also says when it is sent.
#[test]
fn a_planner_with_its_own_rules_does_not_wait() {
    let (forms, screen) = (Forms::default(), screen(page(COURSE)));
    forms.next_steps(true);
    assert_eq!(forms.press(&screen, "Register"), "");
    forms.next_steps(false);
    assert_eq!(
        forms.press(&screen, "Register"),
        r#"still empty: "Evening""#
    );
}
