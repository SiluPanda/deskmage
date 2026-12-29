//! The DevTools client and page backend against a real Chrome.
//!
//! Every test launches its own disposable headless Chrome on a throwaway
//! profile (deleted afterwards) and loads local pages only: the user's own
//! browser and profiles are never touched, and no page reaches the network.
//! Without a Chrome installation these tests report that and pass.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use deskmage_cdp::access::CdpAccessibility;
use deskmage_cdp::browser::{Browser, Page};
use deskmage_cdp::discovery::discover;
use deskmage_cdp::launch::{HeadlessChrome, LaunchOptions, find_chrome};
use deskmage_core::action::{Action, Batch, Condition, ElementQuerySpec, ExecMode, Target};
use deskmage_core::firewall::Firewall;
use deskmage_core::gate::DenyAllGate;
use deskmage_core::geometry::Rect;
use deskmage_core::input::recording::{Posted, RecordingInput};
use deskmage_core::platform::{
    ElementOp, MouseEventKind, ObserveScope, PlatformAccessibility, PlatformError,
};
use deskmage_core::runner::{BatchStatus, Engine, EngineConfig, EngineParts, StepError};
use deskmage_core::snapshot::{AppContext, ElementSource, RawSnapshot, Role};
use serde_json::Value;

const WAIT: Duration = Duration::from_secs(15);

/// The two-step sign-up form the benchmark fills.
const FORM: &str = include_str!("pages/signup-form.html");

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

struct Session {
    chrome: HeadlessChrome,
    page: Page,
    cdp: Arc<CdpAccessibility>,
}

/// A fresh Chrome with one tab on `html`; `None` if Chrome is not installed.
async fn session(html: &str) -> Option<Session> {
    if find_chrome().is_none() {
        eprintln!("skipped: no Chrome installed");
        return None;
    }
    let chrome = HeadlessChrome::launch(&LaunchOptions::default()).expect("launch");
    let browser = Browser::connect(chrome.endpoint()).await.unwrap();
    let page = browser.new_page("about:blank").await.unwrap();
    let app = AppContext {
        bundle_id: Some("com.google.Chrome".into()),
        name: "Google Chrome".into(),
        pid: Some(chrome.pid() as i32),
        window_title: None,
        url: None,
    };
    let cdp = Arc::new(CdpAccessibility::new(page.clone(), app).await.unwrap());
    cdp.navigate(&data_url(html)).await.unwrap();
    Some(Session { chrome, page, cdp })
}

fn engine_for(
    cdp: &Arc<impl PlatformAccessibility + 'static>,
) -> (Arc<Engine>, Arc<RecordingInput>) {
    let input = Arc::new(RecordingInput::default());
    let engine = Engine::new(EngineParts {
        primary: cdp.clone(),
        primary_source: ElementSource::Cdp,
        extra: Vec::new(),
        input: input.clone(),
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
    });
    (engine, input)
}

fn find<'a>(
    s: &'a RawSnapshot,
    label: &str,
    role: Role,
) -> &'a deskmage_core::snapshot::RawElement {
    s.elements
        .iter()
        .find(|e| e.label == label && e.role == role)
        .unwrap_or_else(|| {
            let all: Vec<_> = s
                .elements
                .iter()
                .map(|e| (e.role.as_str(), e.label.as_str()))
                .collect();
            panic!("no {role:?} {label:?} in {all:?}")
        })
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    sorted[((sorted.len() - 1) as f64 * p).round() as usize]
}

/// Wait until `page` reports itself `visible` and `focused`, as the tab in
/// front does (`[true, true]`) and a tab behind it (`[false, false]`). A
/// tab switch is done in the browser when its call returns, but each page
/// hears of it over its own channel, and on a busy machine a DevTools call
/// can reach the page first. The page's own events say when it has heard,
/// and it is asked again each second, in case one of them never comes.
async fn until_state(page: &Page, visible: bool, focused: bool) {
    let js = format!(
        "new Promise(done => {{ \
           const on = [[document, 'visibilitychange'], [window, 'focus'], [window, 'blur']]; \
           const check = () => {{ \
             if ((document.visibilityState === 'visible') === {visible} \
                 && document.hasFocus() === {focused}) {{ \
               for (const [t, e] of on) t.removeEventListener(e, check); \
               done(true); \
             }} \
           }}; \
           for (const [t, e] of on) t.addEventListener(e, check); \
           check(); \
         }})"
    );
    let mut heard = None;
    for _ in 0..30 {
        let answer = tokio::time::timeout(Duration::from_secs(1), page.evaluate(&js)).await;
        if matches!(answer, Ok(Ok(Value::Bool(true)))) {
            return;
        }
        heard = Some(answer);
    }
    panic!("the page never reported visible {visible}, focused {focused}: {heard:?}");
}

/// Ask the browser to put the tab of `page` in front.
async fn put_in_front(browser: &Browser, page: &Page) {
    browser
        .connection()
        .call(
            "Target.activateTarget",
            serde_json::json!({ "targetId": page.target_id() }),
            None,
        )
        .await
        .unwrap();
}

/// A page served from loopback whose answer is held back until `answer`
/// is sent: until then, a browser that asked for it cannot have loaded it.
struct HeldPage {
    url: String,
    /// A message each time the browser asks for the page.
    asked: tokio::sync::mpsc::UnboundedReceiver<()>,
    answer: tokio::sync::watch::Sender<bool>,
}

async fn held_page(html: &'static str) -> HeldPage {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let (asked_tx, asked) = tokio::sync::mpsc::unbounded_channel();
    let (answer, answered) = tokio::sync::watch::channel(false);
    tokio::spawn(async move {
        // Each connection on its own: a browser may open more than one.
        while let Ok((mut conn, _)) = listener.accept().await {
            let (asked_tx, mut answered) = (asked_tx.clone(), answered.clone());
            tokio::spawn(async move {
                let mut head = Vec::new();
                let mut buf = [0u8; 1024];
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    match conn.read(&mut buf).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => head.extend_from_slice(&buf[..n]),
                    }
                }
                let reply = if head.starts_with(b"GET / ") {
                    let _ = asked_tx.send(());
                    if answered.wait_for(|go| *go).await.is_err() {
                        return;
                    }
                    format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{html}",
                        html.len()
                    )
                } else {
                    "HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                        .into()
                };
                let _ = conn.write_all(reply.as_bytes()).await;
            });
        }
    });
    HeldPage { url, asked, answer }
}

/// Is this a shared CI runner (`CI` set, as GitHub Actions does)? Its
/// virtual machines stall for hundreds of milliseconds at a time, so a
/// wall-clock budget is held only on a real machine; everything else a
/// test checks is checked on both.
fn on_shared_runner() -> bool {
    std::env::var("CI").is_ok_and(|v| !matches!(v.trim(), "" | "0" | "false"))
}

#[tokio::test(flavor = "multi_thread")]
async fn discovery_finds_the_disposable_profile_and_its_live_browser() {
    let Some(s) = session("<title>t</title>").await else {
        return;
    };
    // Chrome wrote DevToolsActivePort into the throwaway profile only.
    let ep = discover(s.chrome.profile_dir(), WAIT).await.unwrap();
    assert_eq!(&ep, s.chrome.endpoint());
    assert!(ep.addr.ip().is_loopback());
    let browser = Browser::connect(&ep).await.unwrap();
    let v = browser.version().await.unwrap();
    assert!(v.product.contains("Chrome/"), "{v:?}");
    let pages = browser.pages().await.unwrap();
    assert!(
        pages.iter().any(|p| p.target_id == s.page.target_id()),
        "{pages:?}"
    );
    println!("attached to {} at {}", v.product, ep.ws_url());
}

#[tokio::test(flavor = "multi_thread")]
async fn snapshot_reads_the_form_and_a_typed_password_never_crosses_the_wire() {
    let Some(s) = session(FORM).await else { return };
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let tap = seen.clone();
    s.page
        .connection()
        .inspect_incoming(move |t| tap.lock().unwrap().push(t.to_string()));
    let scope = ObserveScope {
        visible_only: true,
        ..Default::default()
    };
    let snap = &s.cdp.snapshot(&scope).await.unwrap()[0];
    assert_eq!(snap.source, ElementSource::Cdp);
    assert_eq!(
        snap.app.window_title.as_deref(),
        Some("Create your profile")
    );
    let web = &snap.elements[0];
    assert_eq!(
        (web.role.clone(), web.label.as_str()),
        (Role::WebArea, "Create your profile")
    );
    let name = find(snap, "Full name", Role::TextField);
    let pw = find(snap, "Password", Role::SecureTextField);
    assert!(pw.secure);
    find(snap, "Next", Role::Button);
    find(snap, "Create your profile", Role::Heading);
    // Step 2 is hidden: not part of what the page shows.
    assert!(!snap.elements.iter().any(|e| e.label == "Country"));
    // Every element's parent comes before it.
    assert!(
        snap.elements
            .iter()
            .enumerate()
            .all(|(i, e)| e.parent.is_none_or(|p| (p as usize) < i))
    );

    // Type into both fields through the backend, then read everything back.
    let secret = "Tr0ub4dor&3-not-on-the-wire";
    s.cdp
        .perform(name.handle, ElementOp::SetValue("Ada Lovelace".into()))
        .await
        .unwrap();
    s.cdp
        .perform(pw.handle, ElementOp::SetValue(secret.into()))
        .await
        .unwrap();
    let live = s.cdp.read_live(pw.handle).await.unwrap();
    assert!(live.secure && live.value.is_none(), "{live:?}");
    assert_eq!(live.input_type.as_deref(), Some("password"));
    assert_eq!(live.autocomplete.as_deref(), Some("new-password"));
    let focused = s
        .cdp
        .focused()
        .await
        .unwrap()
        .expect("the password field has focus");
    assert_eq!(focused.handle, pw.handle);
    assert!(focused.value.is_none());
    let snap2 = &s.cdp.snapshot(&scope).await.unwrap()[0];
    assert_eq!(
        find(snap2, "Full name", Role::TextField).value.as_deref(),
        Some("Ada Lovelace")
    );
    assert!(
        find(snap2, "Password", Role::SecureTextField)
            .value
            .is_none()
    );
    // The page did get the password (typed with trusted input events)…
    let typed = s
        .page
        .evaluate("[document.getElementById('pw').value.length, formLog.join(' ')]")
        .await
        .unwrap();
    assert_eq!(typed[0], secret.len());
    assert!(
        typed[1].as_str().unwrap().contains("pw:input:true"),
        "{typed}"
    );
    // …but no message from the browser ever carried it.
    let seen = seen.lock().unwrap();
    assert!(seen.len() > 10, "the inspector saw the traffic");
    assert!(
        !seen.iter().any(|m| m.contains(secret)),
        "the password crossed the wire"
    );
}

/// A list is not opened over DevTools. What a person is asked about when it is
/// pressed, they are asked about when it is chosen there, too.
#[tokio::test(flavor = "multi_thread")]
async fn a_list_chooses_by_name_and_asks_as_a_press_does() {
    use deskmage_cdp::tabs::BrowserTabs;
    const PAGE: &str = r#"<!doctype html><meta charset=utf-8><title>Orders</title>
<label>Month <select id=month></select></label>
<label>With these <select id=bulk><option value=0>Choose…<option value=1>Archive<option value=2>Delete</select></label>
<label>Days <select id=days size=4><option value=mo>Monday<option value=tu>Tuesday<option value=all>Delete</select></label>
<label>Volume <input type=range id=volume max=50 step=5></label>
<span id=its>Zoom</span>
<div id=zoom role=slider tabindex=0 aria-labelledby=its aria-valuemin=50 aria-valuemax=200 aria-valuenow=100>-</div>
<script>
month.append(...Array.from({ length: 12 }, (_, i) => new Option(i + 1, i)));
const reset = () => {
  month.value = bulk.value = 0; days.value = 'mo'; volume.value = 25;
  zoom.setAttribute('aria-valuenow', 100);
};
zoom.onkeydown = e => {
  const by = { ArrowUp: 10, ArrowDown: -10 }[e.key] || 0;
  zoom.setAttribute('aria-valuenow', +zoom.getAttribute('aria-valuenow') + by);
};
</script>"#;
    let Some(s) = session(PAGE).await else { return };
    let browser = Browser::connect(s.chrome.endpoint()).await.unwrap();
    let behind = browser.new_page("about:blank").await.unwrap();
    put_in_front(&browser, &s.page).await;
    until_state(&s.page, true, true).await;
    until_state(&behind, false, false).await;
    let app = AppContext {
        name: "Google Chrome".into(),
        pid: Some(s.chrome.pid() as i32),
        ..AppContext::default()
    };
    // A page by itself, and as the tab in front of a browser.
    let tabs = Arc::new(BrowserTabs::new(browser, s.chrome.endpoint().clone(), app));
    let (alone, tabbed) = (engine_for(&s.cdp).0, engine_for(&tabs).0);
    let _watch = s.cdp.attach(alone.router().clone()).await.unwrap();
    tabs.attach(tabbed.router().clone());
    for engine in [alone, tabbed] {
        s.page.evaluate("reset()").await.unwrap();
        engine.observe().await.unwrap();
        for (label, value, says) in [
            // Its number for the page is one less.
            ("Month", "10", "done"),
            ("With these", "archive", "done"),
            ("With these", "Delete", "denied"),
            ("With these", "2", "denied"),
            ("Days", "tu", "done"),
            ("Days", "Delete", "denied"),
            ("Days", "all", "denied"),
            ("Volume", "33", "it is at 35"),
            ("Volume", "80", "a number from 0 to 50"),
            ("Volume", "60%", "done"),
            ("Zoom", "151", "it is at 150"),
            ("Zoom", "10", "a number from 50 to 200"),
        ] {
            let batch = Batch {
                id: None,
                mode: ExecMode::Background,
                actions: vec![Action::SetValue {
                    target: Target::label(label),
                    value: value.into(),
                }],
            };
            let done = engine.run_batch(batch, None, None).await;
            let detail = done.steps[0].detail.clone();
            let said = match done.status {
                BatchStatus::Completed => detail.unwrap_or("done".into()),
                BatchStatus::Denied { .. } => "denied".into(),
                BatchStatus::Failed { error, .. } => error.to_string(),
                other => panic!("{label}: {other:?}"),
            };
            assert!(said.contains(says), "{label} {value}: {said}");
        }
        let state = "[month.value, bulk.value, days.value, volume.value, zoom.ariaValueNow]";
        let is = s.page.evaluate(state).await.unwrap();
        assert_eq!(is, serde_json::json!(["9", "1", "tu", "30", "150"]));
    }
}

/// An editor that a page made may draw a new line a moment later.
#[tokio::test(flavor = "multi_thread")]
async fn the_browsers_own_text_boxes_draw_at_once() {
    const PAGE: &str = r#"<!doctype html><title>Write</title>
<input aria-label=Name><textarea aria-label=Note></textarea>
<div contenteditable role=textbox aria-multiline=true aria-label=Mail>Hi</div>"#;
    let Some(s) = session(PAGE).await else { return };
    let parts = s.cdp.snapshot(&ObserveScope::default()).await.unwrap();
    let mut seen = Vec::new();
    for e in parts[0].elements.iter().filter(|e| e.role.is_text_input()) {
        let own = s.cdp.draws_at_once(e.handle).await.unwrap();
        seen.push((e.label.as_str(), own));
    }
    assert_eq!(seen, [("Name", true), ("Note", true), ("Mail", false)]);
}

/// Lists, boxes and dates: a list of the browser's and one that the page made
/// by itself, whose entries are there only while it is open.
#[tokio::test(flavor = "multi_thread")]
async fn a_value_goes_into_controls_that_are_no_text() {
    const PAGE: &str = r#"<!doctype html><meta charset=utf-8><title>Volunteer</title>
<label>Country <select id=country><option value="">Choose…<option>Austria<option>Norway</select></label>
<span id=shift-name>Shift</span>
<div id=shift role=combobox aria-labelledby=shift-name aria-expanded=false tabindex=0>Choose</div>
<div id=list role=listbox hidden></div>
<label><input type=checkbox id=news> Newsletter</label>
<label><input type=radio name=move id=yes> Yes</label> <label><input type=radio name=move id=no> No</label>
<label>Start <input type=date id=start></label> <label>Month paid <input type=month id=paid></label>
<label>At <input type=time id=at></label> <label>Meeting <input type=datetime-local id=meeting></label>
<label>Ink <input type=color id=ink></label> <label>Volume <input type=range id=volume max=50></label>
<script>
const heard = [];
for (const t of ['input', 'change']) addEventListener(t, e => heard.push(e.target.id + ':' + t), true);
shift.onclick = () => {
  const open = list.hidden = !list.hidden;
  shift.setAttribute('aria-expanded', !open);
  list.replaceChildren(...(open ? [] : ['Morning', 'Evening']).map(name => {
    const entry = document.createElement('div');
    entry.setAttribute('role', 'option');
    entry.textContent = name;
    entry.onclick = () => { shift.textContent = name; shift.click(); };
    return entry;
  }));
};
</script>"#;
    let Some(s) = session(PAGE).await else { return };
    let (engine, _) = engine_for(&s.cdp);
    let _watch = s.cdp.attach(engine.router().clone()).await.unwrap();
    engine.observe().await.unwrap();
    let set = async |label: &str, value: &str| {
        let batch = Batch {
            id: None,
            mode: ExecMode::Background,
            actions: vec![Action::SetValue {
                target: Target::label(label),
                value: value.into(),
            }],
        };
        match engine.run_batch(batch, None, None).await.status {
            BatchStatus::Completed => None,
            BatchStatus::Failed { error, .. } => Some(error.to_string()),
            other => panic!("{label}: {other:?}"),
        }
    };
    for (label, value) in [
        ("Country", "norway"),
        ("Shift", "Evening"),
        ("Newsletter", "1"),
        ("No", "1"),
        ("Start", "2027-01-18"),
        ("Month paid", "2027-02"),
        ("At", "14:30"),
        ("Meeting", "2027-01-18 09:15"),
        ("Ink", "#1D5FD6"),
        ("Volume", "40%"),
    ] {
        assert_eq!(set(label, value).await, None, "{label}");
    }
    let state = "[country.value, shift.textContent, list.hidden, news.checked, no.checked, \
                 start.value, paid.value, at.value, meeting.value, ink.value, volume.value]";
    let is = s.page.evaluate(state).await.unwrap();
    let want = serde_json::json!([
        "Norway",
        "Evening",
        true,
        true,
        true,
        "2027-01-18",
        "2027-02",
        "14:30",
        "2027-01-18T09:15",
        "#1d5fd6",
        "20"
    ]);
    assert_eq!(is, want);
    // The page is told of each, as when a person does it.
    let told = "['country', 'news', 'no', 'start', 'paid', 'at', 'meeting', 'ink', 'volume']\
                .filter(id => !heard.includes(id + ':input') || !heard.includes(id + ':change'))";
    assert_eq!(s.page.evaluate(told).await.unwrap(), serde_json::json!([]));
    // What they do not take is said, and nothing is changed.
    for (label, value, why) in [
        (
            "Country",
            "Sweden",
            "it has \"Choose…\", \"Austria\", \"Norway\"",
        ),
        ("Shift", "Night", "it has \"Morning\", \"Evening\""),
        (
            "Start",
            "18 January 2027",
            "this takes a date, as in 2027-01-31",
        ),
        ("At", "half past two", "this takes a time, as in 14:30"),
        ("Ink", "blue", "this takes a color, as in #1d5fd6"),
        ("Volume", "loud", "this takes a number"),
        ("Newsletter", "monthly", "this is on or off"),
    ] {
        let error = set(label, value).await.expect(label);
        assert!(error.contains(why), "{label}: {error}");
    }
    assert_eq!(s.page.evaluate(state).await.unwrap(), want);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_engine_fills_a_two_step_form_well_under_300_ms() {
    let Some(s) = session(FORM).await else { return };
    let (engine, input) = engine_for(&s.cdp);
    let _watch = s.cdp.attach(engine.router().clone()).await.unwrap();
    let form = data_url(FORM);
    let batch = || Batch {
        id: None,
        mode: ExecMode::Background,
        actions: vec![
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
        ],
    };
    const RUNS: usize = 12;
    let mut total = Vec::with_capacity(RUNS);
    let mut observe = Vec::with_capacity(RUNS);
    let mut steps: Vec<Vec<f64>> = (0..7).map(|_| Vec::with_capacity(RUNS)).collect();
    for run in 0..RUNS {
        s.cdp.navigate(&form).await.unwrap();
        let t = Instant::now();
        engine.observe().await.unwrap();
        observe.push(t.elapsed().as_secs_f64() * 1e3);
        let t = Instant::now();
        let r = engine.run_batch(batch(), None, None).await;
        let ms = t.elapsed().as_secs_f64() * 1e3;
        assert_eq!(
            r.status,
            BatchStatus::Completed,
            "run {run}: {:#?}",
            r.steps
        );
        for st in &r.steps {
            steps[st.index].push(st.elapsed_us as f64 / 1e3);
        }
        total.push(ms);
        // The page saw exactly what a person filling it in would cause.
        let state = s
            .page
            .evaluate(
                "(() => { const $ = id => document.getElementById(id); \
                 return [$('name').value, $('email').value, $('country').value, \
                         $('terms').checked, document.title, formLog]; })()",
            )
            .await
            .unwrap();
        assert_eq!(state[0], "Ada Lovelace");
        assert_eq!(state[1], "ada@example.com");
        assert_eq!(state[2], "no");
        assert_eq!(state[3], true);
        assert_eq!(state[4], "Profile created");
        let log: Vec<&str> = state[5]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        for want in [
            "name:input:true",
            "email:input:true",
            "next:click:true",
            "terms:input:true",
            "submit:true",
        ] {
            assert!(
                log.contains(&want),
                "run {run}: {want} missing from {log:?}"
            );
        }
    }
    // Everything went through the page: no OS keyboard or pointer at all.
    assert!(input.posted().is_empty(), "{:?}", input.posted());
    total.sort_by(f64::total_cmp);
    observe.sort_by(f64::total_cmp);
    println!(
        "two-step form, 6 actions + expect, {RUNS} runs: p50 {:.1} ms, p90 {:.1} ms, max {:.1} ms (observe before: p50 {:.1} ms)",
        percentile(&total, 0.5),
        percentile(&total, 0.9),
        total[RUNS - 1],
        percentile(&observe, 0.5)
    );
    let names = [
        "set_value name",
        "set_value email",
        "press Next",
        "set_value country",
        "press terms",
        "press Create",
        "expect",
    ];
    for (i, mut v) in steps.into_iter().enumerate() {
        v.sort_by(f64::total_cmp);
        println!(
            "  step {i} {:<18} p50 {:>6.2} ms",
            names[i],
            percentile(&v, 0.5)
        );
    }
    if on_shared_runner() {
        println!("  (the 300 ms budget is held on a real machine, not on a shared CI runner)");
        return;
    }
    assert!(
        percentile(&total, 0.5) < 300.0,
        "p50 {:.1} ms",
        percentile(&total, 0.5)
    );
    assert!(
        percentile(&total, 0.9) < 300.0,
        "p90 {:.1} ms",
        percentile(&total, 0.9)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_token_from_before_a_navigation_is_rejected_not_clicked() {
    let Some(s) = session(FORM).await else { return };
    let (engine, _input) = engine_for(&s.cdp);
    let _watch = s.cdp.attach(engine.router().clone()).await.unwrap();
    let snap = engine.observe().await.unwrap();
    let next = snap
        .elements
        .iter()
        .find(|e| e.label == "Next")
        .expect("Next")
        .token;
    // A new document: every CDP token from before is void.
    s.cdp.navigate(&data_url(FORM)).await.unwrap();
    let r = engine
        .run_batch(
            Batch {
                id: None,
                mode: ExecMode::Background,
                actions: vec![Action::Press {
                    target: Target {
                        element: Some(next),
                        ..Default::default()
                    },
                }],
            },
            None,
            None,
        )
        .await;
    // The plan's view of the page is void: the batch stops at its first
    // step, reporting the token as invalidated by the new document.
    match &r.status {
        BatchStatus::Diverged {
            step: 0,
            error: StepError::Token(_),
        } => {}
        other => panic!("{other:?}"),
    }
    let log = s.page.evaluate("formLog.length").await.unwrap();
    assert_eq!(log, 0, "nothing was clicked");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_covered_button_is_refused_and_hit_testing_finds_the_cover() {
    const PAGE: &str = r#"<!doctype html><title>Covered</title>
<button id="b" style="position:absolute;left:40px;top:40px;width:160px;height:40px">Accept all</button>
<div role="dialog" aria-label="Cookie banner" style="position:fixed;inset:0 0 auto 0;height:200px;background:#eee"></div>
<script>window.clicked = 0; document.getElementById('b').onclick = () => window.clicked++;</script>"#;
    let Some(s) = session(PAGE).await else { return };
    let scope = ObserveScope {
        visible_only: true,
        ..Default::default()
    };
    let snap = &s.cdp.snapshot(&scope).await.unwrap()[0];
    let button = find(snap, "Accept all", Role::Button);
    match s.cdp.perform(button.handle, ElementOp::Press).await {
        Err(PlatformError::Backend(m)) => assert!(m.contains("covered by <div>"), "{m}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(s.page.evaluate("window.clicked").await.unwrap(), 0);
    // The point the button occupies belongs to the banner.
    let hit = s
        .cdp
        .hit_test(button.frame.center())
        .await
        .unwrap()
        .expect("something is there");
    assert_eq!(
        (hit.role, hit.label.as_str()),
        (Role::Dialog, "Cookie banner")
    );
    // Once the banner is gone, the same press goes through.
    s.page
        .evaluate("document.querySelector('[role=dialog]').remove()")
        .await
        .unwrap();
    s.cdp
        .perform(button.handle, ElementOp::Press)
        .await
        .unwrap();
    assert_eq!(s.page.evaluate("window.clicked").await.unwrap(), 1);
    let hit = s
        .cdp
        .hit_test(button.frame.center())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(hit.handle, button.handle);
    // Hidden is not gone: the element is still there to read.
    s.page
        .evaluate("document.getElementById('b').style.display = 'none'")
        .await
        .unwrap();
    let hidden = s.cdp.read_live(button.handle).await.unwrap();
    assert_eq!(hidden.frame.area(), 0.0, "{hidden:?}");
    // A removed element reads as gone.
    s.page
        .evaluate("document.getElementById('b').remove()")
        .await
        .unwrap();
    assert!(matches!(
        s.cdp.read_live(button.handle).await,
        Err(PlatformError::ElementGone)
    ));
}

/// The real pointer's click goes to what is on top in the page: to the
/// target, or nowhere.
#[tokio::test(flavor = "multi_thread")]
async fn the_pointer_clicks_what_is_asked_for_or_nothing() {
    const PAGE: &str = r##"<!doctype html><title>Shop</title>
<style>body > * { position: absolute; left: 40px; width: 160px; height: 30px; margin: 0 }</style>
<button style="top:40px"><b>Plain</b></button>
<button style="top:90px">Shiny</button>
<div style="top:90px;pointer-events:none"><i>new</i></div>
<button style="top:130px">Sizes</button>
<button style="top:165px">Weights</button>
<div role="dialog" aria-label="Sign up" style="top:120px;height:80px;background:#eee">
  <button style="position:absolute;left:0;top:45px;width:160px;height:30px">Join</button></div>
<button style="top:210px">Colours</button>
<a href="#x" style="top:210px">Advert</a>
<label style="top:250px"><input type="checkbox" style="opacity:0;position:absolute"><span>Agree</span></label>
<p style="top:300px" title="Note">Read <a href="#y">the terms</a></p>"##;
    let Some(s) = session(PAGE).await else { return };
    let (engine, input) = engine_for(&s.cdp);
    for (label, role, over) in [
        ("Plain", "button", None),
        ("Shiny", "button", None),
        ("Join", "button", None),
        ("Agree", "check_box", None),
        ("the terms", "link", None),
        ("Sizes", "button", Some("Sign up")),
        ("Weights", "button", Some("Join")),
        ("Colours", "button", Some("Advert")),
    ] {
        engine.observe().await.unwrap();
        let before = input.posted().len();
        let click = serde_json::json!({ "mode": "drive", "actions": [
            { "op": "click", "target": { "label": label, "role": role } }] });
        let click: Batch = serde_json::from_value(click).unwrap();
        let r = engine.run_batch(click, None, None).await;
        match over {
            None => assert!(r.is_completed(), "{label}: {:#?}", r.status),
            Some(it) => {
                let BatchStatus::Diverged { error, .. } = &r.status else {
                    panic!("{label}: {:#?}", r.status);
                };
                assert!(
                    matches!(error, StepError::Covered(w) if w.contains(it)),
                    "{error}"
                );
                assert_eq!(input.posted().len(), before, "{label}");
            }
        }
    }
}

/// One left click on what is called `label`, in `mode`.
async fn click_on(engine: &Engine, mode: &str, label: &str) -> BatchStatus {
    let click = serde_json::json!({ "mode": mode, "actions": [
        { "op": "click", "target": { "label": label } }] });
    let click: Batch = serde_json::from_value(click).unwrap();
    engine.run_batch(click, None, None).await.status
}

/// Where the pointer pressed, in whole units.
fn pressed(input: &RecordingInput) -> Vec<(i64, i64)> {
    let down = |p: Posted| match p {
        Posted::Mouse(m) if matches!(m.kind, MouseEventKind::Down(_)) => {
            Some((m.at.x.round() as i64, m.at.y.round() as i64))
        }
        _ => None,
    };
    input.posted().into_iter().filter_map(down).collect()
}

/// Where the middle of `#b` is on the screen, as the page has it now. A click
/// there has to go to it.
async fn middle(page: &Page) -> (i64, i64) {
    // Windows has a border below a window too, as wide as those beside it.
    let js = "(() => { const r = document.getElementById('b').getBoundingClientRect(); \
        const x = r.x + r.width / 2, y = r.y + r.height / 2; \
        const border = (outerWidth - innerWidth) / 2; \
        return [screenX + border + x, \
                screenY + outerHeight - border - innerHeight + y, \
                (document.elementFromPoint(x, y) || {}).id]; })()";
    let at = page.evaluate(js).await.unwrap();
    assert_eq!(at[2], "b", "something else gets a click at {at}");
    let whole = |v: &Value| v.as_f64().unwrap().round() as i64;
    (whole(&at[0]), whole(&at[1]))
}

/// A page is as long as it is, and a window shows a part of it. What is on
/// top is asked for at the place where that part has it now: "Archive" is as
/// far above "Next" as the page is scrolled.
#[tokio::test(flavor = "multi_thread")]
async fn a_page_that_is_scrolled_is_clicked_where_things_are_now() {
    const PAGE: &str = r##"<!doctype html><title>Long</title>
<style>body { height: 3000px; margin: 0 }
  a, button { position: absolute; left: 40px; width: 100px; height: 30px }</style>
<a href="#a" style="top: 300px">Archive</a>
<button id="b" style="top: 600px" onclick="document.title = 'Pressed'">Next</button>
<button style="top: 2400px" onclick="document.title = 'Far'">Last</button>"##;
    let Some(s) = session(PAGE).await else { return };
    let (engine, input) = engine_for(&s.cdp);
    // It was scrolled before the look, or after it, or not to there yet.
    for (before, after) in [(300, 300), (0, 300), (300, 100), (1500, 1500)] {
        s.page.evaluate("document.title = 'Long'").await.unwrap();
        for mode in ["background", "drive"] {
            let to = |y: i32| format!("scrollTo(0, {y})");
            s.page.evaluate(&to(before)).await.unwrap();
            engine.observe().await.unwrap();
            s.page.evaluate(&to(after)).await.unwrap();
            let had = pressed(&input).len();
            let status = click_on(&engine, mode, "Next").await;
            let why = format!("{before}, {after}, {mode}: {status:?}");
            assert!(matches!(status, BatchStatus::Completed), "{why}");
            let done = pressed(&input).split_off(had);
            match mode {
                "drive" => assert_eq!(done, [middle(&s.page).await], "{why}"),
                _ => assert!(done.is_empty(), "{why}"),
            }
        }
        // The pointer's clicks are only recorded here.
        let title = s.page.evaluate("document.title").await.unwrap();
        assert_eq!(title, "Pressed", "{before}, {after}");
    }
    // A look only: the page stays where it is.
    s.page.evaluate("scrollTo(0, 0)").await.unwrap();
    engine.observe().await.unwrap();
    let status = click_on(&engine, "dry_run", "Last").await;
    assert!(matches!(status, BatchStatus::Completed), "{status:?}");
    assert_eq!(s.page.evaluate("scrollY").await.unwrap(), 0);

    // The window was moved since the look.
    let window = s
        .page
        .call("Browser.getWindowForTarget", serde_json::json!({}));
    let window = window.await.unwrap();
    let to = serde_json::json!({
        "windowId": window["windowId"], "bounds": { "left": 60, "top": 70 } });
    s.page.call("Browser.setWindowBounds", to).await.unwrap();
    let had = pressed(&input).len();
    let status = click_on(&engine, "drive", "Next").await;
    assert!(matches!(status, BatchStatus::Completed), "{status:?}");
    let at = s.page.evaluate("[screenX, screenY]").await.unwrap();
    assert_eq!(at, serde_json::json!([60, 70]));
    assert_eq!(pressed(&input)[had..], [middle(&s.page).await]);
}

/// Accessibility does not tell of all that a page draws. What takes the click
/// is something else than the button all the same.
#[tokio::test(flavor = "multi_thread")]
async fn what_covers_a_button_and_is_no_control_gets_no_click() {
    const PAGE: &str = r#"<!doctype html><title>Shop</title>
<style>button, #over > * { position: absolute; left: 40px; top: 40px; width: 160px; height: 30px;
  border: 0; margin: 0 }</style>
<button id="b" onclick="document.title = 'Bought'">Add</button><div id="over"></div>"#;
    let Some(s) = session(PAGE).await else { return };
    let (engine, input) = engine_for(&s.cdp);
    for (over, by) in [
        (
            "<iframe srcdoc='<p>An advert</p>'></iframe>",
            Some("<iframe>"),
        ),
        ("<canvas></canvas>", Some("<canvas>")),
        ("<video></video>", Some("<video>")),
        ("<div></div>", Some("<div>")),
        // These let it through.
        ("<div style='pointer-events: none'></div>", None),
        ("", None),
    ] {
        let js = format!("document.getElementById('over').innerHTML = {over:?}; 0");
        s.page.evaluate(&js).await.unwrap();
        for mode in ["background", "auto", "drive"] {
            s.page.evaluate("document.title = 'Shop'").await.unwrap();
            engine.observe().await.unwrap();
            let had = input.posted().len();
            let status = click_on(&engine, mode, "Add").await;
            let why = format!("{over}, {mode}: {status:?}");
            let title = s.page.evaluate("document.title").await.unwrap();
            let Some(by) = by else {
                assert!(matches!(status, BatchStatus::Completed), "{why}");
                assert_eq!(title == "Bought", mode != "drive", "{why}");
                continue;
            };
            let BatchStatus::Diverged { error, .. } = &status else {
                panic!("{why}");
            };
            assert!(
                matches!(error, StepError::Covered(w) if w.contains(by)),
                "{why}"
            );
            assert_eq!((title, input.posted().len()), ("Shop".into(), had), "{why}");
        }
    }
}

/// A page that keeps a bar at its top scrolls under it. The page is moved
/// until the button is clear of that.
#[tokio::test(flavor = "multi_thread")]
async fn a_button_under_the_bar_of_a_page_comes_out_first() {
    const PAGE: &str = r##"<!doctype html><title>News</title>
<style>body { height: 3000px; margin: 0 }
  nav { position: fixed; z-index: 1; top: 0; left: 0; right: 0; height: 90px; background: #eee }
  nav a { position: absolute; left: 0; top: 0; width: 400px; height: 90px }
  button { position: absolute; left: 40px; top: 500px; width: 100px; height: 30px }</style>
<nav><a href="#home">Home</a></nav>
<button id="b" onclick="document.title = 'Shared'">Share</button>"##;
    let Some(s) = session(PAGE).await else { return };
    let (engine, input) = engine_for(&s.cdp);
    for mode in ["background", "auto", "drive"] {
        s.page
            .evaluate("document.title = 'News'; scrollTo(0, 460)")
            .await
            .unwrap();
        engine.observe().await.unwrap();
        let had = pressed(&input).len();
        let status = click_on(&engine, mode, "Share").await;
        assert!(
            matches!(status, BatchStatus::Completed),
            "{mode}: {status:?}"
        );
        match mode {
            "drive" => assert_eq!(pressed(&input)[had..], [middle(&s.page).await]),
            _ => assert_eq!(s.page.evaluate("document.title").await.unwrap(), "Shared"),
        }
    }
}

/// A component's button is drawn in a tree of its own, and an open folder has
/// its files in it.
#[tokio::test(flavor = "multi_thread")]
async fn what_an_element_is_made_of_is_told_from_what_is_in_it() {
    const PAGE: &str = r#"<!doctype html><title>Files</title>
<style>* { margin: 0 } x-button { display: inline-block }</style>
<x-button role="button" aria-label="Save" tabindex="0"></x-button>
<label for="x">Backups</label><input id="x" type="checkbox" style="position:absolute;left:-999px">
<ul role="tree"><li role="treeitem" aria-label="src" aria-expanded="true">src
  <ul role="group"><li role="treeitem" aria-label="main.rs">main.rs</li>
    <li role="treeitem" aria-label="lib.rs">lib.rs</li></ul></li></ul>
<script>
  window.done = [];
  customElements.define('x-button', class extends HTMLElement {
    constructor() {
      super();
      this.attachShadow({ mode: 'open' }).innerHTML = '<div style="padding: 20px"><b>Save</b></div>';
      this.addEventListener('click', () => done.push('Save'));
    }
  });
  for (const li of document.querySelectorAll('li'))
    li.addEventListener('click', e => { done.push(li.ariaLabel); e.stopPropagation(); });
</script>"#;
    let Some(s) = session(PAGE).await else { return };
    let (engine, input) = engine_for(&s.cdp);
    for mode in ["background", "drive"] {
        for (label, over) in [("Save", None), ("lib.rs", None), ("src", Some(".rs"))] {
            engine.observe().await.unwrap();
            let had = input.posted().len();
            let status = click_on(&engine, mode, label).await;
            let why = format!("{label}, {mode}: {status:?}");
            let done = s.page.evaluate("done.splice(0).join()").await.unwrap();
            match (over, &status) {
                (None, BatchStatus::Completed) => {
                    assert_eq!(done == label, mode == "background", "{why}");
                }
                (
                    Some(it),
                    BatchStatus::Diverged {
                        error: StepError::Covered(w),
                        ..
                    },
                ) => {
                    assert!(w.contains(it) && done == "", "{why}");
                    assert_eq!(input.posted().len(), had, "{why}");
                }
                _ => panic!("{why}"),
            }
        }
    }
}

/// With something beside it, a page cannot know where on the screen it is:
/// the click is then done in the page, and not with the pointer.
#[tokio::test(flavor = "multi_thread")]
async fn a_page_that_cannot_tell_its_place_is_clicked_in_without_the_pointer() {
    const PAGE: &str = "<!doctype html><title>Count</title> \
        <button onclick='document.title = \"One\"' \
                style='position:absolute; left:300px; top:150px'>Add</button>";
    let Some(s) = session(PAGE).await else { return };
    let (engine, input) = engine_for(&s.cdp);
    assert!(s.cdp.sees_places().await.unwrap());
    // As with a side panel open.
    let narrow = serde_json::json!({
        "width": 500, "height": 400, "deviceScaleFactor": 1, "mobile": false });
    s.page
        .call("Emulation.setDeviceMetricsOverride", narrow)
        .await
        .unwrap();
    engine.observe().await.unwrap();
    assert!(!s.cdp.sees_places().await.unwrap());
    let click = serde_json::json!({ "mode": "drive", "actions": [
        { "op": "click", "target": { "label": "Add" } }] });
    let click: Batch = serde_json::from_value(click).unwrap();
    let r = engine.run_batch(click, None, None).await;
    assert!(r.is_completed(), "{:#?}", r.status);
    assert_eq!(s.page.evaluate("document.title").await.unwrap(), "One");
    assert!(input.posted().is_empty(), "{:?}", input.posted());

    // Larger by two fingers on a trackpad, which its window does not know.
    let none = serde_json::json!({});
    s.page
        .call("Emulation.clearDeviceMetricsOverride", none)
        .await
        .unwrap();
    // The page has its old size a moment after that is answered.
    let wide = "new Promise(done => { \
        const look = () => innerWidth > 500 ? done(true) : setTimeout(look, 10); \
        look(); })";
    assert_eq!(s.page.evaluate(wide).await.unwrap(), true);
    assert!(s.cdp.sees_places().await.unwrap());
    let twice = serde_json::json!({ "pageScaleFactor": 2 });
    s.page
        .call("Emulation.setPageScaleFactor", twice)
        .await
        .unwrap();
    let scale = s.page.evaluate("visualViewport.scale").await.unwrap();
    assert_eq!(scale, 2);
    assert!(!s.cdp.sees_places().await.unwrap());
    s.page.evaluate("document.title = 'Count'").await.unwrap();
    let status = click_on(&engine, "drive", "Add").await;
    assert!(matches!(status, BatchStatus::Completed), "{status:?}");
    assert_eq!(s.page.evaluate("document.title").await.unwrap(), "One");
    assert!(input.posted().is_empty(), "{:?}", input.posted());
}

#[tokio::test(flavor = "multi_thread")]
async fn pressing_a_group_is_judged_as_the_button_in_its_middle() {
    const PAGE: &str = r#"<!doctype html><title>Mail</title>
<style>div { width: 300px; height: 90px; display: flex; align-items: center; justify-content: center }</style>
<div role="group" aria-label="Toolbar"><button onclick="did.push('send')"><b>Send</b></button></div>
<div role="group" aria-label="Pages"><button onclick="did.push('next')">Next</button></div>
<script>window.did = [];</script>"#;
    let Some(s) = session(PAGE).await else { return };
    let (engine, _) = engine_for(&s.cdp);
    engine.observe().await.unwrap();
    let press = |label: &str| Batch {
        id: None,
        mode: ExecMode::Background,
        actions: vec![Action::Press {
            target: Target::label(label),
        }],
    };
    let r = engine.run_batch(press("Toolbar"), None, None).await;
    assert_eq!(r.status, BatchStatus::Denied { step: 0 }, "{:#?}", r.steps);
    assert!(r.steps[0].reason.contains("Send"), "{:#?}", r.steps);
    let r = engine.run_batch(press("Pages"), None, None).await;
    assert_eq!(r.status, BatchStatus::Completed, "{:#?}", r.steps);
    assert_eq!(s.page.evaluate("did.join(' ')").await.unwrap(), "next");
}

#[tokio::test(flavor = "multi_thread")]
async fn return_in_a_form_is_judged_as_its_button() {
    const PAGE: &str = "<title>Compose</title> \
        <form onsubmit=\"document.title='Sent'; return false\"> \
        <button type=button>Emoji</button> \
        <label>Subject <input id=subject></label> \
        <label>Text <textarea></textarea></label> \
        <button>Send message</button></form> \
        <form onsubmit=\"document.title='Found'; return false\"> \
        <label>Search <input></label><button>Go</button></form> \
        <label>Alone <input></label>";
    let Some(s) = session(PAGE).await else { return };
    let (engine, input) = engine_for(&s.cdp);
    let _watch = s.cdp.attach(engine.router().clone()).await.unwrap();
    let snap = &s.cdp.snapshot(&Default::default()).await.unwrap()[0];
    for (field, button) in [
        ("Subject", Some("Send message")),
        ("Search", Some("Go")),
        // Several lines: Return is a new one.
        ("Text", None),
        ("Alone", None),
    ] {
        let near = Some(find(snap, field, Role::TextField).handle);
        let b = s.cdp.default_button(near, None).await.unwrap();
        assert_eq!(b.map(|b| b.label).as_deref(), button, "{field}");
    }

    engine.observe().await.unwrap();
    let batch = |actions| Batch {
        id: None,
        mode: ExecMode::Background,
        actions,
    };
    // With the text's newline or with the key, sending asks first.
    let focus = Action::Focus {
        target: Target::label("Subject"),
    };
    for (step, actions) in [
        (0, vec![type_into("Subject", "Hi\n")]),
        (0, vec![key("Return", Some("Subject"))]),
        (1, vec![focus, key("Return", None)]),
    ] {
        let res = engine.run_batch(batch(actions), None, None).await;
        assert_eq!(res.status, BatchStatus::Denied { step }, "{:?}", res.steps);
        let reason = &res.steps[step].reason;
        assert!(reason.contains("Send message"), "{reason}");
    }
    let title = async || s.page.evaluate("document.title").await.unwrap();
    assert_eq!(title().await, "Compose");
    run(
        &engine,
        vec![type_into("Search", "cats\n"), title_has("Found")],
    )
    .await;
    assert!(input.posted().is_empty(), "{:?}", input.posted());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_background_double_click_and_right_click_reach_the_page() {
    const PAGE: &str = r#"<!doctype html><title>Files</title>
<button id="b" style="width:160px;height:40px">Report.pdf</button>
<script>
  window.got = [];
  for (const t of ['click', 'dblclick', 'contextmenu'])
    document.getElementById('b').addEventListener(t, (e) => { e.preventDefault(); got.push(t + e.button); });
</script>"#;
    let Some(s) = session(PAGE).await else { return };
    let scope = ObserveScope {
        visible_only: true,
        ..Default::default()
    };
    let snap = &s.cdp.snapshot(&scope).await.unwrap()[0];
    let file = find(snap, "Report.pdf", Role::Button).handle;
    s.cdp.perform(file, ElementOp::Open).await.unwrap();
    s.cdp.perform(file, ElementOp::ShowMenu).await.unwrap();
    assert_eq!(
        s.page.evaluate("got.join(' ')").await.unwrap(),
        "click0 click0 dblclick0 contextmenu2"
    );
}

/// Two tabs and a tab follower over the browser; the follower is the
/// engine's backend.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_tab_is_handed_over_once_its_page_has_loaded() {
    if find_chrome().is_none() {
        eprintln!("skipped: no Chrome installed");
        return;
    }
    let mut held = held_page("<!doctype html><title>Held</title><button>Held</button>").await;
    let chrome = HeadlessChrome::launch(&LaunchOptions::default()).expect("launch");
    let browser = Browser::connect(chrome.endpoint()).await.unwrap();
    let opening = tokio::spawn({
        let (browser, url) = (browser.clone(), held.url.clone());
        async move { browser.new_page(&url).await }
    });
    tokio::time::timeout(Duration::from_secs(30), held.asked.recv())
        .await
        .expect("the browser asked for the page");
    // The page cannot have loaded: its answer is still held back.
    assert!(
        !opening.is_finished(),
        "new_page returned before its page could load"
    );
    held.answer.send(true).unwrap();
    let page = tokio::time::timeout(Duration::from_secs(30), opening)
        .await
        .expect("new_page returned once the page loaded")
        .unwrap()
        .unwrap();
    assert_eq!(page.evaluate("document.title").await.unwrap(), "Held");
    assert_eq!(
        page.evaluate("document.readyState").await.unwrap(),
        "complete"
    );
    drop(chrome);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_tab_in_front_is_followed_and_handles_stay_with_their_tab() {
    use deskmage_cdp::tabs::BrowserTabs;
    use deskmage_core::snapshot::NativeHandle;
    if find_chrome().is_none() {
        eprintln!("skipped: no Chrome installed");
        return;
    }
    let chrome = HeadlessChrome::launch(&LaunchOptions::default()).expect("launch");
    let browser = Browser::connect(chrome.endpoint()).await.unwrap();
    assert_eq!(browser.pid().await.unwrap(), chrome.pid(), "the OS pid");
    let tab = |name: &str| {
        data_url(&format!(
            "<!doctype html><title>{name}</title><button onclick=\"window.clicks=(window.clicks||0)+1\">{name}</button>"
        ))
    };
    let a = browser.new_page(&tab("Alpha")).await.unwrap();
    let b = browser.new_page(&tab("Beta")).await.unwrap();
    // `to` in front of `from`, once both tabs have heard.
    let activate = |to: &Page, from: &Page| {
        let (browser, to, from) = (&browser, to.clone(), from.clone());
        async move {
            put_in_front(browser, &to).await;
            until_state(&to, true, true).await;
            until_state(&from, false, false).await;
        }
    };
    let app = AppContext {
        bundle_id: Some("com.google.Chrome".into()),
        name: "Google Chrome".into(),
        pid: Some(chrome.pid() as i32),
        window_title: None,
        url: None,
    };
    let tabs = Arc::new(BrowserTabs::new(
        browser.clone(),
        chrome.endpoint().clone(),
        app,
    ));
    let engine = Engine::new(EngineParts {
        primary: tabs.clone(),
        primary_source: ElementSource::Cdp,
        extra: Vec::new(),
        input: Arc::new(RecordingInput::default()),
        overlay: None,
        audio: None,
        capture: None,
        tools: None,
        grounder: None,
        decisions: None,
        gate: Arc::new(DenyAllGate),
        firewall: Firewall::default(),
        config: EngineConfig::default(),
    });
    tabs.attach(engine.router().clone());
    let buttons = |s: &deskmage_core::snapshot::Snapshot| -> Vec<String> {
        s.elements
            .iter()
            .filter(|e| e.role == Role::Button)
            .map(|e| e.label.clone())
            .collect()
    };

    activate(&a, &b).await;
    let seen = engine.observe().await.unwrap();
    assert_eq!(buttons(&seen), ["Alpha"]);
    assert_eq!(tabs.active_target().await.as_deref(), Some(a.target_id()));
    let alpha = seen
        .elements
        .iter()
        .find(|e| e.label == "Alpha")
        .unwrap()
        .token;

    // The user switches tabs. The next look follows, and the switch
    // voids the refs into the old tab at once.
    activate(&b, &a).await;
    let t = Instant::now();
    let in_front = tabs.snapshot(&ObserveScope::default()).await.unwrap();
    let took = t.elapsed();
    assert_eq!(in_front[0].app.window_title.as_deref(), Some("Beta"));
    assert!(
        engine.registry().lock().unwrap().resolve(alpha).is_err(),
        "a ref into the old tab is void"
    );
    let seen = engine.observe().await.unwrap();
    assert_eq!(buttons(&seen), ["Beta"]);
    eprintln!("tab switch noticed and the new tab snapshotted in {took:?}");

    // A handle names its tab: reading and pressing an element of the tab
    // the user left reach that tab, not the one in front.
    activate(&a, &b).await;
    let alpha_part = tabs.snapshot(&ObserveScope::default()).await.unwrap();
    let alpha_handle: NativeHandle = alpha_part[0]
        .elements
        .iter()
        .find(|e| e.role == Role::Button && e.label == "Alpha")
        .unwrap()
        .handle;
    activate(&b, &a).await;
    tabs.snapshot(&ObserveScope::default()).await.unwrap();
    let live = tabs.read_live(alpha_handle).await.unwrap();
    assert_eq!(live.label, "Alpha");
    tabs.perform(alpha_handle, ElementOp::Press).await.unwrap();
    assert_eq!(a.evaluate("window.clicks || 0").await.unwrap(), 1);
    assert_eq!(b.evaluate("window.clicks || 0").await.unwrap(), 0);

    // Keys too: at a handle, its tab; wherever focus is, the tab in front.
    // A key into the tab behind leaves the one in front its focus.
    let listen = "window.keys = []; addEventListener('keydown', e => keys.push(e.key))";
    a.evaluate(listen).await.unwrap();
    b.evaluate(listen).await.unwrap();
    tabs.press_key(Some(alpha_handle), "Escape".parse().unwrap())
        .await
        .unwrap();
    assert_eq!(b.evaluate("document.hasFocus()").await.unwrap(), true);
    tabs.press_key(None, "x".parse().unwrap()).await.unwrap();
    assert_eq!(
        a.evaluate("keys").await.unwrap(),
        serde_json::json!(["Escape"])
    );
    assert_eq!(b.evaluate("keys").await.unwrap(), serde_json::json!(["x"]));

    // Not its pid: not its business.
    let other = ObserveScope {
        pid: Some(1),
        ..Default::default()
    };
    assert!(matches!(
        tabs.snapshot(&other).await,
        Err(PlatformError::NotFound(_))
    ));
    drop(chrome);
}

/// Keys a page takes, and a web editor that keeps Back's key for itself.
const KEYS: &str = r#"<title>Keys</title>
<form onsubmit="event.preventDefault(); log.push('submit:' + q.value); document.title = 'Searched ' + q.value;">
  <label for="q">Search</label> <input id="q">
</form>
<label for="notes">Notes</label> <textarea id="notes"></textarea>
<script>
  window.log = [];
  addEventListener('keydown', e => log.push(e.key + ':' + e.isTrusted), true);
  notes.addEventListener('keydown', e => {
    if ((e.code === 'BracketLeft' && e.metaKey) || (e.code === 'ArrowLeft' && e.altKey)) {
      e.preventDefault();
      log.push('outdent');
    }
  });
</script>"#;

/// Marks a reload in its title.
const START: &str = "<title>Start</title><script>\
    if (performance.getEntriesByType('navigation')[0].type === 'reload') \
    document.title = 'Start reloaded';</script>";

const MAC: bool = cfg!(target_os = "macos");

fn key(combo: &str, target: Option<&str>) -> Action {
    Action::Key {
        combo: combo.parse().unwrap(),
        target: target.map(Target::label),
    }
}

fn type_into(label: &str, text: &str) -> Action {
    Action::Type {
        text: text.into(),
        clear_first: false,
        target: Some(Target::label(label)),
    }
}

fn title_has(s: &str) -> Action {
    Action::Expect {
        any: Vec::new(),
        all: vec![Condition::TitleContains(s.into())],
        timeout_ms: 3_000,
    }
}

async fn run(engine: &Engine, actions: Vec<Action>) {
    engine.observe().await.unwrap();
    let r = engine
        .run_batch(
            Batch {
                id: None,
                mode: ExecMode::Background,
                actions,
            },
            None,
            None,
        )
        .await;
    assert_eq!(r.status, BatchStatus::Completed, "{:#?}", r.steps);
}

#[tokio::test(flavor = "multi_thread")]
async fn keys_reach_headless_and_background_tabs_without_os_input() {
    let Some(s) = session(START).await else {
        return;
    };
    let (engine, input) = engine_for(&s.cdp);
    let _watch = s.cdp.attach(engine.router().clone()).await.unwrap();
    s.cdp.navigate(&data_url(KEYS)).await.unwrap();
    // Keys for wherever focus is go to this page only while it has focus.
    until_state(&s.page, true, true).await;
    let back = if MAC { "cmd+[" } else { "alt+left" };
    let (select_all, reload) = if MAC {
        ("cmd+a", "cmd+r")
    } else {
        ("ctrl+a", "ctrl+r")
    };

    // A newline in the text submits a form, and is one in a textarea; the
    // editor keeps Back's key, so the tab stays.
    let t = Instant::now();
    run(
        &engine,
        vec![
            type_into("Search", "deskmage\n"),
            title_has("Searched deskmage"),
            type_into("Notes", "one\ntwo"),
            key(back, Some("Notes")),
        ],
    )
    .await;
    let ms = t.elapsed().as_secs_f64() * 1e3;
    let state = s
        .page
        .evaluate("[notes.value, document.title, log]")
        .await
        .unwrap();
    assert_eq!(state[0], "one\ntwo");
    assert_eq!(state[1], "Searched deskmage");
    for want in ["Enter:true", "submit:deskmage", "outdent"] {
        assert!(
            state[2].as_array().unwrap().iter().any(|v| v == want),
            "{want} missing from {}",
            state[2]
        );
    }

    // Select all and delete, the second wherever focus is.
    run(
        &engine,
        vec![key(select_all, Some("Notes")), key("Delete", None)],
    )
    .await;
    assert_eq!(s.page.evaluate("notes.value").await.unwrap(), "");

    // A key that nobody takes does nothing. (On a Mac it went on to the
    // browser's menu as another key, and "About Google Chrome" opened.)
    let browser = Browser::connect(s.chrome.endpoint()).await.unwrap();
    let tabs = browser.pages().await.unwrap().len();
    let nobodys = ["Escape", "Up", "Left", "Home", "F5"].map(|k| key(k, Some("Notes")));
    run(&engine, nobodys[..if MAC { 5 } else { 4 }].to_vec()).await;
    s.page.evaluate("1").await.unwrap();
    assert_eq!(browser.pages().await.unwrap().len(), tabs);

    // Left to the browser, Back goes back, and Reload reloads.
    s.page
        .evaluate("document.activeElement.blur()")
        .await
        .unwrap();
    run(&engine, vec![key(back, None), title_has("Start")]).await;
    run(
        &engine,
        vec![key(reload, None), title_has("Start reloaded")],
    )
    .await;
    assert!(input.posted().is_empty(), "{:?}", input.posted());
    println!("type, submit, newline and keep-Back through DevTools: {ms:.1} ms");

    // Another tab in front: keys aimed at this one still reach it, and only
    // keys for wherever focus is fall back to OS input (recorded, never
    // posted here).
    s.cdp.navigate(&data_url(KEYS)).await.unwrap();
    let front = browser.new_page("about:blank").await.unwrap();
    put_in_front(&browser, &front).await;
    until_state(&s.page, false, false).await;
    run(&engine, vec![key("Escape", None)]).await;
    let escape = input.posted().len();
    assert_eq!(escape, 2, "Escape down and up: {:?}", input.posted());
    run(
        &engine,
        vec![
            type_into("Search", "behind\n"),
            title_has("Searched behind"),
        ],
    )
    .await;
    assert_eq!(input.posted().len(), escape, "{:?}", input.posted());
    assert_eq!(
        s.page.evaluate("document.visibilityState").await.unwrap(),
        "hidden"
    );

    // The browser's own shortcuts never reach a page: OS input it is.
    run(
        &engine,
        vec![key(if MAC { "cmd+t" } else { "ctrl+t" }, None)],
    )
    .await;
    assert_eq!(input.posted().len(), escape + 4, "{:?}", input.posted());
    drop(front);
}
