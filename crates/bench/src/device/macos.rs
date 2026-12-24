//! The measurements, on macOS. See the parent module for what they may
//! touch: the fixture's process and window, a headless Chrome on a
//! temporary profile, and the overlay.

use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use deskmage_brain::instant::{Grammar, KeyStyle, Route, Tier0};
use deskmage_cdp::access::CdpAccessibility;
use deskmage_cdp::browser::{Browser, Page};
use deskmage_cdp::launch::{HeadlessChrome, LaunchOptions, find_chrome};
use deskmage_cdp::tabs::BrowserTabs;
use deskmage_core::action::{Action, Batch, Condition, ElementQuerySpec, ExecMode, Target};
use deskmage_core::audio::{MODEL_OUTPUT_RATE, measure_flushes, playback};
use deskmage_core::events::{EventRouter, UiEvent, UiEventKind};
use deskmage_core::firewall::Firewall;
use deskmage_core::frame::{FramePipeline, FrameSummary};
use deskmage_core::gate::DenyAllGate;
use deskmage_core::geometry::{Point, Rect};
use deskmage_core::input::recording::RecordingInput;
use deskmage_core::keys::{Key, Modifier};
use deskmage_core::platform::{
    AudioConfig, AudioSink, CaptureConfig, KeyDest, MicAccess, ObserveScope, OverlayCommand,
    PillMode, PlatformAccessibility, PlatformAudio, PlatformCapture, PlatformOverlay,
};
use deskmage_core::privacy::SecureFieldMask;
use deskmage_core::runner::{BatchStatus, Engine, EngineConfig, EngineParts};
use deskmage_core::snapshot::{AppContext, ElementSource, SnapshotRegistry};
use deskmage_platform_macos::audio::MacAudio;
use deskmage_platform_macos::ax::MacAccessibility;
use deskmage_platform_macos::capture::{MacCapture, OcrLevel, recognize};
use deskmage_platform_macos::fixture::Fixture;
use deskmage_platform_macos::input::{ESCAPE, MacInput, post_untagged_key};
use deskmage_platform_macos::overlay::{MacOverlay, OverlayEvent};
use deskmage_platform_macos::system::{self, Permissions};
use tokio::sync::broadcast;

use super::{DeviceReport, Row, Section, Stat, Unit};

const WAIT: Duration = Duration::from_secs(10);

/// The two-step sign-up form, the same page the deskmage-cdp tests fill.
const SIGNUP_FORM: &str = include_str!("../../../cdp/tests/pages/signup-form.html");

type Res<T> = Result<T, String>;

/// Error context, for sections that report why they could not run.
trait Ctx<T> {
    fn ctx(self, what: &str) -> Res<T>;
}

impl<T, E: std::fmt::Display> Ctx<T> for Result<T, E> {
    fn ctx(self, what: &str) -> Res<T> {
        self.map_err(|e| format!("{what}: {e}"))
    }
}

impl<T> Ctx<T> for Option<T> {
    fn ctx(self, what: &str) -> Res<T> {
        self.ok_or_else(|| what.to_string())
    }
}

fn ms(since: Instant) -> f64 {
    since.elapsed().as_secs_f64() * 1e3
}

fn need(granted: &[(&str, bool)]) -> Res<()> {
    let missing: Vec<&str> = granted
        .iter()
        .filter(|(_, ok)| !ok)
        .map(|(name, _)| *name)
        .collect();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "needs {}, which the app running the benchmark has not been granted",
            missing.join(" and ")
        ))
    }
}

fn background(actions: Vec<Action>) -> Batch {
    Batch {
        id: None,
        mode: ExecMode::Background,
        actions,
    }
}

/// An engine that observes and acts only in `pid`: real accessibility,
/// and input delivered to that process alone.
fn fixture_engine(pid: i32) -> Res<Arc<Engine>> {
    let ax = Arc::new(MacAccessibility::scoped_to(pid));
    let displays = system::displays().ctx("listing displays")?;
    let screen = displays.first().ctx("no display")?.frame;
    let engine = Engine::new(EngineParts {
        primary: ax.clone(),
        primary_source: ElementSource::Ax,
        extra: Vec::new(),
        input: Arc::new(MacInput::scoped_to(pid)),
        overlay: None,
        audio: None,
        capture: None,
        tools: None,
        grounder: None,
        decisions: None,
        gate: Arc::new(DenyAllGate),
        firewall: Firewall::default(),
        config: EngineConfig {
            screen,
            ..Default::default()
        },
    });
    ax.attach(engine.router().clone());
    Ok(engine)
}

fn launch_fixture(x: f64, y: f64) -> Res<Fixture> {
    Fixture::launch(x, y, &["--no-banner"]).ctx("launching DeskmageFixture")
}

// ------------------------------------------------------------ semantic

async fn semantic(runs: usize) -> Res<Vec<Row>> {
    let p = Permissions::current();
    need(&[("Accessibility", p.accessibility)])?;
    let mut f = launch_fixture(60.0, 60.0)?;
    let engine = fixture_engine(f.pid)?;
    engine.observe().await.ctx("observing the fixture")?;

    let (mut step, mut whole) = (Vec::new(), Vec::new());
    for _ in 0..runs {
        let t = Instant::now();
        let r = engine
            .run_batch(
                background(vec![Action::Press {
                    target: Target::label("Save"),
                }]),
                None,
                None,
            )
            .await;
        whole.push(ms(t));
        if !r.is_completed() {
            return Err(format!("press Save: {:?}", r.status));
        }
        step.push(r.steps[0].elapsed_us as f64 / 1e3);
    }
    f.send("dump");
    let state = f
        .expect(|l| l.starts_with("state "), WAIT)
        .ctx("the fixture did not report its state")?;
    if !state.contains(&format!("status=Saved {runs}")) {
        return Err(format!("the fixture did not see {runs} presses: {state}"));
    }

    let (mut set_step, mut set_whole) = (Vec::new(), Vec::new());
    for i in 0..runs {
        let value = format!("Ada Lovelace {i}");
        let t = Instant::now();
        let r = engine
            .run_batch(
                background(vec![Action::SetValue {
                    target: Target::label("Name"),
                    value: value.clone(),
                }]),
                None,
                None,
            )
            .await;
        set_whole.push(ms(t));
        if !r.is_completed() {
            return Err(format!("set_value Name: {:?}", r.status));
        }
        set_step.push(r.steps[0].elapsed_us as f64 / 1e3);
        let want = format!("event value Name={value}");
        f.expect(|l| l == want, WAIT)
            .ctx("the fixture did not see the new name")?;
    }
    Ok(vec![
        Row::from_samples(
            "press `Save`: the click (resolve the ref, AXPress)",
            Unit::Ms,
            step,
        )
        .gate(Stat::P90, 40.0),
        Row::from_samples("press `Save`: the whole batch", Unit::Ms, whole).gate(Stat::P90, 40.0),
        Row::from_samples(
            "set_value `Name`: the action (AXSetValue)",
            Unit::Ms,
            set_step,
        ),
        Row::from_samples("set_value `Name`: the whole batch", Unit::Ms, set_whole),
    ])
}

// --------------------------------------------------------------- tier 0

const PHRASES: [&str; 12] = [
    "press escape",
    "press command shift t",
    "scroll down a lot",
    "new tab",
    "open github.com",
    "press page up",
    "go back",
    "close tab",
    "press the send button",
    "find the cheapest flight to Oslo",
    "go to the settings and turn on dark mode",
    "what's the weather",
];

fn tier0_routing(runs: usize) -> Res<Row> {
    let tier0 = Tier0::new(Grammar::new(KeyStyle::Mac));
    let instant = PHRASES
        .iter()
        .filter(|p| matches!(tier0.route(p), Route::Run { .. }))
        .count();
    if instant == 0 || instant == PHRASES.len() {
        return Err(format!(
            "the phrase list should mix both routes ({instant} of {} instant)",
            PHRASES.len()
        ));
    }
    let mut us = Vec::with_capacity(PHRASES.len() * runs * 50);
    for _ in 0..runs * 50 {
        for p in PHRASES {
            let t = Instant::now();
            let r = tier0.route(p);
            us.push(t.elapsed().as_secs_f64() * 1e6);
            std::hint::black_box(r);
        }
    }
    Ok(Row::from_samples(
        format!(
            "parse and route one utterance ({} phrases: {instant} instant, {} for the planner)",
            PHRASES.len(),
            PHRASES.len() - instant
        ),
        Unit::Us,
        us,
    ))
}

async fn tier0(runs: usize) -> Res<Vec<Row>> {
    let routing = tier0_routing(runs)?;
    let p = Permissions::current();
    need(&[
        ("Accessibility", p.accessibility),
        ("event posting", p.post_events),
    ])?;
    let f = launch_fixture(80.0, 80.0)?;
    let engine = fixture_engine(f.pid)?;
    let tier0 = Tier0::new(Grammar::new(KeyStyle::Mac));
    let mut whole = Vec::new();
    for _ in 0..runs {
        let t = Instant::now();
        let Route::Run { actions, .. } = tier0.route("press escape") else {
            return Err("\"press escape\" is not a Tier 0 command".into());
        };
        let r = engine.run_batch(background(actions), None, None).await;
        whole.push(ms(t));
        if !r.is_completed() {
            return Err(format!("press escape: {:?}", r.status));
        }
        f.expect(|l| l == "event key down code=53 synthetic=1", WAIT)
            .ctx("the fixture never received Escape")?;
    }
    Ok(vec![
        routing,
        Row::from_samples(
            "\"press escape\": parse, route, run, and deliver the key to the app",
            Unit::Ms,
            whole,
        ),
    ])
}

// ---------------------------------------------------------- kill switch

async fn kill_switch(runs: usize) -> Res<Vec<Row>> {
    let p = Permissions::current();
    need(&[
        ("Accessibility", p.accessibility),
        ("Input Monitoring", p.input_monitoring),
        ("event posting", p.post_events),
    ])?;
    let mut f = launch_fixture(40.0, 60.0)?;
    let (mut release, mut post_to_release) = (Vec::new(), Vec::new());
    for _ in 0..runs {
        let engine = fixture_engine(f.pid)?;
        let guard = engine
            .guard_physical_input()
            .ctx("arming the kill switch")?;
        for m in [
            Modifier::Command,
            Modifier::Alt,
            Modifier::Shift,
            Modifier::Control,
        ] {
            engine
                .input()
                .key_down(Key::Modifier(m), KeyDest::Hid)
                .ctx("holding a modifier")?;
        }
        let fired = engine.kill_switch().token();
        // The human's two Escapes: untagged, so the tap takes them as
        // physical, and posted to the fixture alone.
        post_untagged_key(ESCAPE, true, f.pid).ctx("posting Escape")?;
        let t0 = Instant::now();
        post_untagged_key(ESCAPE, true, f.pid).ctx("posting Escape")?;
        tokio::time::timeout(WAIT, fired.cancelled())
            .await
            .ctx("the kill switch did not fire")?;
        let rec = engine
            .kill_switch()
            .last_record()
            .ctx("the kill switch left no record")?;
        if rec.release.keys.len() != 4 || !rec.release.errors.is_empty() {
            return Err(format!(
                "released {:?} with errors {:?}",
                rec.release.keys, rec.release.errors
            ));
        }
        release.push(rec.release.elapsed.as_secs_f64() * 1e6);
        let done = rec.triggered_at + rec.release.elapsed;
        post_to_release.push(done.saturating_duration_since(t0).as_secs_f64() * 1e6);
        drop(guard);
        f.expect(|l| l == "event flags 0 synthetic=1", WAIT)
            .ctx("the fixture never saw the modifiers come up")?;
        f.sync();
    }
    Ok(vec![
        Row::from_samples(
            "second Escape posted → all 4 held modifiers released",
            Unit::Us,
            post_to_release,
        )
        .gate(Stat::P90, 5_000.0),
        Row::from_samples(
            "the release itself (kill switch fired → keys up)",
            Unit::Us,
            release,
        ),
    ])
}

// -------------------------------------------------------------- capture

async fn next_frame(
    rx: &mut broadcast::Receiver<UiEvent>,
    until: Instant,
    waiting: &str,
) -> Res<FrameSummary> {
    loop {
        let left = until.saturating_duration_since(Instant::now());
        match tokio::time::timeout(left, rx.recv()).await {
            Err(_) => return Err(format!("no frame in time while waiting {waiting}")),
            Ok(Err(broadcast::error::RecvError::Lagged(_))) => {}
            Ok(Err(e)) => return Err(format!("the frame stream: {e}")),
            Ok(Ok(ev)) => {
                if let UiEventKind::Frame(s) = ev.kind {
                    return Ok(s);
                }
            }
        }
    }
}

/// Six unchanged frames in a row.
async fn settle(rx: &mut broadcast::Receiver<UiEvent>) -> Res<()> {
    let until = Instant::now() + WAIT;
    let mut quiet = 0;
    while quiet < 6 {
        let s = next_frame(rx, until, "for the window to settle").await?;
        quiet = if s.changed_tiles == 0 && !s.reset {
            quiet + 1
        } else {
            0
        };
    }
    Ok(())
}

/// The first frame in which the differ sees changed tiles. This counts
/// them before busy-region suppression: one place changing over and over
/// is soon marked busy (the busy-banner rule) and drops out of
/// `changed_tiles` by design.
async fn changed(rx: &mut broadcast::Receiver<UiEvent>) -> Res<()> {
    let until = Instant::now() + WAIT;
    while next_frame(rx, until, "for the change to show")
        .await?
        .raw_changed_tiles
        == 0
    {}
    Ok(())
}

async fn capture(runs: usize) -> Res<Vec<Row>> {
    let p = Permissions::current();
    need(&[("Screen Recording", p.screen_recording)])?;
    let mut f = launch_fixture(300.0, 80.0)?;
    f.send("set-password hunter2-correct-horse");
    f.expect(|l| l.starts_with("event value Password"), WAIT)
        .ctx("the fixture did not take the password")?;
    let cap = MacCapture::window_only(f.window_id);

    let mut shots = Vec::new();
    let mut last = None;
    for _ in 0..runs {
        let t = Instant::now();
        let frame = cap
            .screenshot(f.frame, &SecureFieldMask::new())
            .await
            .ctx("capturing the fixture's window")?;
        shots.push(ms(t));
        last = Some(frame);
    }
    let frame = last.ctx("no screenshot")?;
    // No number counts unless the password field came out black.
    let r = frame.region();
    let (sx, sy) = (
        f64::from(frame.width()) / r.w,
        f64::from(frame.height()) / r.h,
    );
    let c = f.secure.center();
    let px = frame.pixel(((c.x - r.x) * sx) as u32, ((c.y - r.y) * sy) as u32);
    if px != [0, 0, 0, 255] {
        return Err(format!(
            "the password field was captured, not blacked out ({px:?})"
        ));
    }
    let size = format!("{}×{} px", frame.width(), frame.height());

    let router = EventRouter::new(
        Arc::new(Mutex::new(SnapshotRegistry::new())),
        FramePipeline::default(),
    );
    let mut rx = router.bus().subscribe();
    let _stream = cap
        .start_frames(CaptureConfig::default(), router.clone())
        .ctx("starting the frame stream")?;
    settle(&mut rx).await?;
    let mut seen = Vec::new();
    for i in 0..runs {
        let t = Instant::now();
        f.send(&format!(
            "set-status Benchmark change {i} {}",
            "#".repeat(1 + i % 9)
        ));
        changed(&mut rx).await?;
        seen.push(ms(t));
        settle(&mut rx).await?;
    }
    Ok(vec![
        Row::from_samples(
            format!("screenshot of the window ({size}), password field blacked out"),
            Unit::Ms,
            shots,
        ),
        Row::from_samples(
            "the app changes a line of text → the differ sees changed tiles",
            Unit::Ms,
            seen,
        ),
    ])
}

// ------------------------------------------------------------------ OCR

async fn ocr(runs: usize) -> Res<Vec<Row>> {
    let p = Permissions::current();
    need(&[("Screen Recording", p.screen_recording)])?;
    let f = launch_fixture(300.0, 80.0)?;
    let cap = MacCapture::window_only(f.window_id);
    let frame = cap
        .screenshot(f.frame, &SecureFieldMask::new())
        .await
        .ctx("capturing the fixture's window")?;
    let size = format!("{}×{} px", frame.width(), frame.height());
    let mut rows = Vec::new();
    for level in [OcrLevel::Fast, OcrLevel::Accurate] {
        let found = recognize(&frame, level).ctx("recognizing text")?;
        if !found
            .iter()
            .any(|t| t.text.contains("Quarterly Report 2026"))
        {
            return Err(format!("the {level:?} recognizer did not read the caption"));
        }
        let mut took = Vec::new();
        for _ in 0..runs {
            let t = Instant::now();
            recognize(&frame, level).ctx("recognizing text")?;
            took.push(ms(t));
        }
        rows.push(Row::from_samples(
            format!("{level:?} recognizer, the whole window ({size})"),
            Unit::Ms,
            took,
        ));
    }
    Ok(rows)
}

// -------------------------------------------------------------- browser

/// A `data:` URL (base64) for a local page.
fn data_url(html: &str) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(html.len() * 4 / 3 + 4);
    for c in html.as_bytes().chunks(3) {
        let n = u32::from(c[0]) << 16
            | u32::from(*c.get(1).unwrap_or(&0)) << 8
            | u32::from(*c.get(2).unwrap_or(&0));
        for i in 0..4 {
            if i <= c.len() {
                out.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    format!("data:text/html;base64,{out}")
}

fn chrome_app(chrome: &HeadlessChrome) -> AppContext {
    AppContext {
        bundle_id: Some("com.google.Chrome".into()),
        name: "Google Chrome".into(),
        pid: Some(chrome.pid() as i32),
        window_title: None,
        url: None,
    }
}

fn page_engine(primary: Arc<dyn PlatformAccessibility>, input: Arc<RecordingInput>) -> Arc<Engine> {
    Engine::new(EngineParts {
        primary,
        primary_source: ElementSource::Cdp,
        extra: Vec::new(),
        input,
        overlay: None,
        audio: None,
        capture: None,
        tools: None,
        grounder: None,
        decisions: None,
        gate: Arc::new(DenyAllGate),
        firewall: Firewall::default(),
        config: EngineConfig {
            screen: Rect::new(0.0, 0.0, 1280.0, 800.0),
            ..Default::default()
        },
    })
}

const FORM_STEPS: [&str; 7] = [
    "set_value Full name",
    "set_value Email",
    "press Next",
    "set_value Country",
    "press I agree",
    "press Create profile",
    "expect the confirmation",
];

fn form_batch() -> Batch {
    background(vec![
        Action::SetValue {
            target: Target::label("Full name"),
            value: "Ada Lovelace".into(),
        },
        Action::SetValue {
            target: Target::label("Email"),
            value: "ada@example.com".into(),
        },
        Action::Press {
            target: Target::label("Next"),
        },
        Action::SetValue {
            target: Target::label("Country"),
            value: "Norway".into(),
        },
        Action::Press {
            target: Target::label("I agree to the terms"),
        },
        Action::Press {
            target: Target::label("Create profile"),
        },
        Action::Expect {
            any: Vec::new(),
            all: vec![Condition::ElementExists(ElementQuerySpec {
                label: Some("Profile created for Ada Lovelace".into()),
                role: None,
                exact: true,
            })],
            timeout_ms: 2_000,
        },
    ])
}

/// The rows and the browser's product string.
async fn cdp_form(runs: usize) -> Res<(Vec<Row>, String)> {
    find_chrome().ctx("Google Chrome is not installed")?;
    let chrome = HeadlessChrome::launch(&LaunchOptions::default()).ctx("launching Chrome")?;
    let browser = Browser::connect(chrome.endpoint())
        .await
        .ctx("connecting to Chrome")?;
    let product = browser
        .version()
        .await
        .ctx("asking Chrome's version")?
        .product;
    let page = browser.new_page("about:blank").await.ctx("opening a tab")?;
    let cdp = Arc::new(
        CdpAccessibility::new(page.clone(), chrome_app(&chrome))
            .await
            .ctx("attaching to the tab")?,
    );
    let input = Arc::new(RecordingInput::default());
    let engine = page_engine(cdp.clone(), input.clone());
    let _events = cdp
        .attach(engine.router().clone())
        .await
        .ctx("watching the tab")?;
    let form = data_url(SIGNUP_FORM);
    let (mut observe, mut whole) = (Vec::new(), Vec::new());
    let mut steps: Vec<Vec<f64>> = vec![Vec::new(); FORM_STEPS.len()];
    for run in 0..runs {
        cdp.navigate(&form).await.ctx("loading the form")?;
        let t = Instant::now();
        engine.observe().await.ctx("observing the form")?;
        observe.push(ms(t));
        let t = Instant::now();
        let r = engine.run_batch(form_batch(), None, None).await;
        whole.push(ms(t));
        if r.status != BatchStatus::Completed {
            return Err(format!("run {run}: {:?}", r.status));
        }
        for st in &r.steps {
            if let Some(v) = steps.get_mut(st.index) {
                v.push(st.elapsed_us as f64 / 1e3);
            }
        }
        let title = page
            .evaluate("document.title")
            .await
            .ctx("reading the page")?;
        if title != "Profile created" {
            return Err(format!("run {run}: the page's title is {title}"));
        }
    }
    let posted = input.posted();
    if !posted.is_empty() {
        return Err(format!("the form used OS input: {posted:?}"));
    }
    let mut rows = vec![
        Row::from_samples(
            "fill in and submit the two-step form: 6 actions and an expect, one batch",
            Unit::Ms,
            whole,
        )
        .gate(Stat::P90, 300.0),
        Row::from_samples("observe the page before the batch", Unit::Ms, observe),
    ];
    for (name, v) in FORM_STEPS.iter().zip(steps) {
        if !v.is_empty() {
            rows.push(Row::from_samples(format!("step: {name}"), Unit::Ms, v));
        }
    }
    Ok((rows, product))
}

async fn tab_switch(runs: usize) -> Res<Vec<Row>> {
    find_chrome().ctx("Google Chrome is not installed")?;
    let chrome = HeadlessChrome::launch(&LaunchOptions::default()).ctx("launching Chrome")?;
    let browser = Browser::connect(chrome.endpoint())
        .await
        .ctx("connecting to Chrome")?;
    let tab = |name: &str| {
        data_url(&format!(
            "<!doctype html><title>{name}</title><button>{name}</button>"
        ))
    };
    let a = browser.new_page(&tab("Alpha")).await.ctx("opening a tab")?;
    let b = browser.new_page(&tab("Beta")).await.ctx("opening a tab")?;
    let tabs = Arc::new(BrowserTabs::new(
        browser.clone(),
        chrome.endpoint().clone(),
        chrome_app(&chrome),
    ));
    let engine = page_engine(tabs.clone(), Arc::new(RecordingInput::default()));
    tabs.attach(engine.router().clone());
    let activate = |p: &Page| {
        let (conn, id) = (browser.connection().clone(), p.target_id().to_string());
        async move {
            conn.call(
                "Target.activateTarget",
                serde_json::json!({ "targetId": id }),
                None,
            )
            .await
            .map(|_| ())
        }
    };
    let mut took = Vec::new();
    // The first two switches meet each tab; the numbers are for tabs
    // deskmage has seen before.
    for i in 0..runs + 2 {
        let (p, name) = if i % 2 == 0 {
            (&a, "Alpha")
        } else {
            (&b, "Beta")
        };
        activate(p).await.ctx("switching tabs")?;
        let t = Instant::now();
        let parts = tabs
            .snapshot(&ObserveScope::default())
            .await
            .ctx("looking at the browser")?;
        let elapsed = ms(t);
        let title = parts.first().and_then(|p| p.app.window_title.as_deref());
        if title != Some(name) {
            return Err(format!("followed {title:?}, not {name}"));
        }
        if i >= 2 {
            took.push(elapsed);
        }
    }
    drop(engine);
    Ok(vec![Row::from_samples(
        "the user switches tabs → the next look follows and snapshots the new tab",
        Unit::Ms,
        took,
    )])
}

// -------------------------------------------------------------- overlay

fn overlay(events: &Receiver<OverlayEvent>) -> Res<Vec<Row>> {
    let wait = |what: &str, want: OverlayEvent| -> Res<()> {
        let deadline = Instant::now() + WAIT;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match events.recv_timeout(left) {
                Ok(e) if e == want => return Ok(()),
                Ok(_) => {}
                Err(_) => return Err(format!("the overlay never reported {what}")),
            }
        }
    };
    wait("ready", OverlayEvent::Ready)?;
    let o = MacOverlay::shared();
    let displays = system::displays().ctx("listing displays")?;
    let screen = displays.first().ctx("no display")?.frame;
    o.apply(OverlayCommand::Pill {
        mode: PillMode::Act,
        text: "deskmage benchmark: overlay pacing".into(),
    })
    .ctx("showing the pill")?;
    o.stats(true);
    for i in 0..12 {
        let at = Point::new(
            screen.x + 160.0 + f64::from(i % 4) * (screen.w - 320.0) / 3.0,
            screen.y + 160.0 + f64::from(i / 4) * (screen.h - 320.0) / 2.0,
        );
        o.apply(OverlayCommand::Cursor { at, visible: true })
            .ctx("moving the pointer")?;
        wait("the pointer settling", OverlayEvent::CursorSettled)?;
    }
    let s = o.stats(true);
    // Idle, before anything is hidden (hiding animates).
    let cpu = o.measure_idle_cpu(Duration::from_millis(1500));
    let idle = o.stats(true);
    o.apply(OverlayCommand::Cursor {
        at: Point::new(screen.x, screen.y),
        visible: false,
    })
    .ctx("hiding the pointer")?;
    o.apply(OverlayCommand::Pill {
        mode: PillMode::Idle,
        text: String::new(),
    })
    .ctx("hiding the pill")?;
    if s.frames == 0 {
        return Err("the display link reported no frames".into());
    }
    let period = 1000.0 / s.refresh_hz;
    Ok(vec![
        Row::summary(
            format!(
                "frame interval while the pointer flies ({:.0} Hz display; up to {:.0} Hz requested)",
                s.refresh_hz, s.max_requested_hz
            ),
            Unit::Ms,
            s.frames as usize,
            s.interval_p50_ms,
            s.interval_p95_ms,
            s.interval_max_ms,
        )
        .gate(Stat::P95, period * 1.25),
        Row::summary(
            "main-thread work per frame (layout and commit)",
            Unit::Ms,
            s.frames as usize,
            s.work_p50_ms,
            s.work_p95_ms,
            s.work_max_ms,
        )
        .gate(Stat::P95, 4.0),
        Row::single(
            format!(
                "frames dropped (an interval over 1.5 periods), of {}",
                s.frames
            ),
            Unit::Count,
            s.dropped as f64,
        ),
        Row::single(
            format!(
                "idle CPU over 1.5 s, nothing moving ({} frames drawn)",
                idle.frames
            ),
            Unit::Percent,
            cpu,
        )
        .gate(Stat::Value, 1.0),
    ])
}

// ---------------------------------------------------------------- audio

fn flush_row(metric: &str, ns: Vec<u64>) -> Row {
    Row::from_samples(
        metric,
        Unit::Ms,
        ns.into_iter().map(|n| n as f64 / 1e6).collect(),
    )
    .gate(Stat::P95, 30.0)
}

/// Barge-in on the real sound output, playing only silence. With
/// `microphone`, again through voice processing (echo cancellation), which
/// opens the microphone for a few seconds.
async fn audio(runs: usize, microphone: bool) -> Res<Vec<Row>> {
    let audio = MacAudio::new();
    let clock = || audio.clock_ns();
    let trials = (runs as u64 * 2).max(24);
    let (mut w, r, ctl) = playback(MODEL_OUTPUT_RATE, 4096);
    let stream = audio
        .start_duplex(AudioConfig::default(), None, Some(r))
        .ctx("opening the sound output")?;
    let device_ms = stream.info.output_latency_ns as f64 / 1e6;
    let ns = measure_flushes(&clock, &mut w, &ctl, trials).await?;
    drop(stream);
    let mut rows = vec![
        flush_row("Flush to silence at the speaker", ns),
        Row::single(
            "… of which the output device's own latency",
            Unit::Ms,
            device_ms,
        ),
    ];
    if !microphone {
        return Ok(rows);
    }
    if audio.microphone_access() != MicAccess::Granted {
        return Err("--microphone needs the Microphone permission".into());
    }
    let (tx, rx) = std::sync::mpsc::channel::<usize>();
    let sink: AudioSink = Box::new(move |s: &[f32]| {
        let _ = tx.send(s.len());
    });
    let (mut w, r, ctl) = playback(MODEL_OUTPUT_RATE, 4096);
    let stream = audio
        .start_duplex(AudioConfig::default(), Some(sink), Some(r))
        .ctx("starting voice processing")?;
    if !stream.info.voice_processing {
        return Err("voice processing did not start".into());
    }
    let t0 = audio.clock_ns();
    let ns = measure_flushes(&clock, &mut w, &ctl, trials).await?;
    let secs = (audio.clock_ns() - t0) as f64 / 1e9;
    drop(stream);
    let captured: usize = rx.try_iter().sum();
    rows.push(flush_row(
        "Flush to silence, voice processing on (microphone open)",
        ns,
    ));
    rows.push(Row::single(
        "Echo-cancelled capture delivered at 16 kHz, samples/s",
        Unit::Count,
        captured as f64 / secs,
    ));
    Ok(rows)
}

// ------------------------------------------------------------------ run

fn section(title: &str, how: &str, result: Res<Vec<Row>>) -> Section {
    Section {
        title: title.into(),
        how: how.into(),
        result,
    }
}

/// Run every measurement in turn. Call on a worker thread while the main
/// thread runs the overlay's AppKit loop. `microphone` adds the voice
/// processing measurements, which open the microphone.
pub fn run(runs: usize, overlay_events: &Receiver<OverlayEvent>, microphone: bool) -> DeviceReport {
    let mut report = DeviceReport::default();
    if let Ok(d) = system::displays()
        && let Some(main) = d.first()
    {
        report
            .setup
            .push(format!("{} Hz main display", main.max_fps));
    }

    let rt = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            report.sections.push(section(
                "Every measurement",
                "",
                Err(format!("no async runtime: {e}")),
            ));
            return report;
        }
    };
    // Each measurement is a task of its own: a panic marks its section
    // and the others still run.
    let task = |fut: std::pin::Pin<Box<dyn Future<Output = Res<Vec<Row>>> + Send>>| {
        rt.block_on(async {
            tokio::spawn(fut)
                .await
                .unwrap_or_else(|e| Err(format!("the measurement panicked: {e}")))
        })
    };

    report.sections.push(section(
        "Semantic actions (accessibility)",
        "DeskmageFixture, a native AppKit test app, acted on through the engine the way an \
         agent's batch is: real accessibility (AXPress, AXSetValue) in Background mode, \
         with the firewall and the snapshot-token checks. Each press and each value is \
         confirmed from the fixture's own log.",
        task(Box::pin(semantic(runs))),
    ));
    report.sections.push(section(
        "Tier 0 instant commands",
        "The instant-command grammar, with no model call. First routing alone, then \
         \"press escape\" end to end: parsed, routed, run through the engine, and delivered \
         to the fixture, which logs receiving it.",
        task(Box::pin(tier0(runs))),
    ));
    report.sections.push(section(
        "Kill switch on the real event tap",
        "The event tap, armed as the daemon arms it. Four modifiers are held through \
         deskmage's input. A second Escape that is not deskmage's own (posted untagged, to \
         the fixture only) fires the kill switch, and every held key must come up; the \
         fixture confirms it.",
        task(Box::pin(kill_switch(runs))),
    ));
    report.sections.push(section(
        "Capture and secure-field masking (ScreenCaptureKit)",
        "Capture confined to the fixture's window, with a password typed into its secure \
         field. The numbers count only if that field's pixels came out black. Then the \
         frame stream: the fixture changes a line of text, timed until the differ sees \
         changed tiles. That includes the app redrawing and the window server \
         compositing. The count is taken before busy-region suppression, since the same \
         line changing 20 times is soon, and rightly, marked busy; the simulated \
         `busy_banner` scenario covers suppression.",
        task(Box::pin(capture(runs))),
    ));
    report.sections.push(section(
        "Barge-in: silencing the model's voice",
        "The real default output, playing only silence, through the same engine voice mode \
         uses (a 128-frame IO buffer). The queue is flushed as a barge-in or Esc flushes it, \
         at phases spread over the render period; each latency runs from the request to \
         the first sample after it reaching the speaker, as CoreAudio schedules it: the \
         render's presentation time plus the device's own output latency (on built-in \
         speakers, mostly their DSP). With --microphone, the same through voice processing \
         (echo cancellation) with the microphone open. No acoustic loopback: that would \
         need sound.",
        task(Box::pin(audio(runs, microphone))),
    ));
    report.sections.push(section(
        "OCR (Apple Vision)",
        "Text recognition on a screenshot of the fixture's window. Each recognizer must \
         first read the fixture's caption.",
        task(Box::pin(ocr(runs))),
    ));

    let form = rt.block_on(async {
        tokio::spawn(cdp_form(runs))
            .await
            .unwrap_or_else(|e| Err(format!("the measurement panicked: {e}")))
    });
    let (form, product) = match form {
        Ok((rows, product)) => (Ok(rows), Some(product)),
        Err(e) => (Err(e), None),
    };
    if let Some(p) = &product {
        report.setup.push(format!("{p} (headless)"));
    }
    report.sections.push(section(
        "Browser form over DevTools",
        "A disposable headless Chrome on a temporary profile, on a local two-step sign-up \
         form (the page the deskmage-cdp tests use). One batch fills it in and waits for the \
         confirmation. Every run is checked against the page's own state, and no OS input \
         is allowed.",
        form,
    ));
    report.sections.push(section(
        "Following the browser tab in front",
        "Two tabs in a headless Chrome, with the tab follower as the engine's backend. \
         After a tab switch: the time until a look at the browser returns the new tab's \
         snapshot.",
        task(Box::pin(tab_switch(runs))),
    ));

    let paced = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| overlay(overlay_events)))
        .unwrap_or_else(|_| Err("the measurement panicked".into()));
    report.sections.push(section(
        "Overlay: frame pacing and idle cost",
        "The click-through overlay on the main display. The companion pointer flies between \
         12 points while the display link times each frame. Then it sits idle with nothing \
         moving.",
        paced,
    ));
    report
}
