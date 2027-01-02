use super::*;
use crate::geometry::Rect;
use crate::snapshot::{NativeHandle, RawElement};

/// A tree, by how far each line of it is set in.
fn tree(lines: &str) -> Vec<RawElement> {
    let mut all: Vec<RawElement> = Vec::new();
    let mut within: Vec<(usize, u32)> = Vec::new();
    for line in lines.lines().filter(|l| !l.trim().is_empty()) {
        let deep = line.len() - line.trim_start().len();
        within.retain(|(d, _)| *d < deep);
        let (role, label) = line.trim().split_once(' ').unwrap_or((line.trim(), ""));
        let n = all.len() as u32;
        all.push(RawElement {
            handle: NativeHandle(u64::from(n)),
            identity: u64::from(n) + 1,
            role: Role::from_name(role),
            label: label.into(),
            value: None,
            frame: Rect::default(),
            enabled: true,
            focused: false,
            selected: false,
            secure: false,
            parent: within.last().map(|(_, n)| *n),
        });
        within.push((deep, n));
    }
    all
}

/// What tells the `nth` one that is called so from the others.
fn telling(lines: &str, label: &str, nth: usize) -> Option<Vec<String>> {
    let all = tree(lines);
    let mut its = (0..all.len()).filter(|k| all[*k].label == label);
    let i = its.nth(nth).unwrap();
    let beside = beside(&all, i, |_| true)?;
    let label = |k: usize| all[k].label.clone();
    Some(beside.telling.into_iter().map(label).collect())
}

const MAILS: &str = "
window Mail
  button New
  heading Inbox
  table
    row
      cell
        static_text Tom
      cell
        static_text Lunch?
        static_text 12:03
      cell
        button Reply
        button Delete
    row
      cell
        static_text Anna
      cell
        static_text Report
        static_text 11:40
      cell
        button Reply
        button Delete
    row
      cell
        static_text Tom
      cell
        static_text Holiday
        static_text 9:15
      cell
        button Reply
        button Delete
";

#[test]
fn a_row_tells_whose_button_it_is() {
    assert_eq!(
        telling(MAILS, "Delete", 1).unwrap(),
        ["11:40", "Report", "Anna"]
    );
    // There are two of him, and not one in each row.
    assert_eq!(
        telling(MAILS, "Reply", 0).unwrap(),
        ["12:03", "Lunch?", "Tom"]
    );
    assert_eq!(telling(MAILS, "New", 0), None);
    assert_eq!(telling(MAILS, "Report", 0), None);
}

#[test]
fn what_comes_between_two_of_them_tells_where_there_are_no_rows() {
    let page = "
web_area Shop
  heading Offers
  static_text A boat
  static_text 20 feet
  button Buy
  static_text A kite
  button Buy
  static_text A tent
  button Buy
  static_text About us
";
    assert_eq!(
        telling(page, "Buy", 0).unwrap(),
        ["20 feet", "A kite", "A boat", "Offers"]
    );
    assert_eq!(telling(page, "Buy", 1).unwrap(), ["A kite", "A tent"]);
    // The boxes come first here.
    let page = "
web_area To do
  check_box
  static_text Milk
  check_box
  static_text Bread
";
    assert_eq!(telling(page, "", 1).unwrap(), ["Milk", "Bread"]);
}

#[test]
fn cells_right_in_a_table_are_a_row_as_far_as_the_next_button() {
    let page = "
window People
  table
    cell Anna
    cell
      button Delete
    cell Tom
    cell
      button Delete
    cell Kim
    cell
      button Delete
";
    assert_eq!(telling(page, "Delete", 1).unwrap(), ["Tom", "Kim"]);
}

#[test]
fn what_a_button_does_tells_only_if_nothing_else_does() {
    let page = "
window People
  list
    row
      button Anna
      button Delete
    row
      button Tom
      button Delete
";
    assert_eq!(telling(page, "Delete", 1).unwrap(), ["Tom"]);
    let page = "
window People
  list
    row
      static_text Anna
      button Follow
      button Delete
    row
      static_text Tom
      button Followed
      button Delete
";
    assert_eq!(telling(page, "Delete", 1).unwrap(), ["Tom"]);
}

#[test]
fn a_button_of_that_name_in_another_part_of_the_app_is_no_row() {
    let page = "
window Mail
  toolbar
    button Delete
  table
    row
      static_text Tom
      button Delete
";
    assert_eq!(telling(page, "Delete", 0), None);
    assert_eq!(telling(page, "Delete", 1), None);
}

#[test]
fn rows_that_all_say_the_same_tell_nothing() {
    let page = "
window Files
  list
    row
      static_text Untitled
      button Delete
    row
      static_text Untitled
      button Delete
";
    assert_eq!(telling(page, "Delete", 1).unwrap(), [] as [&str; 0]);
}

#[test]
fn the_heading_over_a_button_is_the_last_one_before_it() {
    let all = tree(
        "
window Browser
  heading Tabs
  web_area Shop
    heading Cart
    static_text Two boats
    button Pay
    heading Help
",
    );
    let at = |label: &str| all.iter().position(|e| e.label == label).unwrap();
    assert_eq!(heading_over(&all, at("Pay")), Some(at("Cart")));
    assert_eq!(heading_over(&all, at("Cart")), None);
}

#[test]
fn numbers_go_on() {
    for (was, is) in [
        ("43 %", "47 %"),
        ("59 s left", "1,000 s left"),
        ("2 minutes ago", "3 minutes ago"),
        ("12MB of 700MB", "31MB of 700MB"),
        ("0:59", "1:01"),
    ] {
        assert!(went_on(was, is), "{was} {is}");
    }
    for (was, is) in [
        ("Order 12", "Order 13"),
        ("May 3", "May 4"),
        ("11:40", "12:03"),
        ("$12.50", "$13.00"),
        ("Order 12", "Invoice 12"),
        ("43 % of Tom", "43 % of Anna"),
        ("Tom", "Anna"),
    ] {
        assert!(!went_on(was, is), "{was} {is}");
    }
}
