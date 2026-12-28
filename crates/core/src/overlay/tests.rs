//! The overlay scene: placement, the card's arming, the cursor's glide,
//! text fitting, and the pixels (with the desktop's own font).

use std::ops::RangeInclusive;
use std::time::{Duration, Instant};

use super::*;

/// 7 points a character at 13 (bold: 8), in proportion at other sizes.
struct Fixed;

impl Measure for Fixed {
    fn width(&self, text: &str, size: f64, bold: bool) -> f64 {
        text.chars().count() as f64 * if bold { 8.0 } else { 7.0 } * size / 13.0
    }
}

fn screens() -> Vec<Rect> {
    vec![
        Rect::new(0.0, 0.0, 1920.0, 1080.0),
        Rect::new(1920.0, 0.0, 1280.0, 1024.0),
    ]
}

fn scene() -> Scene {
    Scene::new(Rect::new(0.0, 0.0, 3200.0, 1080.0), 1.0, screens())
}

fn card(target: Option<Rect>) -> OverlayCommand {
    OverlayCommand::Review {
        card: Some(ReviewCard {
            request_id: 7,
            title: "Send the message?".into(),
            detail: "To Alex: see you at five".into(),
            target,
        }),
    }
}

const FRAME: Duration = Duration::from_millis(8);

/// Let everything come to rest; returns how many frames that took.
fn rest(sc: &mut Scene, m: &dyn Measure) -> usize {
    let mut frames = 0;
    while sc.animating() {
        sc.advance(FRAME, m);
        frames += 1;
        assert!(frames < 250, "it never rests");
    }
    frames
}

fn pill(mode: PillMode, text: &str) -> OverlayCommand {
    OverlayCommand::Pill {
        mode,
        text: text.into(),
    }
}

#[test]
fn the_card_goes_below_its_target_else_above_else_high_in_the_middle() {
    let s = screens();
    let (f, screen) = place_card(&s, Some(Rect::new(100.0, 100.0, 80.0, 30.0)), 168.0);
    assert_eq!((f, screen), (Rect::new(12.0, 144.0, 380.0, 168.0), s[0]));
    let (f, _) = place_card(&s, Some(Rect::new(900.0, 1000.0, 100.0, 40.0)), 168.0);
    assert_eq!(f, Rect::new(760.0, 818.0, 380.0, 168.0));
    // On the second screen, and kept inside it.
    let (f, screen) = place_card(&s, Some(Rect::new(3150.0, 50.0, 40.0, 20.0)), 168.0);
    assert_eq!((f, screen), (Rect::new(2808.0, 84.0, 380.0, 168.0), s[1]));
    let (f, _) = place_card(&s, None, 168.0);
    assert_eq!(f, Rect::new(770.0, 122.0, 380.0, 168.0));
}

#[test]
fn a_decision_needs_an_armed_card_and_one_of_its_buttons() {
    let mut sc = scene();
    let t0 = Instant::now();
    assert!(sc.guard_rects().is_empty() && sc.input_rects().is_empty());
    let dirty = sc.apply(card(None), t0, &Fixed).unwrap();
    let c = sc.card().unwrap().clone();
    assert_eq!(sc.guard_rects(), [c.frame]);
    assert_eq!(sc.input_rects(), [c.frame]);
    assert!(dirty.contains(c.frame.center()));
    assert!(c.cancel.max_x() < c.proceed.x);
    // It is as high as its text needs, and no higher.
    let mut long = scene();
    let words = "To Alex and to everybody else in the group: ".repeat(9);
    let mut say = |detail: &str| {
        let card = Some(ReviewCard {
            request_id: 1,
            title: "Send the message?".into(),
            detail: detail.into(),
            target: None,
        });
        long.apply(OverlayCommand::Review { card }, t0, &Fixed);
        long.card().unwrap().frame.h
    };
    assert_eq!(say("To Alex"), c.frame.h);
    assert_eq!((say(""), say(&words)), (c.frame.h - 22.0, c.frame.h + 32.0));
    for b in [c.cancel, c.proceed] {
        assert_eq!(b.intersection(&c.frame), Some(b));
    }
    // A click already in flight is not a decision.
    assert_eq!(
        sc.click(c.proceed.center(), t0 + Duration::from_millis(100)),
        None
    );
    assert!(!sc.armed(t0 + DWELL - Duration::from_millis(1)));
    let later = t0 + DWELL;
    // Beside the buttons: nothing.
    assert_eq!(
        sc.click(Point::new(c.frame.x + 5.0, c.frame.y + 5.0), later),
        None
    );
    let (d, gone) = sc.click(c.proceed.center(), later).unwrap();
    assert_eq!(d, Click::Review(ReviewDecision::Continue(7)));
    assert!(gone.contains(c.frame.center()));
    assert!(sc.card().is_none() && sc.guard_rects().is_empty());
    sc.apply(card(None), later, &Fixed);
    let c = sc.card().unwrap().clone();
    assert_eq!(
        sc.click(c.cancel.center(), later + DWELL).map(|d| d.0),
        Some(Click::Review(ReviewDecision::Cancel(7)))
    );
    // A new card waits its own dwell.
    sc.apply(card(None), later, &Fixed);
    sc.apply(
        card(Some(Rect::new(10.0, 10.0, 10.0, 10.0))),
        later + DWELL,
        &Fixed,
    );
    assert!(!sc.armed(later + DWELL));
    // Taking the card down repaints where it was.
    let d = sc
        .apply(OverlayCommand::Review { card: None }, later, &Fixed)
        .unwrap();
    assert!(d.contains(Point::new(15.0, 15.0)) && sc.card().is_none());
}

#[test]
fn the_pill_is_centred_on_the_primary_screen_and_sized_to_its_text() {
    let mut sc = scene();
    let now = Instant::now();
    assert!(sc.apply(pill(PillMode::Idle, ""), now, &Fixed).is_none());
    let d = sc
        .apply(pill(PillMode::Act, "Opening Settings"), now, &Fixed)
        .unwrap();
    let r = sc.pill_rect(&Fixed).unwrap();
    assert_eq!(r, Rect::new(960.0 - 79.0, PILL_TOP, 158.0, 32.0));
    assert!(d.contains(r.center()));
    sc.apply(pill(PillMode::Listening, ""), now, &Fixed);
    assert_eq!(sc.pill_rect(&Fixed).unwrap().w, 9.0 * 7.0 + 46.0);
    sc.apply(pill(PillMode::Act, &"x".repeat(200)), now, &Fixed);
    let w = sc.pill_rect(&Fixed).unwrap().w;
    assert!((500.0..=520.0).contains(&w), "{w}");
    rest(&mut sc, &Fixed);
    let d = sc.apply(pill(PillMode::Idle, ""), now, &Fixed).unwrap();
    assert!(sc.pill_rect(&Fixed).is_none() && d.w >= w);
}

#[test]
fn a_paused_or_stopped_pill_resumes_on_a_late_enough_click_and_is_guarded() {
    let mut sc = scene();
    let t0 = Instant::now();
    sc.apply(pill(PillMode::Act, "Working"), t0, &Fixed);
    let r = sc.pill_rect(&Fixed).unwrap();
    assert!(!sc.resumable() && sc.guard_rects().is_empty() && sc.input_rects().is_empty());
    assert_eq!(sc.click(r.center(), t0 + DWELL), None);
    sc.apply(pill(PillMode::Paused, "You took the mouse"), t0, &Fixed);
    let r = sc.pill_rect(&Fixed).unwrap();
    assert!(sc.resumable());
    assert_eq!(sc.guard_rects(), [r]);
    assert_eq!(sc.input_rects(), [r]);
    // Its text changes; its dwell does not start again.
    sc.apply(
        pill(PillMode::Stopped, "Stopped by Esc Esc"),
        t0 + DWELL / 2,
        &Fixed,
    );
    let r = sc.pill_rect(&Fixed).unwrap();
    assert_eq!(sc.click(r.center(), t0 + DWELL / 2), None);
    assert_eq!(sc.click(Point::new(5.0, 5.0), t0 + DWELL), None);
    assert_eq!(
        sc.click(r.center(), t0 + DWELL).map(|c| c.0),
        Some(Click::Resume)
    );
    // A card takes precedence: no resume while one is up.
    sc.apply(card(None), t0 + DWELL, &Fixed);
    assert_eq!(sc.click(r.center(), t0 + DWELL * 3), None);
    assert_eq!(sc.guard_rects().len(), 2);
    sc.apply(OverlayCommand::Review { card: None }, t0, &Fixed);
    sc.apply(pill(PillMode::Idle, ""), t0, &Fixed);
    assert!(!sc.resumable() && sc.guard_rects().is_empty());
}

#[test]
fn the_cursor_glides_to_where_it_is_sent_repainting_only_its_path() {
    let mut sc = scene();
    let now = Instant::now();
    let at = Point::new(500.0, 400.0);
    sc.apply(OverlayCommand::Cursor { at, visible: true }, now, &Fixed);
    assert_eq!(sc.cursor(), Some(Point::new(460.0, 360.0)));
    let mut steps = 0;
    while sc.animating() {
        for d in sc.advance(FRAME, &Fixed) {
            assert!(d.w < 80.0 && d.h < 80.0, "{d:?}");
        }
        steps += 1;
        assert!(steps < 200);
    }
    assert_eq!(sc.cursor(), Some(at));
    assert!(steps > 5, "it glides, it does not jump");
    assert!(sc.advance(FRAME, &Fixed).is_empty());
    let d = sc
        .apply(OverlayCommand::Cursor { at, visible: false }, now, &Fixed)
        .unwrap();
    assert!(d.contains(at) && sc.cursor().is_none());
}

/// The pill grows on both sides of its middle, its old words leave and the
/// new ones come, and then nothing moves any more.
#[test]
fn a_pill_grows_to_its_new_words_and_then_rests() {
    let mut sc = scene();
    let now = Instant::now();
    sc.apply(pill(PillMode::Thinking, "Thinking"), now, &Fixed);
    assert!((15..100).contains(&rest(&mut sc, &Fixed)));
    let first = sc.pill_drawn().unwrap();
    assert_eq!(Some(first), sc.pill_rect(&Fixed));
    let all = sc
        .apply(pill(PillMode::Act, "Opening the settings"), now, &Fixed)
        .unwrap();
    // Where it takes clicks and is guarded is its end from the start.
    let end = sc.pill_rect(&Fixed).unwrap();
    assert!(end.w > first.w + 50.0);
    assert_eq!(sc.pill_drawn(), Some(first), "it does not jump");
    assert!(all.contains(first.center()));
    let (mut was, mut widest, mut frames) = (first, first.w, 0);
    while sc.animating() {
        let dirty = sc.advance(FRAME, &Fixed);
        let r = sc.pill_drawn().unwrap();
        assert!((r.center().x - end.center().x).abs() < 0.01);
        assert!((r.w - was.w).abs() < 16.0, "{} to {}", was.w, r.w);
        // What it was and what it is, no more and no less.
        assert_eq!(dirty, [was.outset(SHADOW).union(&r.outset(SHADOW))]);
        assert_eq!(sc.drawn(&Fixed), [r.outset(SHADOW)]);
        (was, widest) = (r, widest.max(r.w));
        frames += 1;
    }
    assert_eq!(was, end);
    assert!((20..100).contains(&frames), "{frames}");
    assert!((end.w + 0.1..end.w + 6.0).contains(&widest), "{widest}");
    assert!(sc.pill_look.as_ref().unwrap().before.is_none());
    // The same again, or more words of the same: nothing rolls.
    assert_eq!(rest(&mut sc, &Fixed), 0);
    sc.apply(pill(PillMode::Act, "Opening the settings"), now, &Fixed);
    assert!(!sc.animating());
    sc.apply(pill(PillMode::Act, "Opening the settings now"), now, &Fixed);
    assert!(sc.pill_look.as_ref().unwrap().before.is_none());
    rest(&mut sc, &Fixed);
    // It fades, and is gone.
    sc.apply(pill(PillMode::Idle, ""), now, &Fixed);
    assert!(sc.pill_rect(&Fixed).is_none() && !sc.drawn(&Fixed).is_empty());
    assert!((5..40).contains(&rest(&mut sc, &Fixed)));
    assert!(sc.drawn(&Fixed).is_empty() && sc.pill_look.is_none());
}

/// Whatever comes while it moves, it goes on from where it is.
#[test]
fn a_change_in_the_middle_of_a_movement_does_not_jump() {
    let mut sc = scene();
    let now = Instant::now();
    let says = [
        (PillMode::Thinking, "Thinking"),
        (PillMode::Act, "Typing the whole of a rather long letter"),
        (PillMode::Idle, ""),
        (PillMode::Act, "Done"),
        (PillMode::Stopped, "Stopped by Esc Esc"),
        (PillMode::Idle, ""),
        (PillMode::Listening, ""),
    ];
    let mut was: Option<Rect> = None;
    for (i, (mode, text)) in says.iter().cycle().take(40).enumerate() {
        sc.apply(pill(*mode, text), now, &Fixed);
        for _ in 0..i % 9 {
            sc.advance(FRAME, &Fixed);
            let r = sc.pill_drawn();
            if let (Some(a), Some(b)) = (was, r) {
                assert!((a.w - b.w).abs() < 30.0, "{a:?} to {b:?}");
                assert!((a.y - b.y).abs() < 3.0, "{a:?} to {b:?}");
            }
            was = r;
        }
    }
    rest(&mut sc, &Fixed);
}

#[test]
fn a_card_takes_no_click_on_its_way_out_and_is_guarded_from_the_first() {
    let mut sc = scene();
    let t0 = Instant::now();
    let target = Rect::new(500.0, 500.0, 80.0, 20.0);
    sc.apply(card(Some(target)), t0, &Fixed);
    let frame = sc.card().unwrap().frame;
    let proceed = sc.card().unwrap().proceed.center();
    // Not to be seen yet, but already guarded.
    assert_eq!(sc.guard_rects(), [frame]);
    // Its movement repaints the card, not the screen its spotlight dims.
    for d in sc.advance(FRAME, &Fixed) {
        assert_eq!(d, frame.outset(SHADOW));
    }
    // Its buttons come up over its dwell.
    let mut shown = FRAME;
    while sc.card().unwrap().armed < 1.0 {
        sc.advance(FRAME, &Fixed);
        shown += FRAME;
    }
    assert!(shown >= DWELL && shown < DWELL + 3 * FRAME, "{shown:?}");
    assert!(sc.click(proceed, t0 + DWELL).is_some());
    assert!(sc.animating() && sc.guard_rects().is_empty() && sc.input_rects().is_empty());
    assert_eq!(sc.click(proceed, t0 + DWELL * 9), None);
    assert_eq!(sc.drawn(&Fixed), [frame.outset(SHADOW)]);
    rest(&mut sc, &Fixed);
    assert!(sc.drawn(&Fixed).is_empty());
}

#[test]
fn highlights_and_the_cursor_come_and_go_softly() {
    let mut sc = scene();
    let now = Instant::now();
    let ring = |id, x| OverlayCommand::Highlight {
        id,
        rect: Rect::new(x, 300.0, 100.0, 40.0),
        label: Some("Here".into()),
    };
    sc.apply(ring(1, 400.0), now, &Fixed).unwrap();
    assert!((10..60).contains(&rest(&mut sc, &Fixed)));
    assert_eq!(sc.apply(ring(1, 400.0), now, &Fixed), None, "it is there");
    // Moved: the old one leaves as the new one comes.
    sc.apply(ring(1, 700.0), now, &Fixed).unwrap();
    assert_eq!(sc.drawn(&Fixed).len(), 2);
    rest(&mut sc, &Fixed);
    assert_eq!(sc.drawn(&Fixed).len(), 1);
    let at = Point::new(100.0, 900.0);
    sc.apply(OverlayCommand::Cursor { at, visible: true }, now, &Fixed);
    sc.apply(OverlayCommand::ClearHighlights, now, &Fixed);
    // Far from each other: they are repainted apart.
    assert_eq!(sc.advance(FRAME, &Fixed).len(), 2);
    assert!(sc.highlight_layout(1, &Fixed).is_none());
    rest(&mut sc, &Fixed);
    sc.apply(OverlayCommand::Cursor { at, visible: false }, now, &Fixed);
    assert!(sc.cursor().is_none() && sc.animating());
    rest(&mut sc, &Fixed);
    assert!(sc.drawn(&Fixed).is_empty());
}

/// Without animations, or on a window that is cut to its drawing, all is
/// at its end at once.
#[test]
fn nothing_moves_where_nothing_should() {
    for motion in [Motion::None, Motion::CursorOnly] {
        let mut sc = scene();
        sc.set_motion(motion);
        let now = Instant::now();
        for (mode, text) in [
            (PillMode::Act, "Working"),
            (PillMode::Review, "Is this right?"),
        ] {
            let all = sc.apply(pill(mode, text), now, &Fixed).unwrap();
            let r = sc.pill_rect(&Fixed).unwrap();
            assert_eq!(sc.pill_drawn(), Some(r));
            assert_eq!(all.union(&r.outset(SHADOW)), all, "all of it is repainted");
            assert!(!sc.animating());
        }
        sc.apply(card(None), now, &Fixed);
        assert!(
            !sc.animating() && !sc.armed(now),
            "its dwell is no animation"
        );
        sc.apply(OverlayCommand::Review { card: None }, now, &Fixed);
        let gone = sc.apply(pill(PillMode::Idle, ""), now, &Fixed);
        assert!(gone.is_some() && !sc.animating() && sc.drawn(&Fixed).is_empty());
        let at = Point::new(500.0, 400.0);
        let moved = sc.apply(OverlayCommand::Cursor { at, visible: true }, now, &Fixed);
        assert_eq!(sc.animating(), motion == Motion::CursorOnly);
        if motion == Motion::None {
            assert_eq!(sc.cursor(), Some(at));
            assert!(moved.unwrap().contains(at));
        }
        rest(&mut sc, &Fixed);
        sc.apply(OverlayCommand::Cursor { at, visible: false }, now, &Fixed);
        assert!(!sc.animating());
    }
}

/// At every moment, repainting only what the scene says has changed gives
/// the same picture as painting all of it.
#[test]
fn what_is_repainted_is_all_that_changed() {
    let f = font();
    let mut sc = Scene::new(Rect::new(0.0, 0.0, 700.0, 420.0), 1.0, vec![]);
    let all = sc.pixels();
    let mut shown = Pixmap::new(all.w, all.h).unwrap();
    let mut keep = |sc: &Scene, dirty: Vec<Rect>, what: &str| {
        for r in dirty {
            let Some(px) = sc.to_pixels(r) else { continue };
            let part = sc.render(px, &f).unwrap();
            let row = px.w as usize * 4;
            for y in 0..px.h as usize {
                let to = ((px.y as usize + y) * all.w as usize + px.x as usize) * 4;
                shown.data_mut()[to..to + row]
                    .copy_from_slice(&part.data()[y * row..(y + 1) * row]);
            }
        }
        let whole = sc.render(all, &f).unwrap();
        // A curve that the region's border cuts is covered a sixteenth or
        // two more or less, on the few pixels of its edge. A part that was
        // forgotten is many pixels, or far off.
        let pixels = whole.data().chunks(4).zip(shown.data().chunks(4));
        let off = pixels.map(|(a, b)| a.iter().zip(b).map(|(a, b)| a.abs_diff(*b)).max());
        let off: Vec<u8> = off.flatten().filter(|d| *d > 4).collect();
        assert!(
            off.len() < 60 && off.iter().all(|d| *d < 50),
            "{what}: {off:?}"
        );
    };
    let at = |x, y, visible| OverlayCommand::Cursor {
        at: Point::new(x, y),
        visible,
    };
    let ring = |id, x| OverlayCommand::Highlight {
        id,
        rect: Rect::new(x, 340.0, 60.0, 20.0),
        label: Some("Save".into()),
    };
    let steps = [
        pill(PillMode::Thinking, "Thinking"),
        at(300.0, 200.0, true),
        pill(PillMode::Act, "Opening the settings"),
        ring(1, 100.0),
        ring(1, 400.0),
        card(Some(Rect::new(500.0, 300.0, 40.0, 20.0))),
        pill(PillMode::Review, "Is this right?"),
        OverlayCommand::Review { card: None },
        at(40.0, 380.0, true),
        OverlayCommand::ClearHighlights,
        at(40.0, 380.0, false),
        pill(PillMode::Idle, ""),
    ];
    let now = Instant::now();
    for (i, step) in steps.into_iter().enumerate() {
        let name = format!("{step:?}");
        let dirty = sc.apply(step, now, &f);
        keep(&sc, dirty.into_iter().collect(), &name);
        for n in 0..5 + 7 * (i % 3) {
            let dirty = sc.advance(FRAME * 2, &f);
            keep(&sc, dirty, &format!("{name}, frame {n}"));
        }
    }
    while sc.animating() {
        let dirty = sc.advance(FRAME, &f);
        keep(&sc, dirty, "to the end");
    }
    let last = sc.render(all, &f).unwrap();
    assert!(last.data().iter().all(|b| *b == 0));
}

#[test]
fn nothing_that_is_drawn_lies_between_two_regions() {
    let mut sc = scene();
    let now = Instant::now();
    let at = Point::new(960.0, 900.0);
    sc.apply(pill(PillMode::Act, "Working"), now, &Fixed);
    sc.apply(OverlayCommand::Cursor { at, visible: true }, now, &Fixed);
    // The pill at the top and the cursor at the bottom: nothing between.
    let dirty = sc.advance(FRAME, &Fixed);
    assert_eq!(dirty.len(), 2);
    assert_eq!(sc.without_gaps(dirty.clone(), &Fixed), dirty);
    assert!(sc.without_gaps(Vec::new(), &Fixed).is_empty());
    // A ring between them, or a card's spotlight all around them.
    let all = dirty[0].union(&dirty[1]);
    let ring = OverlayCommand::Highlight {
        id: 1,
        rect: Rect::new(940.0, 500.0, 40.0, 20.0),
        label: None,
    };
    sc.apply(ring, now, &Fixed);
    assert_eq!(sc.without_gaps(dirty.clone(), &Fixed), [all]);
    sc.apply(OverlayCommand::ClearHighlights, now, &Fixed);
    rest(&mut sc, &Fixed);
    sc.apply(card(Some(Rect::new(10.0, 10.0, 9.0, 9.0))), now, &Fixed);
    assert_eq!(sc.without_gaps(dirty, &Fixed), [all]);
}

#[test]
fn regions_that_touch_are_repainted_as_one() {
    let mut d = Dirty::default();
    d.add(Rect::new(0.0, 0.0, 10.0, 10.0));
    d.add(Rect::new(30.0, 0.0, 10.0, 10.0));
    d.add(Rect::new(0.0, 90.0, 10.0, 10.0));
    // This one joins the first two.
    d.add(Rect::new(5.0, 5.0, 30.0, 2.0));
    let mut all = d.take();
    all.sort_by(|a, b| a.y.total_cmp(&b.y));
    assert_eq!(
        all,
        [
            Rect::new(0.0, 0.0, 40.0, 10.0),
            Rect::new(0.0, 90.0, 10.0, 10.0)
        ]
    );
    assert!(d.is_empty());
}

#[test]
fn highlight_labels_go_above_unless_there_is_no_room() {
    let mut sc = scene();
    let now = Instant::now();
    let label = |id, rect, text: &str| OverlayCommand::Highlight {
        id,
        rect,
        label: Some(text.into()),
    };
    sc.apply(
        label(1, Rect::new(400.0, 300.0, 100.0, 40.0), "Click Save"),
        now,
        &Fixed,
    );
    let l = sc.highlight_layout(1, &Fixed).unwrap();
    assert_eq!(l.ring, Rect::new(395.0, 295.0, 110.0, 50.0));
    let (b, text, from, to) = l.bubble.unwrap();
    assert_eq!((text.as_str(), b.w), ("Click Save", 100.0));
    assert!(b.max_y() < l.ring.y && b.center().x == l.ring.center().x);
    assert!(from.y == b.max_y() && to.y < l.ring.y);
    sc.apply(
        label(2, Rect::new(400.0, 10.0, 100.0, 20.0), "Menu"),
        now,
        &Fixed,
    );
    let l = sc.highlight_layout(2, &Fixed).unwrap();
    assert!(l.bubble.unwrap().0.y > l.ring.max_y());
    let d = sc
        .apply(OverlayCommand::ClearHighlights, now, &Fixed)
        .unwrap();
    assert!(d.contains(Point::new(450.0, 320.0)) && d.contains(Point::new(450.0, 20.0)));
    assert!(sc.highlight_layout(1, &Fixed).is_none());
}

#[test]
fn text_is_cut_to_fit_and_wrapped_to_its_lines() {
    assert_eq!(fit(&Fixed, "hello", 13.0, false, 100.0), "hello");
    assert_eq!(fit(&Fixed, "hello world", 13.0, false, 50.0), "hello…");
    let words = "one two three four five six seven eight nine ten";
    assert_eq!(
        wrap(&Fixed, words, 13.0, false, 70.0, 3),
        ["one two", "three four", "five six …"]
    );
    assert_eq!(
        wrap(&Fixed, "abcdefghijklmnopqrstuvwxyz", 13.0, false, 70.0, 3),
        ["abcdefghij", "klmnopqrst", "uvwxyz"]
    );
    assert_eq!(wrap(&Fixed, "short", 13.0, false, 70.0, 3), ["short"]);
    assert!(wrap(&Fixed, "  ", 13.0, false, 70.0, 3).is_empty());
}

#[test]
fn points_map_to_the_surfaces_pixels_by_its_origin_and_scale() {
    // A desktop starting left of the primary screen, at two pixels a point.
    let sc = Scene::new(Rect::new(-1920.0, 0.0, 3840.0, 1080.0), 2.0, vec![]);
    assert_eq!(sc.pixels(), IRect::new(0, 0, 7680, 2160));
    assert_eq!(
        sc.to_pixels(Rect::new(-1910.5, 10.0, 10.0, 10.0)),
        Some(IRect::new(19, 20, 20, 20))
    );
    assert_eq!(
        sc.to_pixels(Rect::new(-2000.0, -5.0, 90.0, 10.0)),
        Some(IRect::new(0, 0, 20, 10))
    );
    assert_eq!(sc.to_pixels(Rect::new(5000.0, 0.0, 10.0, 10.0)), None);
    assert_eq!(sc.to_point(19.0, 20.0), Point::new(-1910.5, 10.0));
}

#[test]
fn fonts_are_found_by_name_best_first() {
    let dir = std::env::temp_dir().join(format!("deskmage-fonts-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    for f in [
        "a/arial.ttf",
        "a/arialbd.ttf",
        "b/c/DejaVuSans.ttf",
        "b/c/DejaVuSans-Bold.ttf",
    ] {
        let p = dir.join(f);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, b"").unwrap();
    }
    let find = |name| Font::find(std::slice::from_ref(&dir), name).unwrap();
    let (regular, bold) = find(None);
    assert!(regular.ends_with("b/c/DejaVuSans.ttf"));
    assert!(bold.unwrap().ends_with("b/c/DejaVuSans-Bold.ttf"));
    // The desktop's own goes first. Ubuntu's has both weights in one file.
    std::fs::write(dir.join("a/UbuntuSans[wdth,wght].ttf"), b"").unwrap();
    let (regular, bold) = find(None);
    assert!(regular.ends_with("a/UbuntuSans[wdth,wght].ttf"));
    assert_eq!(bold, Some(regular));
    // The one that its windows use goes before that, if it is there.
    for (name, file) in [
        ("DejaVu Sans 10", "b/c/DejaVuSans.ttf"),
        ("Arial, 11", "a/arial.ttf"),
        ("Ubuntu Sans Medium 11", "a/UbuntuSans[wdth,wght].ttf"),
        ("Noto Sans,  10", "a/UbuntuSans[wdth,wght].ttf"),
        ("", "a/UbuntuSans[wdth,wght].ttf"),
    ] {
        assert!(find(Some(name)).0.ends_with(file), "{name}");
    }
    assert!(Font::find(&[dir.join("none")], None).is_none());
    // Not font files: no font.
    assert!(Font::from_bytes(Vec::new(), None).is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A font in which all these letters are a square that fills its em, and all
/// others are empty.
fn square(letters: RangeInclusive<char>) -> Vec<u8> {
    fn be(out: &mut Vec<u8>, words: &[i32]) {
        for w in words {
            out.extend_from_slice(&(*w as u16).to_be_bytes());
        }
    }
    let long = |n: u32| [(n >> 16) as i32, (n & 0xffff) as i32];
    let mut table: Vec<(&[u8; 4], Vec<u8>)> = Vec::new();
    // One group of characters, each of them glyph 1.
    let mut cmap = Vec::new();
    be(&mut cmap, &[0, 1, 3, 10, 0, 12, 13, 0, 0, 28, 0, 0, 0, 1]);
    for n in [*letters.start() as u32, *letters.end() as u32, 1] {
        be(&mut cmap, &long(n));
    }
    table.push((b"cmap", cmap));
    // A square from (0, 0) to (1000, 1000): one contour, its last point,
    // no instructions, four points on the curve.
    let mut glyf = Vec::new();
    be(&mut glyf, &[1, 0, 0, 1000, 1000, 3, 0, 0x0101, 0x0101]);
    be(&mut glyf, &[0, 1000, 0, -1000, 0, 0, 1000, 0]);
    let size = glyf.len() as u32;
    table.push((b"glyf", glyf));
    // 1000 units an em, and long offsets in "loca".
    let mut head = Vec::new();
    be(&mut head, &[1, 0, 1, 0, 0, 0, 0x5f0f, 0x3cf5, 0, 1000]);
    be(&mut head, &[0; 8]);
    be(&mut head, &[0, 0, 1000, 1000, 0, 8, 2, 1, 0]);
    table.push((b"head", head));
    // As high as its em, and two widths in "hmtx".
    let mut hhea = Vec::new();
    be(&mut hhea, &[1, 0, 1000, 0, 0, 1000, 0, 0, 1000, 1, 0, 0]);
    be(&mut hhea, &[0, 0, 0, 0, 0, 2]);
    table.push((b"hhea", hhea));
    let mut hmtx = Vec::new();
    be(&mut hmtx, &[500, 0, 1000, 0]);
    table.push((b"hmtx", hmtx));
    let mut loca = Vec::new();
    for n in [0, 0, size] {
        be(&mut loca, &long(n));
    }
    table.push((b"loca", loca));
    let mut maxp = Vec::new();
    be(&mut maxp, &[0, 0x5000, 2]);
    table.push((b"maxp", maxp));

    let mut out = Vec::new();
    be(&mut out, &[1, 0, table.len() as i32, 64, 2, 48]);
    let mut at = 12 + 16 * table.len() as u32;
    for (tag, data) in &table {
        out.extend_from_slice(*tag);
        for n in [0, at, data.len() as u32] {
            be(&mut out, &long(n));
        }
        at += (data.len() as u32).next_multiple_of(4);
    }
    for (_, data) in table {
        out.extend_from_slice(&data);
        out.resize(out.len().next_multiple_of(4), 0);
    }
    out
}

/// The approval card must be readable on a desktop in Chinese too, and few
/// fonts have those letters.
#[test]
fn a_letter_that_the_desktops_font_lacks_comes_from_another() {
    let dir = tempfile::tempdir().unwrap();
    let file = |name: &str, letters| {
        let p = dir.path().join(name);
        std::fs::write(&p, square(letters)).unwrap();
        p
    };
    let mut f = Font::from_bytes(square('a'..='a'), None).unwrap();
    f.spares = vec![
        Spare::new(file("greek", 'ω'..='ω'), false),
        Spare::new(file("chinese", '删'..='删'), true),
    ];
    let read =
        |f: &Font| -> Vec<bool> { f.spares.iter().map(|s| s.face.get().is_some()).collect() };
    let width = |f: &Font, text: &str| f.width(text, 10.0, false).round();
    // Nothing is missing, so no other file is read.
    assert_eq!(width(&f, "aa"), 20.0);
    assert_eq!(read(&f), [false, false]);
    // Chinese is looked for only where it can be, and so is the rest.
    assert_eq!(width(&f, "a删"), 20.0);
    assert_eq!(read(&f), [false, true]);
    assert_eq!(width(&f, "aω"), 20.0);
    assert_eq!(read(&f), [true, true]);
    // A letter that nobody has is as wide as the first font's empty glyph,
    // and what only steers the text takes no room.
    assert_eq!(width(&f, "aж"), 15.0);
    assert_eq!(width(&f, "a除"), 15.0);
    assert_eq!(width(&f, "a\u{200d}\u{fe0f}\u{202e}a"), 20.0);

    let mut pm = Pixmap::new(60, 20).unwrap();
    let mut p = Painter {
        pm: &mut pm,
        t: Transform::identity(),
        origin: (0.0, 0.0),
        scale: 1.0,
        font: &f,
        until: f64::INFINITY,
    };
    p.text("a除删", 0.0, 4.0, 10.0, false, WHITE);
    let inked = |x: u32| pm.pixel(x, 10).unwrap().alpha() > 200;
    let row: Vec<u32> = (0..60).filter(|x| inked(*x)).collect();
    assert_eq!(row, (0..10).chain(15..25).collect::<Vec<u32>>());
}

/// Windows' font has two letters of Hebrew: a word that is half in one font
/// and half in another is hard to read.
#[test]
fn a_word_comes_from_one_font_if_one_has_it() {
    let dir = tempfile::tempdir().unwrap();
    let spare = |name: &str, letters| {
        let p = dir.path().join(name);
        std::fs::write(&p, square(letters)).unwrap();
        Spare::new(p, false)
    };
    let mut f = Font::from_bytes(square(' '..='ב'), None).unwrap();
    f.spares = vec![spare("hebrew", 'א'..='ת'), spare("thai", 'ก'..='๛')];
    let from = |text: &str| -> String {
        let mut said = String::new();
        f.set(text, 10.0, false, |l| {
            let spare = |s: &Spare| s.face().is_some_and(|f| std::ptr::eq(f, l.face));
            said.push(match f.spares.iter().position(spare) {
                Some(n) => char::from(b'1' + n as u8),
                None => 'o',
            });
            true
        });
        said
    };
    assert_eq!(from("a.b"), "ooo");
    assert_eq!(from("אב"), "oo");
    assert_eq!(from("אבג"), "111");
    // On the line it is "x 1 אג בא", each of the two words in its own font.
    assert_eq!(from("x אב גא 1"), "oooo11ooo");
    // No font has both alphabets, so each letter is on its own.
    assert_eq!(from("אก"), "o2");
}

#[test]
fn a_file_of_a_font_is_known_by_its_normal_weight() {
    for (file, font) in [
        ("NotoSansThai-Regular.ttf", "NotoSansThai"),
        ("NotoSansThai[wdth,wght].ttf", "NotoSansThai"),
        ("NotoSansThai-Bold.ttf", "NotoSansThai-Bold"),
        ("Lohit-Devanagari.ttf", "Lohit-Devanagari"),
        ("NotoSansCJK-VF.ttc", "NotoSansCJK-VF"),
        ("msyh.ttc", "msyh"),
        ("README", "README"),
    ] {
        assert_eq!(normal(file), font);
    }
}

fn font() -> Font {
    Font::system(None).expect("a desktop font: DejaVu, Noto, Liberation, Segoe UI or Arial")
}

fn px(pm: &Pixmap, x: u32, y: u32) -> [u8; 4] {
    let c = pm.pixel(x, y).unwrap();
    [c.red(), c.green(), c.blue(), c.alpha()]
}

fn close(a: [u8; 4], b: [u8; 4]) -> bool {
    // A sixteenth: how finely the edge of a curve is covered.
    a.iter().zip(b).all(|(a, b)| a.abs_diff(b) <= 16)
}

#[test]
fn the_scene_paints_what_it_shows_and_nothing_else() {
    let f = font();
    let mut sc = Scene::new(Rect::new(0.0, 0.0, 1280.0, 800.0), 1.0, vec![]);
    let now = Instant::now();
    sc.apply(pill(PillMode::Act, "Working"), now, &f);
    let ring = OverlayCommand::Highlight {
        id: 1,
        rect: Rect::new(200.0, 300.0, 120.0, 40.0),
        label: None,
    };
    sc.apply(ring, now, &f);
    let at = Point::new(700.0, 500.0);
    sc.apply(OverlayCommand::Cursor { at, visible: true }, now, &f);
    rest(&mut sc, &f);
    let full = sc.render(sc.pixels(), &f).unwrap();
    assert_eq!(px(&full, 50, 700), [0, 0, 0, 0]);
    // The pill: dark, its dot in the mode's colour, its label in white.
    let r = sc.pill_rect(&f).unwrap();
    let bg = px(&full, (r.max_x() - 6.0) as u32, (r.y + 16.0) as u32);
    assert!(bg[3] > 200 && bg[0] < 30, "{bg:?}");
    assert_eq!(
        px(&full, (r.x + 19.0) as u32, (r.y + 16.0) as u32),
        [48, 209, 88, 255]
    );
    let white = (0..(r.w as u32 - 40)).any(|dx| {
        (8..24).any(|dy| {
            px(&full, r.x as u32 + 32 + dx, r.y as u32 + dy)[..3]
                .iter()
                .all(|c| *c > 200)
        })
    });
    assert!(white, "the pill's label");
    // The ring: its stroke in the accent, a faint fill inside.
    assert_eq!(px(&full, 260, 295), [64, 140, 255, 255]);
    let inside = px(&full, 260, 320);
    assert!((20..32).contains(&inside[3]), "{inside:?}");
    // The cursor, inside its arrow.
    assert_eq!(px(&full, 702, 510), [64, 140, 255, 255]);
    // A region is painted as that part of the whole.
    for region in [
        IRect::new(180, 280, 160, 80),
        IRect::new(690, 490, 30, 40),
        IRect::new(r.x as u32 - 3, r.y as u32 - 3, 60, 38),
    ] {
        let part = sc.render(region, &f).unwrap();
        for y in 0..region.h {
            for x in 0..region.w {
                let (a, b) = (px(&part, x, y), px(&full, region.x + x, region.y + y));
                assert!(close(a, b), "{region:?} at {x},{y}: {a:?} vs {b:?}");
            }
        }
    }
}

#[test]
fn the_card_dims_all_but_its_target_and_shows_its_choice() {
    let f = font();
    let mut sc = Scene::new(Rect::new(0.0, 0.0, 1280.0, 800.0), 1.0, vec![]);
    sc.apply(
        card(Some(Rect::new(500.0, 200.0, 100.0, 30.0))),
        Instant::now(),
        &f,
    );
    rest(&mut sc, &f);
    let full = sc.render(sc.pixels(), &f).unwrap();
    let c = sc.card().unwrap().clone();
    assert_eq!(px(&full, 20, 780), [0, 0, 0, 71]);
    assert_eq!(px(&full, 550, 215), [0, 0, 0, 0]);
    assert_eq!(px(&full, 550, 194), [255, 107, 51, 255]);
    let at = |r: Rect, dx: f64| px(&full, (r.x + dx) as u32, r.center().y as u32);
    assert_eq!(at(c.proceed, 6.0), [255, 107, 51, 255]);
    let body = px(
        &full,
        (c.frame.x + 8.0) as u32,
        (c.frame.max_y() - 8.0) as u32,
    );
    assert!(body[3] > 240 && body[0] < 40, "{body:?}");
    let title = (0..200u32).any(|dx| {
        (20..42u32).any(|dy| px(&full, c.frame.x as u32 + 18 + dx, c.frame.y as u32 + dy)[0] > 200)
    });
    assert!(title, "the card's title");
    // At two pixels a point, everything is twice as far.
    let mut hi = Scene::new(Rect::new(0.0, 0.0, 1280.0, 800.0), 2.0, vec![]);
    hi.apply(pill(PillMode::Act, "Working"), Instant::now(), &f);
    rest(&mut hi, &f);
    let r = hi.pill_rect(&f).unwrap();
    let pm = hi.render(hi.pixels(), &f).unwrap();
    assert_eq!((pm.width(), pm.height()), (2560, 1600));
    assert_eq!(
        px(
            &pm,
            (2.0 * (r.x + 19.0)) as u32,
            (2.0 * (r.y + 16.0)) as u32
        ),
        [48, 209, 88, 255]
    );
}

/// Titles and buttons are in bold, also where the desktop's font keeps all
/// its weights in one file.
#[test]
fn bold_is_bolder() {
    let f = font();
    let ink = |bold| {
        let mut pm = Pixmap::new(400, 60).unwrap();
        let mut p = Painter {
            pm: &mut pm,
            t: Transform::identity(),
            origin: (0.0, 0.0),
            scale: 1.0,
            font: &f,
            until: f64::INFINITY,
        };
        p.text("Continue", 10.0, 5.0, 40.0, bold, WHITE);
        pm.pixels()
            .iter()
            .map(|p| u64::from(p.alpha()))
            .sum::<u64>()
    };
    let (regular, bold) = (ink(false), ink(true));
    assert!(bold > regular * 11 / 10, "{regular} {bold}");
}

/// A font without bold letters is made bolder: a title in Chinese is a title
/// too.
#[test]
fn letters_that_are_not_bold_are_thickened() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hebrew");
    std::fs::write(&path, square('א'..='ת')).unwrap();
    let latin = || square('a'..='z');
    let mut two = Font::from_bytes(latin(), Some(latin())).unwrap();
    two.spares = vec![Spare::new(path, false)];
    let one = Font::from_bytes(latin(), None).unwrap();
    let right = |f: &Font, text: &str, bold| {
        let mut pm = Pixmap::new(60, 60).unwrap();
        let mut p = Painter {
            pm: &mut pm,
            t: Transform::identity(),
            origin: (0.0, 0.0),
            scale: 1.0,
            font: f,
            until: f64::INFINITY,
        };
        p.text(text, 0.0, 0.0, 48.0, bold, WHITE);
        let inked = |x: &u32| pm.pixel(*x, 30).unwrap().alpha() > 200;
        (0..60).filter(inked).count()
    };
    assert_eq!(right(&one, "a", false), 48);
    assert_eq!(right(&one, "a", true), 50);
    // A font's own bold letters stay as they are.
    assert_eq!(right(&two, "a", true), 48);
    assert_eq!(right(&two, "א", false), 48);
    assert_eq!(right(&two, "א", true), 50);
}

/// A font size is the height of its em, as everywhere else: a capital H is
/// about 0.7 of it high.
#[test]
fn text_is_as_large_as_its_size_says() {
    let Some(f) = Font::system(None) else { return };
    let mut pm = Pixmap::new(200, 60).unwrap();
    let mut p = Painter {
        pm: &mut pm,
        t: Transform::identity(),
        origin: (0.0, 0.0),
        scale: 1.0,
        font: &f,
        until: f64::INFINITY,
    };
    p.text("H", 10.0, 5.0, 40.0, false, WHITE);
    let inked = |y: u32| (0..200).any(|x| pm.pixel(x, y).unwrap().alpha() > 128);
    let height = (0..60).filter(|y| inked(*y)).count();
    assert!((27..=31).contains(&height), "{height}");
}
