//! The real overlay on the real screen. AppKit must own the main thread,
//! so this test has no libtest harness: `main` runs the overlay and the
//! checks run on a worker thread, which quits the overlay when done.
//!
//! Every click below is a real CGEvent posted to this process (never to
//! another app), with or without deskmage's synthetic tag; every key goes
//! to this process or to the fixture.

#[cfg(target_os = "macos")]
mod common;

fn main() {
    #[cfg(target_os = "macos")]
    macos::main();
}

#[cfg(target_os = "macos")]
mod macos {
    use std::panic::AssertUnwindSafe;
    use std::sync::Arc;
    use std::sync::mpsc::Receiver;
    use std::time::{Duration, Instant};

    use deskmage_core::action::{Action, Batch, ExecMode, MouseButton, Target};
    use deskmage_core::firewall::Firewall;
    use deskmage_core::gate::OverlayGate;
    use deskmage_core::geometry::{Point, Rect};
    use deskmage_core::input::{InputError, SafeInput};
    use deskmage_core::keys::{Key, Modifiers, NamedKey};
    use deskmage_core::platform::{
        ObserveScope, OverlayCommand, PillMode, PlatformAccessibility, PlatformCapture,
        PlatformOverlay, ReviewCard,
    };
    use deskmage_core::privacy::SecureFieldMask;
    use deskmage_core::runner::{BatchStatus, Engine, EngineConfig, EngineParts};
    use deskmage_core::snapshot::{ElementSource, Role};
    use deskmage_platform_macos::ax::MacAccessibility;
    use deskmage_platform_macos::capture::MacCapture;
    use deskmage_platform_macos::fixture::Fixture;
    use deskmage_platform_macos::input::{MacInput, post_untagged_key};
    use deskmage_platform_macos::overlay::{
        self, MacOverlay, OverlayEvent, OverlayFeatures, run_main_loop, test_canvas_window,
        test_click_pill, test_click_review, test_menu, test_registrations, test_screen_change,
        test_shortcut,
    };
    use deskmage_platform_macos::system;

    const WAIT: Duration = Duration::from_secs(5);

    struct Events(Receiver<OverlayEvent>);

    impl Events {
        /// The next event matching `pred` (others are skipped).
        fn wait(&self, what: &str, mut pred: impl FnMut(&OverlayEvent) -> bool) -> OverlayEvent {
            let deadline = Instant::now() + WAIT;
            loop {
                let left = deadline.saturating_duration_since(Instant::now());
                match self.0.recv_timeout(left) {
                    Ok(e) if pred(&e) => return e,
                    Ok(_) => {}
                    Err(_) => panic!("timed out waiting for {what}"),
                }
            }
        }

        /// Nothing that matches `pred` comes for twice as long as it takes
        /// until a shortcut counts as held.
        fn none(&self, what: &str, pred: impl Fn(&OverlayEvent) -> bool) {
            let deadline = Instant::now() + Duration::from_millis(500);
            loop {
                let left = deadline.saturating_duration_since(Instant::now());
                match self.0.recv_timeout(left) {
                    Ok(e) => assert!(!pred(&e), "{what}"),
                    Err(_) => return,
                }
            }
        }

        /// The next review decision, whichever it is.
        fn decision(&self) -> OverlayEvent {
            self.wait("a review decision", |e| {
                matches!(
                    e,
                    OverlayEvent::ReviewContinue(_) | OverlayEvent::ReviewCancel(_)
                )
            })
        }
    }

    fn card(id: u64, target: Option<Rect>) -> OverlayCommand {
        OverlayCommand::Review {
            card: Some(ReviewCard {
                request_id: id,
                title: "Delete “Q4 deck”".into(),
                detail: "Red: deletes data you may not get back.".into(),
                target,
            }),
        }
    }

    pub fn main() {
        if deskmage_platform_macos::fixture::skip_desktop_test() {
            return;
        }
        let o = MacOverlay::shared();
        let events = Events(o.events());
        let worker = std::thread::spawn(move || {
            let r = std::panic::catch_unwind(AssertUnwindSafe(|| checks(&events)));
            overlay::quit();
            r
        });
        let ran = run_main_loop(OverlayFeatures {
            status_item: true,
            hotkey: false,
            regular_app: false,
        });
        assert!(ran, "the overlay must run on the main thread");
        let left = test_registrations();
        match worker.join() {
            Ok(Ok(())) if left == 0 => println!("overlay: all checks passed"),
            Ok(Ok(())) => {
                eprintln!("overlay: FAILED: {left} observers or handlers outlived the overlay");
                std::process::exit(1);
            }
            _ => {
                eprintln!("overlay: FAILED");
                std::process::exit(1);
            }
        }
    }

    /// Pixels of `color` (BGR, each channel within 60) in the column at `x`
    /// of a screenshot of `area` of the main canvas, once more than 20 show
    /// (or what showed when the wait ran out).
    fn column_px(rt: &tokio::runtime::Runtime, area: Rect, x: f64, color: [u8; 3]) -> usize {
        let cap = MacCapture::window_only(test_canvas_window());
        let deadline = Instant::now() + WAIT;
        loop {
            let shot = rt
                .block_on(cap.screenshot(area, &SecureFieldMask::new()))
                .expect("Screen Recording");
            let r = shot.region();
            let col = ((x - r.x) * f64::from(shot.width()) / r.w) as u32;
            let n = (0..shot.height())
                .filter(|&y| {
                    let p = shot.pixel(col, y);
                    (0..3).all(|i| p[i].abs_diff(color[i]) <= 60)
                })
                .count();
            if n > 20 || Instant::now() > deadline {
                return n;
            }
        }
    }

    fn checks(events: &Events) {
        let o = MacOverlay::shared();
        events.wait("ready", |e| *e == OverlayEvent::Ready);
        let screen = system::displays().unwrap()[0].frame;
        let me = std::process::id() as i32;

        // --- Menu-bar item -------------------------------------------------
        assert!(o.status_item_present());
        test_menu(1);
        events.wait("pause", |e| *e == OverlayEvent::MenuPause);
        test_menu(1);
        events.wait("resume", |e| *e == OverlayEvent::MenuResume);
        test_menu(2);
        events.wait("stop", |e| *e == OverlayEvent::MenuStop);
        println!("ok   menu-bar item: pause / resume / stop");

        // --- Pill: while deskmage is paused, the user's click on it resumes --
        let say = |mode, text: &str| {
            let text = text.into();
            o.apply(OverlayCommand::Pill { mode, text }).unwrap();
        };
        say(PillMode::Paused, "You took the mouse. Click here to go on.");
        o.apply(card(39, None)).unwrap();
        // It has only just come: this click was meant for something else.
        assert!(test_click_pill(false));
        // The card takes clicks as late as the pill does.
        events.wait("card 39 armed", |e| *e == OverlayEvent::ReviewArmed(39));
        assert!(test_click_pill(true));
        assert!(test_click_pill(false));
        events.wait("the click on the pill", |e| *e == OverlayEvent::MenuResume);
        // Back at work, it takes none.
        say(PillMode::Act, "Acting in Deskmage Fixture");
        o.apply(card(40, None)).unwrap();
        events.wait("card 40 armed", |e| *e == OverlayEvent::ReviewArmed(40));
        // There is nothing of it to click: a click goes to what is beneath.
        assert!(!test_click_pill(false));
        assert!(test_click_review(false, false));
        let mut resumed = 0;
        events.wait("the end of the clicks", |e| {
            resumed += usize::from(*e == OverlayEvent::MenuResume);
            *e == OverlayEvent::ReviewCancel(40)
        });
        assert_eq!(resumed, 0, "clicks that do not count resumed it");
        println!("ok   pill: a physical click resumes while paused, and only then");

        // --- Frame pacing: the companion pointer flies between 12 points ---
        o.stats(true);
        for i in 0..12 {
            let at = Point::new(
                screen.x + 160.0 + f64::from(i % 4) * (screen.w - 320.0) / 3.0,
                screen.y + 160.0 + f64::from(i / 4) * (screen.h - 320.0) / 2.0,
            );
            o.apply(OverlayCommand::Cursor { at, visible: true })
                .unwrap();
            events.wait("the pointer to settle", |e| {
                *e == OverlayEvent::CursorSettled
            });
        }
        let s = o.stats(true);
        let period = 1000.0 / s.refresh_hz;
        println!(
            "ok   pacing: {} frames at {:.0} Hz (asked up to {:.0}); interval p50 {:.2} p95 {:.2} max {:.2} ms; \
             {} dropped; per-frame work p50 {:.3} p95 {:.3} max {:.3} ms",
            s.frames,
            s.refresh_hz,
            s.max_requested_hz,
            s.interval_p50_ms,
            s.interval_p95_ms,
            s.interval_max_ms,
            s.dropped,
            s.work_p50_ms,
            s.work_p95_ms,
            s.work_max_ms
        );
        assert!(s.frames >= 120, "{s:?}");
        assert_eq!(s.max_requested_hz, 120.0);
        assert!((s.interval_p50_ms - period).abs() < period * 0.1, "{s:?}");
        assert!(s.interval_p95_ms < period * 1.25, "{s:?}");
        assert!((s.dropped as f64) < s.frames as f64 * 0.02, "{s:?}");
        assert!(s.work_p95_ms < 4.0, "{s:?}");

        // --- Idle: the display link is paused, the process sleeps ----------
        let cpu = o.measure_idle_cpu(Duration::from_millis(1500));
        let idle = o.stats(true);
        println!(
            "ok   idle: {cpu:.2}% CPU over 1.5 s, {} frames drawn",
            idle.frames
        );
        assert_eq!(idle.frames, 0, "nothing moves, nothing is drawn");
        assert!(cpu < 1.0, "idle CPU {cpu:.2}%");

        // --- Guide mode: ring + label + arrow, verified in pixels ----------
        let target = Rect::new(screen.x + 300.0, screen.y + 300.0, 160.0, 44.0);
        o.apply(OverlayCommand::Highlight {
            id: 1,
            rect: target,
            label: Some("Click Save".into()),
        })
        .unwrap();
        let cap = MacCapture::window_only(test_canvas_window());
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let area = target.outset(48.0);
        let deadline = Instant::now() + WAIT;
        let ring_px = loop {
            let shot = rt
                .block_on(cap.screenshot(area, &SecureFieldMask::new()))
                .expect("Screen Recording");
            // Accent blue (B high, R low) on the ring's left edge.
            let r = shot.region();
            let sx = f64::from(shot.width()) / r.w;
            let x = ((target.x - 5.0 - r.x) * sx) as u32;
            let mut n = 0;
            for yy in 0..shot.height() {
                let p = shot.pixel(x, yy);
                if p[0] > 200 && p[2] < 120 {
                    n += 1;
                }
            }
            if n > 20 || Instant::now() > deadline {
                break n;
            }
        };
        assert!(ring_px > 20, "the ring is drawn ({ring_px} px)");
        o.apply(OverlayCommand::ClearHighlights).unwrap();
        println!("ok   guide ring drawn at its target ({ring_px} accent px on its edge)");

        // --- Review card: physical clicks only, after the dwell ------------
        o.apply(card(41, Some(target))).unwrap();
        events.wait("card 41 shown", |e| *e == OverlayEvent::ReviewShown(41));
        // A click already in flight when the card appears does not count.
        assert!(test_click_review(true, false));
        events.wait("card 41 armed", |e| *e == OverlayEvent::ReviewArmed(41));
        let guards = o.guard_rects();
        assert_eq!(guards.len(), 1);
        // The screens change under the card (a display comes or goes, a
        // resolution changes): the overlay rebuilds its canvases, lays the
        // card out on them again, spotlight and guard rects included, and
        // arms it again only after another dwell.
        let danger = [51, 107, 255]; // BGR of the spotlight's ring
        let ring = || column_px(&rt, area, target.x - 6.0, danger);
        let lit = ring();
        let canvas = test_canvas_window();
        test_screen_change();
        events.wait("card 41 armed again", |e| {
            *e == OverlayEvent::ReviewArmed(41)
        });
        assert_ne!(
            test_canvas_window(),
            canvas,
            "the canvases were not rebuilt"
        );
        assert_eq!(o.guard_rects(), guards);
        let relit = ring();
        assert!(
            lit > 20 && relit > 20,
            "the spotlight's ring: {lit} px before, {relit} after"
        );
        println!("ok   review card laid out again on rebuilt canvases ({relit} ring px)");
        // deskmage's own input refuses to click inside the card at all…
        let safe = SafeInput::new(Arc::new(MacInput::scoped_to(me)));
        safe.set_guard_rects(guards.clone());
        let on_it = guards[0].center();
        let res = safe.mouse_down(MouseButton::Left, on_it, 1, Modifiers::NONE);
        assert!(matches!(res, Err(InputError::Guarded(_))), "{res:?}");
        // …and a tagged click that reaches the card anyway is ignored.
        assert!(test_click_review(true, true));
        events.wait("rejection", |e| {
            *e == OverlayEvent::SyntheticClickRejected(41)
        });
        // Keys cannot decide: the card never takes keyboard focus.
        for k in [Key::Named(NamedKey::Return), Key::Char(' ')] {
            post_untagged_key(k, true, me).unwrap();
            post_untagged_key(k, false, me).unwrap();
        }
        // A physical Cancel is the first decision: neither the early click,
        // the tagged one nor the keys approved anything.
        assert!(test_click_review(false, false));
        assert_eq!(events.decision(), OverlayEvent::ReviewCancel(41));
        assert!(o.guard_rects().is_empty(), "the card is gone");
        o.apply(card(42, None)).unwrap();
        events.wait("card 42 armed", |e| *e == OverlayEvent::ReviewArmed(42));
        assert!(test_click_review(true, false));
        assert_eq!(events.decision(), OverlayEvent::ReviewContinue(42));
        assert!(o.stats(false).rejected_synthetic_clicks >= 1);
        println!(
            "ok   review card: early, tagged and guarded clicks and keys refused; physical Cancel / Continue reported"
        );

        // --- Command bar ---------------------------------------------------
        o.show_command_bar(true);
        events.wait("command bar", |e| *e == OverlayEvent::CommandBarShown);
        for k in [Key::Char('h'), Key::Char('i'), Key::Named(NamedKey::Return)] {
            post_untagged_key(k, true, me).unwrap();
            post_untagged_key(k, false, me).unwrap();
        }
        let cmd = events.wait("a command", |e| matches!(e, OverlayEvent::Command(_)));
        assert_eq!(cmd, OverlayEvent::Command("hi".into()));
        events.wait("command bar hidden", |e| {
            *e == OverlayEvent::CommandBarHidden
        });
        println!("ok   command bar: typed text submitted");

        // The shortcut opens the bar, and closes it if it is open. Held, it
        // speaks into the bar, which stays: it may just have asked for that.
        let hidden = |e: &OverlayEvent| *e == OverlayEvent::CommandBarHidden;
        let tap = || {
            test_shortcut(true);
            test_shortcut(false);
        };
        tap();
        events.wait("a tap to open the bar", |e| {
            *e == OverlayEvent::CommandBarShown
        });
        events.none("a tap opens the bar and closes it again", hidden);
        the_open_bar_can_be_read(&rt, me);
        println!("ok   command bar: reading the screen while it is open does no harm");
        test_shortcut(true);
        events.none("holding the shortcut closes the bar", hidden);
        test_shortcut(false);
        events.none("letting go of it closes the bar", hidden);
        tap();
        events.wait("a tap to close the bar", hidden);
        println!("ok   command bar: a tap opens and closes it, holding keeps it open");

        // --- End to end: a Red action approved on the real card ------------
        red_action_needs_a_physical_click(events, &rt, screen);
        println!("ok   Red action ran only after a physical Continue on the card");

        o.apply(OverlayCommand::Pill {
            mode: PillMode::Idle,
            text: String::new(),
        })
        .unwrap();
        o.apply(OverlayCommand::Cursor {
            at: Point::default(),
            visible: false,
        })
        .unwrap();
    }

    /// While the bar is open it has the keyboard, and the engine still looks
    /// at the screen, on a thread of its own. It sees the user's app and not
    /// the bar. AppKit then asks deskmage's views on that thread, and Swift
    /// ends the program if one of their answers belongs to the main one.
    fn the_open_bar_can_be_read(rt: &tokio::runtime::Runtime, me: i32) {
        let ax = MacAccessibility::new();
        if let Ok(seen) = rt.block_on(ax.snapshot(&ObserveScope::default())) {
            assert!(seen.iter().all(|s| s.app.pid != Some(me)), "{seen:?}");
        }
        let own = ObserveScope {
            pid: Some(me),
            ..Default::default()
        };
        let own = rt.block_on(ax.snapshot(&own)).unwrap();
        let field = own
            .iter()
            .flat_map(|s| &s.elements)
            .find(|e| e.focused && e.role == Role::TextField)
            .unwrap_or_else(|| panic!("no field in {own:?}"));
        let hit = rt.block_on(ax.hit_test(field.frame.center())).unwrap();
        assert!(hit.is_none(), "{hit:?}");
    }

    fn red_action_needs_a_physical_click(
        events: &Events,
        rt: &tokio::runtime::Runtime,
        screen: Rect,
    ) {
        let mut f = Fixture::launch(
            screen.x + screen.w - 560.0,
            screen.y + 60.0,
            &["--no-banner"],
        )
        .unwrap();
        let o = MacOverlay::shared();
        let ax = Arc::new(MacAccessibility::scoped_to(f.pid));
        let engine = Engine::new(EngineParts {
            primary: ax.clone(),
            primary_source: ElementSource::Ax,
            extra: Vec::new(),
            input: Arc::new(MacInput::scoped_to(f.pid)),
            overlay: Some(o.clone()),
            audio: None,
            capture: None,
            tools: None,
            grounder: None,
            decisions: None,
            gate: Arc::new(OverlayGate::new(o.as_ref()).unwrap()),
            firewall: Firewall::default(),
            config: EngineConfig {
                screen,
                ..Default::default()
            },
        });
        ax.attach(engine.router().clone());
        rt.block_on(engine.observe()).unwrap();
        let e2 = engine.clone();
        let batch = rt.spawn(async move {
            e2.run_batch(
                Batch {
                    id: None,
                    mode: ExecMode::Background,
                    actions: vec![Action::Press {
                        target: Target::label("Delete"),
                    }],
                },
                None,
                None,
            )
            .await
        });
        let id = match events.wait("the engine's card", |e| {
            matches!(e, OverlayEvent::ReviewArmed(_))
        }) {
            OverlayEvent::ReviewArmed(id) => id,
            _ => unreachable!(),
        };
        // While the card is up the engine's own input is fenced off from it…
        let card_rects = o.guard_rects();
        assert_eq!(card_rects.len(), 1);
        assert_eq!(engine.input().guard_rects(), card_rects);
        let on_it = card_rects[0].center();
        let input = engine.input();
        let refused = input.mouse_down(MouseButton::Left, on_it, 1, Modifiers::NONE);
        assert!(
            matches!(refused, Err(InputError::Guarded(_))),
            "{refused:?}"
        );
        // …a tagged click that reaches the card is ignored; the human's is not.
        assert!(test_click_review(true, true));
        events.wait("rejection", |e| {
            *e == OverlayEvent::SyntheticClickRejected(id)
        });
        let early = f.sync();
        assert!(
            !early.iter().any(|l| l == "event pressed Delete"),
            "{early:?}"
        );
        assert!(test_click_review(true, false));
        let r = rt.block_on(batch).unwrap();
        assert_eq!(r.status, BatchStatus::Completed, "{:?}", r.steps);
        assert!(
            engine.input().guard_rects().is_empty(),
            "the fence goes with the card"
        );
        assert!(
            f.expect(|l| l == "event pressed Delete", WAIT).is_some(),
            "the fixture saw the press"
        );
    }
}
