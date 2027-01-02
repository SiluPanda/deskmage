use super::*;

const END: Month = 2027 * 12;

fn parts(text: &str, headings: &[&str]) -> Vec<String> {
    let headings: Vec<String> = headings.iter().map(|h| label_key(h)).collect();
    let all = found(text, &headings, END);
    let part = |s: &Stretch| format!("{}: {} months", s.about, s.to - s.from);
    all.iter().map(part).collect()
}

fn asks(name: &str, hint: &str) -> Field {
    Field {
        nth: 0,
        at: vec![0],
        group: None,
        name: name.into(),
        hint: hint.into(),
        must: false,
        optional: false,
        takes: Takes::Number,
        holds: None,
        shape: None,
        order: None,
        by: super::super::form::By::Value,
    }
}

#[test]
fn each_stretch_has_the_lines_about_it() {
    let cv = "Ada\nWork\nBaker\nJanuary 2020 to present\nMill Lane\nFull-time\n\
              Courier\nJan. 2018 – Dec 2019\nFleet One\nPart-time\nEducation\nMaster";
    let want = [
        "Baker, Mill Lane, Full-time: 84 months",
        "Courier, Fleet One, Part-time: 23 months",
    ];
    assert_eq!(parts(cv, &["Work", "Education"]), want);
    // Without headings the end of the last shows where one starts.
    let end = cv.split("\nEducation").next().unwrap();
    assert_eq!(parts(end, &[]), want);
    // The dates first, and one that says less than the others.
    let homes = "2020 - now\nElm Row 3\nrented\n2016 - 2020\nLake View\nowned";
    let want = [
        "Elm Row 3, rented: 84 months",
        "Lake View, owned: 48 months",
    ];
    assert_eq!(parts(homes, &[]), want);
    let less = "Gardener\n2019 to now\nParkside\nPaid\nHelper\n2015 to 2019\nUnpaid";
    let want = [
        "Gardener, Parkside, Paid: 96 months",
        "Helper, Unpaid: 48 months",
    ];
    assert_eq!(parts(less, &[]), want);
    // Empty lines between them.
    let apart = "Lead, Tern Ltd\n10/2020 - 10/2024\npermanent\n\nLeave\n10/2018 - 10/2020";
    let want = ["Lead, Tern Ltd, permanent: 48 months", "Leave: 24 months"];
    assert_eq!(parts(apart, &[]), want);
}

#[test]
fn a_line_can_say_all_of_it() {
    let lines = "Skills\n2021 - now: Supervisor, Pennine\n2016 - 2021: Operative (weekends)";
    let want = [
        "Supervisor, Pennine: 72 months",
        "Operative (weekends): 60 months",
    ];
    assert_eq!(parts(lines, &["Skills"]), want);
    let prose = "Piano with Ms. Ito from 2009 to 2015, on my own from 2015 to 2019, then again \
                 since 2019.";
    let want = [
        "Piano with Ms. Ito from: 72 months",
        "on my own from: 48 months",
        "then again: 96 months",
    ];
    assert_eq!(parts(prose, &[]), want);
    let after = "Army 2003 to 2007, fire brigade 2011-2024.";
    assert_eq!(
        parts(after, &[]),
        ["Army: 48 months", "fire brigade: 156 months"]
    );
    // No stretch: a phone number, a room, an order, and a day.
    for none in [
        "555 2019 - 2020 88",
        "2019",
        "9 to 5",
        "14 March 2027, 2020-03-01",
    ] {
        assert!(parts(none, &[]).len() <= 1, "{none}");
    }
}

#[test]
fn those_that_count_are_added_up() {
    let text = "Baker 2010 to 2014\nCourier 2014 to 2016\nBaker 2012 to 2017\nBaker since 2020";
    let field = asks("Total years as a baker", "Up to July 2026");
    let mut all = Stretches::of(&field, text, &[], None).unwrap();
    let rule = r#"root ::= "1: " ("Yes" | "No") "\n" "2: " ("Yes" | "No") "\n" "3: " ("Yes" | "No") "\n" "4: " ("Yes" | "No")"#;
    assert_eq!(all.grammar().trim_end(), rule);
    assert_eq!(all.line("1: Yes"), None);
    // Nothing is lost by a line that says nothing.
    assert_eq!(all.line("1: Yes"), None);
    assert_eq!((all.line("2: No"), all.line("3: Yes")), (None, None));
    // 2010 to 2017, and six and a half years.
    assert_eq!(all.line("4: Yes"), Some(Some("13".into())));
    let mut none = Stretches::of(&field, "Courier 2014 to 2016", &[], None).unwrap();
    assert_eq!(none.line("1: No"), Some(None));
    let mut months = Stretches::of(
        &asks("Months abroad", ""),
        "Rome, 3/2020 to 6/2020",
        &[],
        None,
    );
    assert_eq!(months, None, "nobody knows today's date");
    let today = Day::read("Tuesday, December 29, 2026");
    months = Stretches::of(
        &asks("Months abroad", ""),
        "Rome, 3/2020 to 6/2020",
        &[],
        today,
    );
    assert_eq!(months.unwrap().line("1: Yes"), Some(Some("3".into())));
}

#[test]
fn only_a_field_that_asks_how_long_is_meant() {
    let today = Day::read("Tuesday, December 29, 2026");
    let of = |name: &str, text: &str| Stretches::of(&asks(name, ""), text, &[], today).is_some();
    let text = "Baker 2010 to 2014";
    assert!(of("Years of experience", text));
    for other in [
        "Age in years",
        "Number of children",
        "Notice period in months",
    ] {
        assert!(!of(other, text), "{other}");
    }
    // The text says it, or says nothing of the kind.
    assert!(!of(
        "Years of experience",
        "Baker 2010 to 2014. 12 years of experience."
    ));
    assert!(!of("Years of experience", "Baker"));
}
