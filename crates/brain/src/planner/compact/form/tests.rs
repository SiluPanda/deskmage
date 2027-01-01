use deskmage_core::snapshot::ElementSource;
use deskmage_core::token::ElementToken;

use super::*;

/// A tree as `tests/data/forms.txt` has it: two spaces for each level, a role,
/// where it is, a name, and a value if there is one.
pub(crate) fn tree(text: &str) -> Vec<Element> {
    let mut elements: Vec<Element> = Vec::new();
    let mut around: Vec<u32> = Vec::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let deep = (line.len() - line.trim_start().len()) / 2;
        let (role, rest) = line.trim().split_once(" [").unwrap();
        let (frame, rest) = rest.split_once("] ").unwrap();
        let [x, y, w, h] = frame
            .split(", ")
            .map(|n| n.parse().unwrap())
            .collect::<Vec<f64>>()[..]
        else {
            panic!("{line}");
        };
        let mut texts = serde_json::Deserializer::from_str(rest).into_iter::<String>();
        let label = texts.next().unwrap().unwrap();
        let value = rest[texts.byte_offset()..].trim().strip_prefix("= ");
        let i = u32::try_from(elements.len()).unwrap();
        around.truncate(deep);
        elements.push(Element {
            token: ElementToken::new(7, i),
            source: ElementSource::Ax,
            role: Role::from_name(role),
            label,
            value: value.map(|v| serde_json::from_str(v).unwrap()),
            frame: Rect::new(x, y, w, h),
            enabled: true,
            focused: false,
            selected: false,
            secure: false,
            parent: around.last().copied(),
            identity: 0,
        });
        around.push(i);
    }
    elements
}

/// The fields as one line each.
fn fields(elements: &[Element]) -> Vec<String> {
    let line = |f: &Field| {
        let mut l = f.name.clone();
        l.push_str(if f.must { "*" } else { "" });
        if !f.hint.is_empty() {
            l.push_str(&format!(" ({})", f.hint));
        }
        l.push_str(&format!(": {:?}", f.takes));
        if let Some(h) = &f.holds {
            l.push_str(&format!(" = {h}"));
        }
        l
    };
    read(elements, 0).iter().map(line).collect()
}

const FIRST: [&str; 7] = [
    "First name*: Text",
    "Last name: Text",
    "Email: Text",
    "Phone: Text",
    "Street: Text",
    "ZIP code: Text",
    "Hours per week (At least two.): Number",
];
const SECOND: [&str; 8] = [
    "Highest level of education: Entry = Choose one…",
    "Country: Entry = Argentina",
    "Earliest start date: Day",
    r#"Do you have a driving licence?: One(["Yes", "No"])"#,
    r#"Languages (Tick all that you speak.): Any(["English", "French", "German", "Spanish"])"#,
    "Preferred shift: Entry = Please choose",
    "Why do you want to help?: Text",
    "I have read the house rules: Tick",
];

/// One page as six browsers gave it, in two halves. On Windows the last fields
/// were out of view.
#[test]
fn a_form_reads_the_same_in_every_browser() {
    let all = include_str!("../../../../tests/data/forms.txt");
    let pages: Vec<&str> = all.split("== ").filter(|p| !p.is_empty()).collect();
    assert_eq!(pages.len(), 11);
    for page in pages {
        let (which, text) = page.split_once('\n').unwrap();
        let want: Vec<&str> = match which {
            // This one shows all at once.
            "Chrome on macOS, 1" => FIRST.iter().chain(&SECOND).copied().collect(),
            w if w.ends_with('1') => FIRST.to_vec(),
            _ => SECOND.to_vec(),
        };
        let got = fields(&tree(text));
        let seen = if which.contains("Windows") {
            5
        } else {
            want.len()
        };
        assert!(got.len() >= seen, "{which}: {got:#?}");
        for (got, want) in got.iter().zip(want) {
            // Here a caption is a single text, whatever is in it.
            let one = "Languages Tick all that you speak.: ";
            let got = got.replace(one, "Languages (Tick all that you speak.): ");
            assert_eq!(got, want, "{which}");
        }
    }
}

/// A small page without any frames, as a layout that says nothing.
pub(crate) fn page(lines: &str) -> Vec<Element> {
    let mut y = 0;
    let all = lines.lines().filter(|l| !l.trim().is_empty()).map(|l| {
        let l = l.strip_prefix("        ").unwrap_or(l);
        let deep = l.len() - l.trim_start().len();
        let (role, rest) = l.trim().split_once(' ').unwrap();
        y += 30;
        format!("{}{role} [0, {y}, 100, 20] {rest}\n", " ".repeat(deep))
    });
    tree(&all.collect::<String>())
}

#[test]
fn what_is_said_near_a_field_is_about_it_or_the_next() {
    let form = page(
        r#"
        web_area "Sign up"
          heading "Sign up"
          static_text "It takes two minutes."
          static_text "* Your name:"
          text_field "* Your name:" = ""
          static_text "As in your passport."
          heading "Where you live"
          static_text "Town (required)"
          text_field "" = "Bergen"
          static_text "Newsletter"
          radio_button "Every week" = "0"
          static_text "Every week"
          radio_button "Never" = "1"
          static_text "Never"
          static_text "Password"
          secure_text_field "Password" = ""
          check_box "I agree to the terms" = "0"
          search_field "Search this site" = ""
          button "Join"
          static_text "We never share your data."
        "#,
    );
    let want = [
        "Your name* (As in your passport.): Text",
        "Town*: Text = Bergen",
        r#"Newsletter: One(["Every week", "Never"]) = Never"#,
        "Password: Secret",
        "I agree to the terms: Tick",
    ];
    assert_eq!(fields(&form), want);
    let all = read(&form, 0);
    let promises: Vec<&str> = all
        .iter()
        .filter(|f| f.is_a_promise())
        .map(|f| &*f.name)
        .collect();
    assert_eq!(promises, ["I agree to the terms"]);
}

#[test]
fn a_question_names_every_field_and_what_it_takes() {
    let form = page(
        r#"
        web_area "Volunteers"
          text_field "Name" = ""
          text_field "Hours per week" = ""
          date_field "First day"
            text_field "Month" = "0"
            text_field "Day" = "0"
            text_field "Year" = "0"
          group "Shift"
            radio_button "Morning" = "0"
            radio_button "Evening, or \"late\"" = "0"
          group "Languages"
            check_box "English" = "0"
            check_box "French, Belgian" = "0"
            check_box "French" = "1"
          check_box "I have a car" = "0"
        "#,
    );
    let all = read(&form, 0);
    let asked: Vec<&Field> = all.iter().collect();
    let want = r#"Text:
Ada Byron, London

Fields:
1. Name
2. Hours per week: a number
3. First day: the date, as the text has it
4. Shift: Morning / Evening, or "late"
5. Languages: any of English, French, Belgian, French
6. I have a car: Yes / No"#;
    assert_eq!(question("Ada Byron, London", &asked), want);
    // With nothing else to answer, no answer is one of the choices.
    let alone = [3, 4, 5].map(|i| question("Ada", &[&all[i]]));
    let alone = alone.map(|q| q.rsplit_once('\n').unwrap_or_default().1.to_string());
    let want = [
        "1. Shift: - / Morning / Evening, or \"late\"",
        "1. Languages: - or any of English, French, Belgian, French",
        "1. I have a car: - / Yes / No",
    ];
    assert_eq!(alone, want);
    let rules = grammar(&asked);
    let root = r#"root ::= "1: " line "\n" "2: " sum "\n" "3: " words "\n" "4: " (("Morning" | "Evening, or \"late\"") | "-") "\n" "5: " (("English" | "French, Belgian" | "French") (", " ("English" | "French, Belgian" | "French"))* | "-") "\n" "6: " ("Yes" | "No" | "-")"#;
    assert_eq!(rules.lines().next(), Some(root));

    let told = |n: usize, said: &str| -> Vec<String> {
        let steps = steps(&form, &all[n - 1], said);
        let told = steps.iter().map(|a| match a {
            Action::SetValue { target, value } => {
                format!("{}={value}", target.label.clone().unwrap_or_default())
            }
            other => panic!("{other:?}"),
        });
        told.collect()
    };
    assert_eq!(told(1, "Ada Byron"), ["Name=Ada Byron"]);
    assert_eq!(told(3, "2027-01-18"), ["First day=2027-01-18"]);
    assert_eq!(
        told(4, r#"Evening, or "late""#),
        [r#"Evening, or "late"=1"#]
    );
    // The one that is ticked stays so, and is not touched.
    let languages = "French, Belgian, French, English";
    assert_eq!(told(5, languages), ["English=1", "French, Belgian=1"]);
    assert_eq!(told(6, "Yes"), ["I have a car=1"]);
    assert!(told(6, "No").is_empty());
}

#[test]
fn an_answer_counts_only_if_the_text_says_so() {
    assert_eq!(answer("3: 2027-01-18"), Some((3, Some("2027-01-18"))));
    assert_eq!(answer("12. Ada Byron "), Some((12, Some("Ada Byron"))));
    assert_eq!(answer("4: -"), Some((4, None)));
    assert_eq!(answer("4:"), Some((4, None)));
    assert_eq!(answer("Here are the fields"), None);

    let field = |takes| Field::new(0, "x", takes);
    let text = "Ada Byron · 12 St James's Square, London\nada@example.org";
    let written = |said: &str| wanted(&field(Takes::Text), said, text, None);
    assert_eq!(written("Ada  Byron").as_deref(), Some("Ada Byron"));
    assert_eq!(written("London").as_deref(), Some("London"));
    assert_eq!(
        written("ada@example.org").as_deref(),
        Some("ada@example.org")
    );
    // Neither what it does not say, nor half a word of it.
    assert_eq!(written("Ada Lovelace"), None);
    assert_eq!(written("Lond"), None);
    assert_eq!(written("·"), None);
}

#[test]
fn a_number_is_worked_out() {
    let of = |s: &str| wanted(&Field::new(0, "x", Takes::Number), s, "", None);
    for (sum, want) in [
        ("7", "7"),
        ("(12 - 9) + 4 * 2", "11"),
        ("(2026 - 2019) + (2018 - 2015)", "10"),
        ("2.5 * 4", "10"),
        ("0.75 + 1", "1.75"),
        ("1 - 1.25", "-0.25"),
        ("10.5", "10.50"),
    ] {
        assert_eq!(of(sum).as_deref(), Some(want), "{sum}");
    }
    for no in ["", "seven", "7 +", "(7", "1.234", "99999999999999999999"] {
        assert_eq!(of(no), None, "{no}");
    }
}

#[test]
fn a_year_is_not_a_number_of_years() {
    for name in ["Year", "Year you started your current job", "Birth year"] {
        assert!(asks_for_a_year(name), "{name}");
    }
    for name in [
        "Total years of full-time work",
        "Years with us",
        "Income per year",
        "Kilometres a year",
        "Number of trips in the year",
        "Yearly fee",
    ] {
        assert!(!asks_for_a_year(name), "{name}");
    }
    // It has to be in the text, as a word of its own.
    let of = |said: &str| {
        wanted(
            &Field::new(0, "Year", Takes::Year),
            said,
            "since 2021, no. 20199",
            None,
        )
    };
    assert_eq!(of("2021"), Some("2021".into()));
    assert_eq!(of("2019"), None);
}

/// The model copies a date, and the digits are made of it here. One that is
/// not in the text has been made up.
#[test]
fn a_date_is_copied_and_then_put_in_digits() {
    let day = |name: &str, said: &str, text: &str| {
        let field = Field::new(0, name, Takes::Day);
        wanted(&field, said, text, Some("Tuesday, December 29, 2026"))
    };
    let cv = "Work\nJanuary 2021 to present\nLiterature, 2013\nCan start on: 1 March 2027";
    for said in [
        "1 March 2027",
        "2027-03-01",
        "March 1, 2027",
        "on 1 March 2027",
    ] {
        let got = day("Earliest start date", said, cv);
        assert_eq!(got.as_deref(), Some("2027-03-01"), "{said}");
    }
    for made_up in [
        "2021-01-01",
        "2013-01-01",
        "January 2021",
        "2 March 2027",
        "soon",
    ] {
        assert_eq!(day("Earliest start date", made_up, cv), None, "{made_up}");
    }
    let born = |said: &str| day("Date of birth", said, said);
    for said in [
        "4 May 1988",
        "May 4th, 1988",
        "4th of May 1988",
        "Wednesday, 4 May 1988",
        "04.05.1988",
    ] {
        assert_eq!(born(said).as_deref(), Some("1988-05-04"), "{said}");
    }
    assert_eq!(born("4 May"), None);
    assert_eq!(born("31 February 1988"), None);
    // Only another date tells which of the two is the month.
    assert_eq!(born("4/5/1988"), None);
    let text = "From 12/11/2026 to 14/11/2026";
    assert_eq!(
        day("From", "12/11/2026", text).as_deref(),
        Some("2026-11-12")
    );
    let text = "From 11/12/2026 to 11/14/2026";
    assert_eq!(
        day("From", "11/12/2026", text).as_deref(),
        Some("2026-11-12")
    );
    let text = "We stay from 12 to 14 November 2026.";
    assert_eq!(
        day("From", "12 November 2026", text).as_deref(),
        Some("2026-11-12")
    );
    // A day to come needs no year.
    let text = "Could you come on 14 January, or next Monday?";
    assert_eq!(
        day("First choice", "14 January", text).as_deref(),
        Some("2027-01-14")
    );
    assert_eq!(
        day("Second choice", "next Monday", text).as_deref(),
        Some("2027-01-04")
    );

    let month = |said: &str| wanted(&Field::new(0, "Since", Takes::Month), said, cv, None);
    assert_eq!(month("January 2021").as_deref(), Some("2021-01"));
    assert_eq!(month("2021-01").as_deref(), Some("2021-01"));
    assert_eq!(month("1 March 2027").as_deref(), Some("2027-03"));
    assert_eq!(month("May 2020"), None);
}

/// People write a day as they speak, and without the year. The field tells what
/// comes first in "3/12", whether it has been, and how it is written there.
#[test]
fn a_day_is_read_as_it_is_said() {
    use crate::task::days::{Notation, Order};
    let of = |name: &str, hint: &str, order: Option<Order>, said: &str| {
        let mut field = Field::new(0, name, Takes::Day);
        field.say(hint);
        field.order = order;
        let text = format!("Dana Whitfield, {said}, 2 people");
        wanted(&field, said, &text, Some("Tuesday, December 29, 2026"))
    };
    let (us, uk) = (Some(Order::MonthDayYear), Some(Order::DayMonthYear));
    for (name, hint, order, said, want) in [
        ("Date", "", None, "15 September", "2027-09-15"),
        ("Date", "", None, "the 12th", "2027-01-12"),
        ("Date", "", None, "28/06", "2027-06-28"),
        ("Date", "", us, "3/12", "2027-03-12"),
        ("Date", "", uk, "3/12", "2027-12-03"),
        ("Fecha", "", None, "el 18 de febrero", "2027-02-18"),
        ("Fecha", "", None, "mañana", "2026-12-30"),
        ("Fecha", "", None, "el próximo viernes", "2027-01-01"),
        ("Datum", "", None, "am 2. Februar", "2027-02-02"),
        ("Date", "", None, "1er avril", "2027-04-01"),
        ("Data", "", None, "1 de julho", "2027-07-01"),
        // It has been.
        ("Date of Purchase", "", None, "12 September", "2026-09-12"),
        ("Kaufdatum", "", None, "am 2. Februar", "2026-02-02"),
        (
            "Date",
            "When did you lose it?",
            None,
            "last Friday",
            "2026-12-25",
        ),
        // A field for text says how.
        ("Date", "DD/MM/YYYY", None, "15 September", "15/09/2027"),
        ("Date (MM/DD/YYYY)", "", None, "15 September", "09/15/2027"),
        ("Datum", "TT.MM.JJJJ", None, "am 2. Februar", "02.02.2027"),
        ("Date", "MM/DD/YYYY", None, "3/12", "03/12/2027"),
        ("Born on", "DD/MM/YYYY", None, "4/5/1988", "04/05/1988"),
        ("Date of birth", "", us, "4/5/1988", "1988-04-05"),
        ("Date of birth", "", uk, "4 May 1988", "1988-05-04"),
    ] {
        let got = of(name, hint, order, said);
        assert_eq!(got.as_deref(), Some(want), "{name}, {hint}: {said}");
    }
    for (name, said) in [
        ("Date of birth", "4 May"),
        ("Fecha de nacimiento", "4 de mayo"),
        // Nobody knows which is the month.
        ("Date", "3/12"),
        ("Date", "2 people"),
    ] {
        assert_eq!(of(name, "", None, said), None, "{name}: {said}");
    }
    // Where a page says it, and of what.
    let form = page(
        r#"
        web_area "Book"
          static_text "Arrival"
          text_field "Arrival" = ""
            static_text "TT.MM.JJJJ"
          static_text "Departure"
          static_text "Format: DD/MM/YYYY"
          text_field "Departure" = ""
          static_text "First call"
          static_text "DD/MM/YYYY HH:MM"
          text_field "First call" = ""
          date_field "Visit"
            text_field "Month Visit" = "0"
            text_field "Day Visit" = "0"
            text_field "Year Visit" = "0"
          button "Book"
        "#,
    );
    let all = read(&form, 0);
    let shape = |f: &Field| f.shape.map(|s: Notation| s.digits(2027, 2, 1));
    let got: Vec<_> = all
        .iter()
        .map(|f| (&*f.name, f.takes.clone(), shape(f), f.order))
        .collect();
    let want = [
        ("Arrival", Takes::Day, Some("01.02.2027".into()), None),
        ("Departure", Takes::Day, Some("01/02/2027".into()), None),
        // A day alone would not do there.
        ("First call", Takes::Text, None, uk),
        ("Visit", Takes::Day, None, us),
    ];
    assert_eq!(got, want);
}

/// What only marks a field is no part of its name.
#[test]
fn a_form_says_what_it_needs_in_many_words() {
    for (label, name, must, optional) in [
        ("Phone *", "Phone", true, false),
        ("* Phone", "Phone", true, false),
        ("Phone (required)", "Phone", true, false),
        ("Phone - required", "Phone", true, false),
        ("Phone [Required]:", "Phone", true, false),
        ("Telefon (Pflichtfeld)", "Telefon", true, false),
        ("Téléphone (obligatoire)", "Téléphone", true, false),
        ("Telefone (obrigatório)", "Telefone", true, false),
        ("Telefoon (verplicht)", "Telefoon", true, false),
        ("Phone (optional)", "Phone", false, true),
        ("Telefon (freiwillig)", "Telefon", false, true),
        ("Telefone (opcional)", "Telefone", false, true),
        // That is what they are about.
        ("Service required", "Service required", false, false),
        ("Phone (home)", "Phone (home)", false, false),
        ("Notes, if any", "Notes, if any", false, false),
    ] {
        let f = Field::new(0, label, Takes::Text);
        assert_eq!((&*f.name, f.must, f.optional), (name, must, optional));
    }
    let mut f = Field::new(0, "Phone", Takes::Text);
    f.say("This field is required");
    assert_eq!((&*f.hint, f.must), ("", true));
    f.say("With the area code. Required for texts.");
    assert_eq!(f.hint, "With the area code. Required for texts.");
}

/// Each thing of a list has to be in the text, the list need not be.
#[test]
fn a_list_is_made_of_what_the_text_has() {
    let text = "I am allergic to penicillin and to walnuts. My sister is Leila Haddad.";
    let written = |said: &str| wanted(&Field::new(0, "Allergies", Takes::Text), said, text, None);
    for said in [
        "penicillin and walnuts",
        "penicillin, walnuts",
        "walnuts; penicillin",
    ] {
        assert_eq!(written(said).as_deref(), Some(said));
    }
    for said in ["penicillin and peanuts", "penicillin, Leila Lovelace"] {
        assert_eq!(written(said), None, "{said}");
    }
}

/// Asked about little else, the small model left out one of three.
#[test]
fn what_a_list_has_besides_is_ticked_too() {
    let of = [
        "Baking",
        "C",
        "C#",
        "Excel",
        "First aid",
        "Health and safety",
        "Welding",
    ];
    let told = |(name, hint): (&str, &str), said: &str, text: &str, asks: &str| {
        let takes = Takes::Any(of.map(str::to_string).to_vec());
        let mut field = Field::new(0, name, takes);
        field.say(hint);
        all_of_its_list(&field, said, text, asks).unwrap_or_else(|| said.to_string())
    };
    const ASKS: &str = "fill in the application from my CV and save it";
    let skills = |said: &str, text: &str| {
        let question = ("Skills", "Tick those on your CV.");
        told(question, said, text, ASKS)
    };

    let all = "Baking, First aid, Welding";
    for text in [
        "Skills\nBaking, First aid, Welding\nOther details\nOpen to relocating: Yes",
        "Skills: Welding, baking and first aid.",
        "- Skills: Welding; Baking; First aid",
        "Languages: Dutch, English. Skills: Baking, First aid, and Welding. Phone: 555 0100",
        "Baking · Carpentry · First aid · Welding",
        "Skills|Baking|First aid|Welding",
    ] {
        for said in ["First aid, Welding", "Baking, Welding", all] {
            assert_eq!(skills(said, text), all, "{said}, of {text}");
        }
    }
    let safe = "Health and safety, Welding, Excel";
    assert_eq!(
        skills("Excel, Welding", safe),
        "Excel, Health and safety, Welding"
    );
    assert_eq!(
        skills("C#, Excel", "Excel, C#, Welding"),
        "C#, Excel, Welding"
    );

    for (said, text) in [
        // It may be a list to choose from.
        ("Baking", "Baking, Excel, Welding"),
        ("Baking, Excel", "Baking, Excel, First aid, Welding"),
        // The text says what is chosen, or what is not.
        (
            "Baking, Welding",
            "Courses: Baking, Excel, Welding. We take baking and welding.",
        ),
        (
            "Baking, Welding",
            "Courses: Baking, Excel, Welding. All but Excel, please.",
        ),
        ("Baking, Welding", "Baking, no Excel, Welding"),
        ("Baking, Welding", "Baking, Excel (long ago), Welding"),
        // These are no lists, or not one.
        (
            "Baking, Welding",
            "I like baking, Excel, first aid and welding.",
        ),
        ("Baking, Welding", "Baking, First aid\nWelding, Excel"),
        ("Baking, Welding", "Baking\nExcel\nWelding"),
        ("C#, Excel", "C#, Excel, C++"),
    ] {
        assert_eq!(skills(said, text), said, "{text}");
    }
    // It may want fewer than the text has.
    for (name, hint) in [
        ("Skills", "Choose up to two."),
        ("Your top 2 skills", ""),
        ("Skills (max. 2)", ""),
    ] {
        let (two, text) = ("Baking, Welding", "Baking, Excel, Welding");
        assert_eq!(told((name, hint), two, text, ASKS), two, "{name} {hint}");
    }
    // The user has said what to tick, and the small model was not told.
    for asks in [
        "fill in the application from my CV, but do not tick Excel",
        "fill in the application from my CV, and tick only welding",
        "fill in the application from my CV, with two of the skills",
    ] {
        let (two, text) = ("Baking, Welding", "Baking, Excel, Welding");
        assert_eq!(told(("Skills", ""), two, text, asks), two, "{asks}");
    }
}

/// What the model is asked before anything else is a question like any other.
#[test]
fn the_sample_is_as_long_as_most_forms() {
    let (text, fields) = sample();
    let fields: Vec<&Field> = fields.iter().collect();
    assert_eq!(fields.len(), 12);
    let asked = question(&text, &fields);
    assert!((1500..2500).contains(&asked.len()), "{}", asked.len());
    let rules = grammar(&fields);
    for rule in ["\"1: \" line", "\"4: \" words", "\"5: \" sum", "\"Garden\""] {
        assert!(rules.contains(rule), "{rules}");
    }
}

/// The boxes around things have names of marks in Chrome on Linux. A date in
/// one is still a field, and called by its own name.
#[test]
fn a_box_of_marks_has_no_name() {
    let form = r#"
        web_area "Flat"
          group "MM"
            static_text "Move-in date"
            date_field "Move-in date"
              text_field "Month Move-in date" = "0"
              text_field "Day Move-in date" = "0"
              text_field "Year Move-in date" = "0"
          group "MM"
            check_box "Cat" = "0"
            check_box "Dog" = "0"
        "#;
    let form = page(&form.replace('M', "\u{fffc}").replace("\u{fffc}o", "Mo"));
    let all = read(&form, 0);
    let told: Vec<String> = all
        .iter()
        .map(|f| format!("{}: {:?}", f.name, f.takes))
        .collect();
    assert_eq!(told, ["Move-in date: Day", "Cat: Tick", "Dog: Tick"]);
}

#[test]
fn a_number_may_be_written_in_another_way() {
    let text = "The garage says about 1,240 dollars, or $980.50 without paint. Since 2021.";
    let written = |said: &str| wanted(&Field::new(0, "Offer", Takes::Text), said, text, None);
    for said in ["1240", "1,240", "$1,240", "980.50", "$980.50"] {
        assert_eq!(written(said).as_deref(), Some(said));
    }
    for said in ["1250", "124", "1240 euros", "12.40"] {
        assert_eq!(written(said), None, "{said}");
    }
    let number = |name: &str, hint: &str| asks_for_a_number(name, hint);
    assert!(number("Used since the last reading in kWh", ""));
    assert!(!number("Name in full", ""));
    assert!(number("Vegetarian meals", "How many"));
    assert!(number("Estimated cost in dollars", ""));
    assert!(!number(
        "Phone number",
        "Tell us how many times we may call"
    ));
}

/// On Linux a field for a number is a text field like any other. "six" and
/// "48213 - 45107" are not for it.
#[test]
fn a_number_goes_in_as_digits() {
    let text = "We'll be six, and two don't eat gluten. Now 48213 kWh, a year ago 45107. \
                Twelve Oaks, open 9 - 5, from 2019, until 2021. Call 555 - 0125.";
    let written = |name: &str, said: &str| {
        let field = Field::new(0, name, Takes::Text);
        wanted(&field, said, text, None)
    };
    for (said, want) in [
        ("six", Some("6")),
        ("Two", Some("2")),
        // The text does not say that.
        ("three", None),
        ("48213 - 45107", Some("3106")),
        ("48213 - 45000", None),
        // These are no sums.
        ("Twelve Oaks", Some("Twelve Oaks")),
        ("9 - 5", Some("9 - 5")),
        ("555 - 0125", Some("555 - 0125")),
        ("2019 - 2021", None),
    ] {
        assert_eq!(written("Guests", said).as_deref(), want, "{said}");
    }
    assert_eq!(written("Guests in words", "six").as_deref(), Some("six"));
}

/// The names, hints and marks of fields that a page lays out in its own way.
#[test]
fn a_page_names_what_it_makes_of_buttons() {
    let form = page(
        r#"
        web_area "Casting"
          static_text "Full name required"
          text_field "Full name required" = ""
          static_text "Comments required"
          text_field "Comments required" = ""
          static_text "Number of references (optional)"
          button "-"
          static_text "0"
          button "+"
          static_text "Country"
          button "Select country"
          static_text "Preferred date"
          button "Choose a date"
          button "Choose file"
          static_text "Seats"
          button "-"
          text_field "Seats" = "2"
          button "+"
          static_text "Available at weekends"
          static_text "Choose one"
          radio_button "Yes" = "0"
          radio_button "No" = "0"
          button "Dispatch""#,
    );
    let want = [
        "Full name*: Text",
        "Comments*: Text",
        "Number of references: Number = 0",
        "Country: Entry",
        "Preferred date: Day",
        "Seats: Text = 2",
        r#"Available at weekends (Choose one): One(["Yes", "No"])"#,
    ];
    assert_eq!(fields(&form), want);
    let by: Vec<By> = read(&form, 0).iter().map(|f| f.by).collect();
    let value = By::Value;
    let want = [
        value,
        value,
        By::Counting,
        By::List,
        By::Looking,
        value,
        value,
    ];
    assert_eq!(by, want);
    // One alone may be a question.
    let form = page("web_area \"Trip\"\n  text_field \"Assistance required\" = \"\"");
    assert_eq!(fields(&form), ["Assistance required: Text"]);
}

/// The page says how it wants a date, and the browser shows it in another way.
#[test]
fn what_the_page_says_of_a_date_goes_before_the_browser() {
    let form = tree(
        r#"
web_area [0, 0, 400, 400] "Carpool"
  static_text [0, 40, 200, 20] "Pickup date"
  date_field [0, 62, 200, 30] "Pickup date"
    text_field [4, 66, 20, 20] "Month Pickup date" = "0"
    text_field [30, 66, 20, 20] "Day Pickup date" = "0"
    text_field [60, 66, 40, 20] "Year Pickup date" = "0"
  static_text [0, 94, 200, 18] "DD/MM/YYYY""#,
    );
    let field = &read(&form, 0)[0];
    assert_eq!(field.order, Some(Order::DayMonthYear));
    let today = Some("Friday, September 10, 2027");
    let want = wanted(field, "10/09", "carpool at 10:00 am on 10/09", today);
    assert_eq!(want.as_deref(), Some("2027-09-10"));
}

/// Whether a day has been is known by what the form asks for, or by what the user
/// says of it. What is to come is so in any case.
#[test]
fn a_day_has_been_if_the_form_or_the_user_says_so() {
    let day = |label: &str, said: &str, text: &str| {
        let field = Field::new(0, label, Takes::Day);
        wanted(&field, said, text, Some("Friday, November 19, 2027"))
    };
    let of = |label, said, text| day(label, said, text).unwrap_or_default();
    assert_eq!(
        of("Besuchsdatum", "2. Februar", "da war am 2. Februar"),
        "2027-02-02"
    );
    assert_eq!(
        of("Date", "2 February", "I was there on 2 February"),
        "2027-02-02"
    );
    assert_eq!(
        of("Date", "2 February", "a table on 2 February"),
        "2028-02-02"
    );
    assert_eq!(
        of("Date", "2 February", "I was hoping for 2 February"),
        "2028-02-02"
    );
    assert_eq!(
        of("When did you visit?", "tomorrow", "put in tomorrow"),
        "2027-11-20"
    );
    assert_eq!(
        of("When did you visit?", "2 February", "2 February"),
        "2027-02-02"
    );
}

#[test]
fn a_button_can_say_to_choose_or_count() {
    for (label, name, is) in [
        ("Choose…", "", true),
        ("-- Select --", "", true),
        ("Select an option", "", true),
        ("Bitte wählen", "", true),
        ("Selecciona una opción", "", true),
        ("Select country", "Country", true),
        ("Select country", "City", false),
        ("Select all", "Days", false),
        ("Choose file", "Photo", false),
        ("Submit", "", false),
        ("", "", false),
    ] {
        assert_eq!(says_to_choose(label, name), is, "{label}");
    }
    for (label, less, more) in [
        ("−", true, false),
        ("+", false, true),
        ("Remove one", true, false),
        ("Increase adults", false, true),
        ("Anzahl erhöhen", false, true),
        ("Book", false, false),
    ] {
        assert_eq!(counts(label), (less, more), "{label}");
    }
    for label in [
        "09:00",
        "9:30 am",
        "10.15",
        "4 pm",
        "10:00 - 11:00",
        "14h30",
        "18:00 Uhr",
    ] {
        assert!(is_a_time(label), "{label}");
    }
    for label in [
        "12",
        "Morning",
        "09:00, 10:00, 11:00",
        "am",
        "25:00",
        "Room 9:00",
        "",
    ] {
        assert!(!is_a_time(label), "{label}");
    }
}

/// What has scrolled out of view is said to be at the edge, all of it. The name of
/// a question there does not belong to the one before.
#[test]
fn a_question_goes_by_its_own_name_and_not_by_a_note_in_it() {
    let form = tree(
        r#"
web_area [4, 87, 1092, 809] "Casting call"
  group [18, 514, 1049, 74] "Musical skills"
    static_text [30, 514, 89, 20] "Musical skills"
    group [30, 538, 1025, 17] "Check all that apply"
      static_text [30, 539, 103, 14] "Check all that apply"
    check_box [34, 558, 14, 13] "Singing" = "0"
    check_box [126, 558, 14, 13] "Dancing" = "0"
  group [16, 615, 1053, 39] "Available for weekends"
    group [16, 615, 1053, 17] "Required for rehearsals"
      static_text [16, 616, 122, 14] "Required for rehearsals"
    radio_button [21, 634, 13, 14] "Yes" = "0"
    radio_button [90, 634, 14, 14] "No" = "0"
  group [16, 665, 1053, 39] "How do you get here? Pick one"
    static_text [16, 665, 122, 14] "How do you get here?"
    static_text [16, 680, 122, 14] "Pick one"
    radio_button [21, 695, 13, 14] "By bus" = "0"
    radio_button [90, 695, 14, 14] "On foot" = "0"
  group [16, 715, 1053, 39] "Shirt size"
    static_text [16, 715, 122, 14] "Question 4 of 4"
    static_text [16, 730, 122, 14] "Shirt size"
    radio_button [21, 745, 13, 14] "Small" = "0"
    radio_button [90, 745, 14, 14] "Large" = "0""#,
    );
    let want = [
        r#"Musical skills (Check all that apply): Any(["Singing", "Dancing"])"#,
        r#"Available for weekends (Required for rehearsals): One(["Yes", "No"])"#,
        r#"How do you get here? (Pick one): One(["By bus", "On foot"])"#,
        r#"Shirt size (Question 4 of 4): One(["Small", "Large"])"#,
    ];
    assert_eq!(fields(&form), want);
}

#[test]
fn a_name_out_of_view_is_still_one() {
    let form = tree(
        r#"
web_area [0, 100, 400, 400] "Casting"
  check_box [8, 100, 14, 0] "Dancing" = "0"
  check_box [8, 100, 14, 0] "Choral" = "0"
  static_text [0, 100, 300, 0] "Available for weekends"
  static_text [0, 103, 200, 15] "Required for rehearsals"
  radio_button [8, 122, 14, 14] "Yes" = "0"
  radio_button [60, 122, 14, 14] "No" = "0""#,
    );
    let last = fields(&form).pop().unwrap_or_default();
    let want = r#"Available for weekends (Required for rehearsals): One(["Yes", "No"])"#;
    assert_eq!(last, want);
}
