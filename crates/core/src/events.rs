//! UI event bus and the router that turns platform notifications into token
//! invalidations and runner wake-ups.
//!
//! Every platform backend (macOS AX observers, ScreenCaptureKit frames, CDP
//! events, the simulator) pushes into an [`EventRouter`]. The router first
//! applies the invalidation rules to the [`SnapshotRegistry`] *synchronously*
//! and only then publishes on the [`EventBus`], so by the time the runner
//! observes an event, stale tokens are already rejected.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;
use tokio::time::Instant;

use crate::frame::{FramePipeline, FrameSummary, LumaView};
use crate::snapshot::{ElementSource, InvalidationCause, InvalidationScope, SnapshotRegistry};

/// Accessibility notifications we subscribe to.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AxNotification {
    ValueChanged,
    TitleChanged,
    FocusedElementChanged,
    FocusedWindowChanged,
    MainWindowChanged,
    WindowCreated,
    WindowMoved,
    WindowResized,
    WindowMiniaturized,
    ElementDestroyed,
    Created,
    LayoutChanged,
    Moved,
    Resized,
    SelectedChildrenChanged,
    SelectedTextChanged,
    SelectedRowsChanged,
    RowCountChanged,
    MenuOpened,
    MenuClosed,
    ApplicationActivated,
    ApplicationDeactivated,
    ApplicationHidden,
    ApplicationShown,
    /// A button or a link was pressed. What that changes comes as events of
    /// its own.
    Pressed,
    Other(String),
}

impl AxNotification {
    /// Map an `AX…` notification name.
    pub fn from_ax_name(name: &str) -> Self {
        match name {
            "AXValueChanged" => Self::ValueChanged,
            "AXTitleChanged" => Self::TitleChanged,
            "AXFocusedUIElementChanged" => Self::FocusedElementChanged,
            "AXFocusedWindowChanged" => Self::FocusedWindowChanged,
            "AXMainWindowChanged" => Self::MainWindowChanged,
            "AXWindowCreated" => Self::WindowCreated,
            "AXWindowMoved" => Self::WindowMoved,
            "AXWindowResized" => Self::WindowResized,
            "AXWindowMiniaturized" => Self::WindowMiniaturized,
            "AXUIElementDestroyed" => Self::ElementDestroyed,
            "AXCreated" => Self::Created,
            "AXLayoutChanged" => Self::LayoutChanged,
            "AXMoved" => Self::Moved,
            "AXResized" => Self::Resized,
            "AXSelectedChildrenChanged" => Self::SelectedChildrenChanged,
            "AXSelectedTextChanged" => Self::SelectedTextChanged,
            "AXSelectedRowsChanged" => Self::SelectedRowsChanged,
            "AXRowCountChanged" => Self::RowCountChanged,
            "AXMenuOpened" => Self::MenuOpened,
            "AXMenuClosed" => Self::MenuClosed,
            "AXApplicationActivated" => Self::ApplicationActivated,
            "AXApplicationDeactivated" => Self::ApplicationDeactivated,
            "AXApplicationHidden" => Self::ApplicationHidden,
            "AXApplicationShown" => Self::ApplicationShown,
            other => Self::Other(other.to_string()),
        }
    }

    /// Which tokens a notification invalidates. Value/selection/focus changes
    /// leave geometry intact (the runner's live re-validation still checks
    /// role, label and frame before acting); anything structural or unknown
    /// invalidates everything from that source.
    pub fn invalidation(
        &self,
        source: ElementSource,
        identity: Option<u64>,
    ) -> Option<InvalidationScope> {
        use AxNotification::*;
        match self {
            ValueChanged
            | SelectedTextChanged
            | SelectedChildrenChanged
            | SelectedRowsChanged
            | FocusedElementChanged
            | Pressed => None,
            TitleChanged => identity.map(|identity| InvalidationScope::Identity {
                source,
                identity,
                subtree: false,
            }),
            Moved | Resized | ElementDestroyed => Some(match identity {
                Some(identity) => InvalidationScope::Identity {
                    source,
                    identity,
                    subtree: true,
                },
                None => InvalidationScope::Source(source),
            }),
            _ => Some(InvalidationScope::Source(source)),
        }
    }

    /// Whether it says that a window, a menu or an app came, went, moved or
    /// was gone to, and not only that something in a window is other now.
    fn is_about_windows(&self) -> bool {
        use AxNotification::*;
        matches!(
            self,
            FocusedWindowChanged
                | MainWindowChanged
                | WindowCreated
                | WindowMoved
                | WindowResized
                | WindowMiniaturized
                | MenuOpened
                | MenuClosed
                | ApplicationActivated
                | ApplicationDeactivated
                | ApplicationHidden
                | ApplicationShown
        )
    }
}

/// What happened.
#[derive(Clone, Debug)]
pub enum UiEventKind {
    Ax {
        source: ElementSource,
        notification: AxNotification,
        identity: Option<u64>,
        pid: Option<i32>,
    },
    Frame(FrameSummary),
    Cdp {
        method: String,
    },
}

impl UiEventKind {
    /// Whether it says that something came or moved, and not only that it
    /// went, or that something has another value now.
    pub fn brings(&self) -> bool {
        use AxNotification::*;
        match self {
            Self::Ax {
                source,
                notification: n,
                identity,
                ..
            } => {
                !matches!(n, TitleChanged | ElementDestroyed | MenuClosed)
                    && n.invalidation(*source, *identity).is_some()
            }
            Self::Cdp { .. } => true,
            Self::Frame(_) => false,
        }
    }
}

#[derive(Clone, Debug)]
pub struct UiEvent {
    /// Strictly increasing per bus.
    pub seq: u64,
    pub at: Instant,
    pub kind: UiEventKind,
}

/// Broadcast bus with globally ordered sequence numbers.
#[derive(Clone, Debug)]
pub struct EventBus {
    tx: broadcast::Sender<UiEvent>,
    seq: Arc<AtomicU64>,
    /// Sequence of the latest AX or CDP event (0 = none yet).
    last_semantic: Arc<AtomicU64>,
    /// The latest event that [brings](UiEventKind::brings) something. Never
    /// held while one is sent: a waker may read it from inside a send.
    last_brought: Arc<Mutex<Option<(u64, Instant)>>>,
    order: Arc<Mutex<()>>,
}

impl EventBus {
    pub fn new(capacity: usize) -> Self {
        let (tx, _) = broadcast::channel(capacity.max(16));
        Self {
            tx,
            seq: Arc::new(AtomicU64::new(0)),
            last_semantic: Arc::new(AtomicU64::new(0)),
            last_brought: Arc::default(),
            order: Arc::new(Mutex::new(())),
        }
    }

    /// Publish; returns the event's sequence number. Sequence assignment and
    /// send happen under one lock so subscribers see seqs in order.
    pub fn publish(&self, kind: UiEventKind) -> u64 {
        let _g = self.order.lock().unwrap_or_else(|e| e.into_inner());
        let seq = self.seq.fetch_add(1, Ordering::SeqCst) + 1;
        // The semantic cursor counts an event before anyone can see it: a
        // waiter woken by the event, reading the cursor, must not find it
        // short of the event and go back to sleep with nothing left to wake
        // it.
        if matches!(kind, UiEventKind::Ax { .. } | UiEventKind::Cdp { .. }) {
            self.last_semantic.fetch_max(seq, Ordering::SeqCst);
        }
        let at = Instant::now();
        if kind.brings() {
            *self.last_brought.lock().unwrap_or_else(|e| e.into_inner()) = Some((seq, at));
        }
        let _ = self.tx.send(UiEvent { seq, at, kind });
        seq
    }

    pub fn subscribe(&self) -> broadcast::Receiver<UiEvent> {
        self.tx.subscribe()
    }

    /// Sequence number of the most recently published event.
    pub fn last_seq(&self) -> u64 {
        let _g = self.order.lock().unwrap_or_else(|e| e.into_inner());
        self.seq.load(Ordering::SeqCst)
    }

    /// Sequence number of the latest accessibility or DOM event (0: none
    /// yet). An event is counted before it is sent, so whoever receives
    /// one finds it counted. Lock-free: a waker may read it from inside a
    /// send.
    pub fn last_semantic_seq(&self) -> u64 {
        self.last_semantic.load(Ordering::SeqCst)
    }

    /// The latest event that [brings](UiEventKind::brings) something: its
    /// sequence number, and when it was.
    pub fn last_brought(&self) -> Option<(u64, Instant)> {
        *self.last_brought.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Not a DevTools event: a page backend that follows the browser's
/// active tab reports a switch to another tab with it. Like a navigation,
/// it voids every CDP token.
pub const ACTIVE_PAGE_CHANGED: &str = "Deskmage.activePageChanged";

/// Entry point for all platform events.
#[derive(Debug)]
pub struct EventRouter {
    registry: Arc<Mutex<SnapshotRegistry>>,
    bus: EventBus,
    frames: Mutex<FramePipeline>,
    agent_active: AtomicBool,
    frames_seen: AtomicU64,
    /// The app whose text is deskmage's own output, if any.
    prints_in: Mutex<Option<i32>>,
}

impl EventRouter {
    pub fn new(registry: Arc<Mutex<SnapshotRegistry>>, pipeline: FramePipeline) -> Arc<Self> {
        Arc::new(Self {
            registry,
            bus: EventBus::new(4096),
            frames: Mutex::new(pipeline),
            agent_active: AtomicBool::new(false),
            frames_seen: AtomicU64::new(0),
            prints_in: Mutex::new(None),
        })
    }

    /// deskmage writes what it does in a window of `pid`, a terminal. What
    /// changes in there is then no change on the screen: it voids nothing,
    /// and nothing that waits for a change hears of it.
    pub fn set_prints_in(&self, pid: Option<i32>) {
        *self.prints_in.lock().unwrap_or_else(|e| e.into_inner()) = pid;
    }

    pub fn bus(&self) -> &EventBus {
        &self.bus
    }

    pub fn registry(&self) -> &Arc<Mutex<SnapshotRegistry>> {
        &self.registry
    }

    /// While true, busy-region learning is frozen so the agent's own visual
    /// effects are never classified as background animation.
    pub fn set_agent_active(&self, active: bool) {
        self.agent_active.store(active, Ordering::SeqCst);
    }

    pub fn agent_active(&self) -> bool {
        self.agent_active.load(Ordering::SeqCst)
    }

    /// Sequence number of the latest accessibility/DOM notification. Lets
    /// waiters detect changes even if their broadcast receiver lagged.
    pub fn last_semantic_seq(&self) -> u64 {
        self.bus.last_semantic_seq()
    }

    /// Frames processed so far (0 means no capture stream is running).
    pub fn frames_seen(&self) -> u64 {
        self.frames_seen.load(Ordering::SeqCst)
    }

    pub fn ax_notification(
        &self,
        source: ElementSource,
        notification: AxNotification,
        identity: Option<u64>,
        pid: Option<i32>,
    ) -> u64 {
        let own = *self.prints_in.lock().unwrap_or_else(|e| e.into_inner());
        if own.is_some() && own == pid && !notification.is_about_windows() {
            return self.bus.last_seq();
        }
        if let Some(scope) = notification.invalidation(source, identity) {
            self.registry
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .invalidate(scope, InvalidationCause::Ax(notification.clone()));
        }
        self.bus.publish(UiEventKind::Ax {
            source,
            notification,
            identity,
            pid,
        })
    }

    /// Chromium DevTools events: structural DOM changes and navigations
    /// invalidate every CDP-sourced token.
    pub fn cdp_event(&self, method: &str) -> u64 {
        let cause = match method {
            "Page.frameNavigated"
            | "Page.navigatedWithinDocument"
            | "DOM.documentUpdated"
            | ACTIVE_PAGE_CHANGED => Some(InvalidationCause::CdpNavigated),
            "DOM.childNodeInserted" | "DOM.childNodeRemoved" | "DOM.setChildNodes" => {
                Some(InvalidationCause::CdpDocumentUpdated)
            }
            _ => None,
        };
        if let Some(cause) = cause {
            self.registry
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .invalidate(InvalidationScope::Source(ElementSource::Cdp), cause);
        }
        self.bus.publish(UiEventKind::Cdp {
            method: method.to_string(),
        })
    }

    /// Run one luma frame through the pipeline and publish its summary.
    pub fn frame(&self, view: &LumaView<'_>) -> FrameSummary {
        let summary = self
            .frames
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .process(view, self.agent_active());
        self.frames_seen.fetch_add(1, Ordering::SeqCst);
        self.bus.publish(UiEventKind::Frame(summary.clone()));
        summary
    }

    /// The regions currently suppressed as busy (animations, video), in
    /// global points.
    pub fn busy_rects(&self) -> Vec<crate::geometry::Rect> {
        self.frames
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .busy_rects()
    }

    /// The capture layer reports a frame identical to the previous one: a
    /// quiet frame, without pixels. Ignored (`None`) before the first
    /// real frame.
    pub fn unchanged_frame(&self, seq: u64) -> Option<FrameSummary> {
        let summary = self
            .frames
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .process_unchanged(seq, self.agent_active())?;
        self.frames_seen.fetch_add(1, Ordering::SeqCst);
        self.bus.publish(UiEventKind::Frame(summary.clone()));
        Some(summary)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::Rect;
    use crate::snapshot::{AppContext, NativeHandle, RawElement, RawSnapshot, Role, TokenError};
    use crate::token::ElementToken;

    fn registry_with_button() -> Arc<Mutex<SnapshotRegistry>> {
        let mut reg = SnapshotRegistry::new();
        reg.install(vec![RawSnapshot {
            source: ElementSource::Ax,
            app: AppContext::default(),
            elements: vec![RawElement {
                handle: NativeHandle(1),
                identity: 77,
                role: Role::Button,
                label: "OK".into(),
                value: None,
                frame: Rect::new(0.0, 0.0, 10.0, 10.0),
                enabled: true,
                focused: false,
                selected: false,
                secure: false,
                parent: None,
            }],
        }])
        .unwrap();
        Arc::new(Mutex::new(reg))
    }

    #[tokio::test]
    async fn router_invalidates_before_publishing() {
        let reg = registry_with_button();
        let router = EventRouter::new(reg.clone(), FramePipeline::default());
        let mut rx = router.bus().subscribe();
        let tok = ElementToken::new(1, 0);

        router.ax_notification(
            ElementSource::Ax,
            AxNotification::ValueChanged,
            Some(77),
            None,
        );
        assert!(
            reg.lock().unwrap().resolve(tok).is_ok(),
            "value changes keep geometry"
        );
        let e = rx.recv().await.unwrap();
        assert_eq!(e.seq, 1);

        router.ax_notification(ElementSource::Ax, AxNotification::Moved, Some(77), None);
        // Already invalid when the event is observable.
        let e = rx.recv().await.unwrap();
        assert_eq!(e.seq, 2);
        assert!(matches!(
            reg.lock().unwrap().resolve(tok),
            Err(TokenError::Invalidated { .. })
        ));
    }

    /// Reads the router's semantic cursor the moment an event wakes it. The
    /// broadcast wakes a parked receiver from inside the send, so this sees
    /// what a waiter woken on another thread can see before the publisher
    /// goes on.
    struct CursorAtWake {
        router: Arc<EventRouter>,
        seen: AtomicU64,
    }

    impl std::task::Wake for CursorAtWake {
        fn wake(self: Arc<Self>) {
            self.wake_by_ref();
        }

        fn wake_by_ref(self: &Arc<Self>) {
            self.seen
                .store(self.router.last_semantic_seq(), Ordering::SeqCst);
        }
    }

    /// `publish`'s event, and the cursor a receiver parked on the bus read
    /// when the event woke it.
    fn cursor_when_woken(router: &Arc<EventRouter>, publish: impl FnOnce() -> u64) -> (u64, u64) {
        use std::task::{Context, Poll, Waker};
        let mut rx = router.bus().subscribe();
        let probe = Arc::new(CursorAtWake {
            router: router.clone(),
            seen: AtomicU64::new(0),
        });
        let waker = Waker::from(probe.clone());
        let mut cx = Context::from_waker(&waker);
        let mut recv = std::pin::pin!(rx.recv());
        assert!(recv.as_mut().poll(&mut cx).is_pending(), "nothing sent yet");
        let seq = publish();
        match recv.as_mut().poll(&mut cx) {
            Poll::Ready(Ok(e)) => assert_eq!(e.seq, seq),
            other => panic!("the event did not arrive: {other:?}"),
        }
        (seq, probe.seen.load(Ordering::SeqCst))
    }

    /// A waiter woken by an AX or DOM event finds it counted. One that
    /// found the cursor short of it would go back to sleep, and with no
    /// later event to wake it (no capture running, a one-notification
    /// reaction), sleep out its whole timeout.
    #[test]
    fn a_semantic_event_is_counted_before_it_wakes_a_waiter() {
        let router = EventRouter::new(registry_with_button(), FramePipeline::default());
        let (seq, seen) = cursor_when_woken(&router, || {
            router.ax_notification(
                ElementSource::Ax,
                AxNotification::ValueChanged,
                Some(77),
                None,
            )
        });
        assert_eq!(seen, seq, "an AX notification");
        let (seq, seen) = cursor_when_woken(&router, || router.cdp_event("DOM.documentUpdated"));
        assert_eq!(seen, seq, "a DevTools event");

        // A frame is no semantic event: it leaves the cursor where it was.
        let px = vec![0u8; 64 * 64];
        router.frame(&LumaView {
            width: 64,
            height: 64,
            stride: 64,
            data: &px,
            seq: 1,
            region: Rect::new(0.0, 0.0, 64.0, 64.0),
            hints: None,
        });
        assert_eq!(router.last_semantic_seq(), seq);
        assert_eq!(router.bus().last_seq(), seq + 1);
    }

    #[tokio::test]
    async fn unknown_notifications_invalidate_conservatively() {
        let reg = registry_with_button();
        let router = EventRouter::new(reg.clone(), FramePipeline::default());
        router.ax_notification(
            ElementSource::Ax,
            AxNotification::from_ax_name("AXSomethingNew"),
            None,
            None,
        );
        assert!(
            reg.lock()
                .unwrap()
                .resolve(ElementToken::new(1, 0))
                .is_err()
        );
    }

    #[tokio::test]
    async fn cdp_navigation_invalidates_only_cdp_tokens() {
        let reg = registry_with_button();
        let router = EventRouter::new(reg.clone(), FramePipeline::default());
        router.cdp_event("Page.frameNavigated");
        assert!(
            reg.lock().unwrap().resolve(ElementToken::new(1, 0)).is_ok(),
            "AX token unaffected"
        );
    }

    #[test]
    fn bus_sequences_are_strictly_increasing_across_threads() {
        let bus = EventBus::new(100_000);
        let mut rx = bus.subscribe();
        let threads: Vec<_> = (0..4)
            .map(|_| {
                let b = bus.clone();
                std::thread::spawn(move || {
                    for _ in 0..500 {
                        b.publish(UiEventKind::Cdp { method: "x".into() });
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        let mut last = 0;
        while let Ok(e) = rx.try_recv() {
            assert!(e.seq > last);
            last = e.seq;
        }
        assert_eq!(last, 2000);
    }
}
