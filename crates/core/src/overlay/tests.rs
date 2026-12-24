//! The overlay scene: placement, the card's arming, the cursor's glide,
//! text fitting, and the pixels (with the desktop's own font).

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

fn pill(mode: PillMode, text: &str) -> OverlayCommand {
    OverlayCommand::Pill {
        mode,
        text: text.into(),
    }
}

#[test]
fn the_card_goes_below_its_target_else_above_else_high_in_the_middle() {
    let s = screens();
    let (f, screen) = place_card(&s, Some(Rect::new(100.0, 100.0, 80.0, 30.0)));
    assert_eq!((f, screen), (Rect::new(12.0, 144.0, 380.0, 168.0), s[0]));
    let (f, _) = place_card(&s, Some(Rect::new(900.0, 1000.0, 100.0, 40.0)));
    assert_eq!(f, Rect::new(760.0, 818.0, 380.0, 168.0));
    // On the second screen, and kept inside it.
    let (f, screen) = place_card(&s, Some(Rect::new(3150.0, 50.0, 40.0, 20.0)));
    assert_eq!((f, screen), (Rect::new(2808.0, 84.0, 380.0, 168.0), s[1]));
    let (f, _) = place_card(&s, None);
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
        let d = sc.advance(Duration::from_millis(8)).unwrap();
        assert!(d.w < 80.0 && d.h < 80.0, "{d:?}");
        steps += 1;
        assert!(steps < 200);
    }
    assert_eq!(sc.cursor(), Some(at));
    assert!(steps > 5, "it glides, it does not jump");
    assert!(sc.advance(Duration::from_millis(8)).is_none());
    let d = sc
        .apply(OverlayCommand::Cursor { at, visible: false }, now, &Fixed)
        .unwrap();
    assert!(d.contains(at) && sc.cursor().is_none());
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
    let (regular, bold) = Font::find(std::slice::from_ref(&dir)).unwrap();
    assert!(regular.ends_with("b/c/DejaVuSans.ttf"));
    assert!(bold.unwrap().ends_with("b/c/DejaVuSans-Bold.ttf"));
    assert!(Font::find(&[dir.join("none")]).is_none());
    // Not font files: no font.
    assert!(Font::from_bytes(Vec::new(), None).is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

fn font() -> Font {
    Font::system().expect("a desktop font: DejaVu, Noto, Liberation, Segoe UI or Arial")
}

fn px(pm: &Pixmap, x: u32, y: u32) -> [u8; 4] {
    let c = pm.pixel(x, y).unwrap();
    [c.red(), c.green(), c.blue(), c.alpha()]
}

fn close(a: [u8; 4], b: [u8; 4]) -> bool {
    a.iter().zip(b).all(|(a, b)| a.abs_diff(b) <= 2)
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
    while sc.animating() {
        sc.advance(Duration::from_millis(8));
    }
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

/// A font size is the height of its em, as everywhere else: a capital H is
/// about 0.7 of it high.
#[test]
fn text_is_as_large_as_its_size_says() {
    let Some(f) = Font::system() else { return };
    let mut pm = Pixmap::new(200, 60).unwrap();
    let mut p = Painter {
        pm: &mut pm,
        t: Transform::identity(),
        origin: (0.0, 0.0),
        scale: 1.0,
        font: &f,
    };
    p.text("H", 10.0, 5.0, 40.0, false, WHITE);
    let inked = |y: u32| (0..200).any(|x| pm.pixel(x, y).unwrap().alpha() > 128);
    let height = (0..60).filter(|y| inked(*y)).count();
    assert!((27..=31).contains(&height), "{height}");
}
