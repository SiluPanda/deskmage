//! Red-tier confirmation gate.
//!
//! When the firewall returns Red, the runner pauses and asks a
//! [`ConfirmationGate`] — implemented only by **human-facing** surfaces (the
//! overlay review card clicked with a physical mouse, or a TTY prompt read
//! from `/dev/tty`). There is deliberately no protocol message or MCP tool
//! that produces an approval: a model cannot approve its own Red actions.
//!
//! An approval is bound to the exact request: its id and a [`Fingerprint`]
//! of the canonical action, the live target identity *and geometry*, the
//! app/page context, and the [`Scene`] the step lands in (the app in front,
//! the focused field, the drop target, a terminal's line). After approval
//! the runner reads all of it again; if anything changed (the element
//! moved, its label changed, a different page loaded, another app came
//! forward, the terminal's line changed) the fingerprint no longer matches
//! and the action is not executed.

use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;

use crate::action::Action;
use crate::firewall::{TerminalLine, Verdict};
use crate::geometry::Rect;
use crate::snapshot::{AppContext, ElementSource};

/// Live identity of the element an action lands on.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TargetIdentity {
    pub source: ElementSource,
    pub identity: u64,
    pub role: String,
    pub label: String,
    /// Frame rounded to whole points.
    pub frame: [i64; 4],
}

impl TargetIdentity {
    pub fn new(
        source: ElementSource,
        identity: u64,
        role: &str,
        label: &str,
        frame: &Rect,
    ) -> Self {
        Self {
            source,
            identity,
            role: role.to_string(),
            label: label.to_string(),
            frame: [
                frame.x.round() as i64,
                frame.y.round() as i64,
                frame.w.round() as i64,
                frame.h.round() as i64,
            ],
        }
    }
}

/// Where a step lands besides its target, as the firewall judged it. Each
/// part is set only when the step depends on it.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Scene {
    /// The app in front (pid, bundle id, page): keys and text without a
    /// target, a navigation, and Drive-mode input go there.
    pub front: Option<(Option<i32>, Option<String>, Option<String>)>,
    /// Keys and text without a target: the element that has focus.
    pub focused: Option<TargetIdentity>,
    /// A drag: the element it drops on.
    pub drop: Option<TargetIdentity>,
    /// A terminal: the line a Return runs.
    pub terminal: Option<TerminalLine>,
    /// Return: the window's default button, which it presses.
    pub button: Option<TargetIdentity>,
    /// What is beside the target and tells it from the others of its name: each
    /// row of a list may have a “Delete”. Or the heading over the only one.
    pub beside: Vec<String>,
}

impl Scene {
    pub fn app(app: &AppContext) -> (Option<i32>, Option<String>, Option<String>) {
        (app.pid, app.bundle_id.clone(), app.url.clone())
    }
}

/// Canonical bytes of what the human is asked to approve.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Fingerprint(Vec<u8>);

impl Fingerprint {
    pub fn of(
        action: &Action,
        target: Option<&TargetIdentity>,
        app: &AppContext,
        scene: &Scene,
    ) -> Self {
        // serde_json's default map is ordered, so this encoding is canonical.
        let v = serde_json::json!({
            "action": action,
            "target": target,
            "bundle": app.bundle_id,
            "pid": app.pid,
            "url": app.url,
            "scene": scene,
        });
        Self(serde_json::to_vec(&v).expect("serializing plain data cannot fail"))
    }
}

#[derive(Clone, Debug)]
pub struct ConfirmationRequest {
    pub id: u64,
    pub batch_id: String,
    pub step: usize,
    pub action: Action,
    /// One-line human description ("Press “Send” in Mail").
    pub summary: String,
    pub verdict: Verdict,
    pub target_rect: Option<Rect>,
    pub app: AppContext,
    pub fingerprint: Fingerprint,
}

/// Proof that a human approved one specific request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovalProof {
    request_id: u64,
    fingerprint: Fingerprint,
}

impl ApprovalProof {
    /// Built by a human-facing surface from the request it displayed.
    pub fn for_request(req: &ConfirmationRequest) -> Self {
        Self {
            request_id: req.id,
            fingerprint: req.fingerprint.clone(),
        }
    }

    pub fn matches(&self, req: &ConfirmationRequest) -> bool {
        self.request_id == req.id && self.fingerprint == req.fingerprint
    }

    pub fn matches_fingerprint(&self, fp: &Fingerprint) -> bool {
        &self.fingerprint == fp
    }

    /// Adversarial-test helper: a proof for an arbitrary id/fingerprint.
    #[cfg(any(test, feature = "testkit"))]
    pub fn forged(request_id: u64, fingerprint: Fingerprint) -> Self {
        Self {
            request_id,
            fingerprint,
        }
    }
}

#[derive(Clone, Debug)]
pub enum HumanDecision {
    Approve(ApprovalProof),
    Deny,
}

/// A human-facing confirmation surface.
pub trait ConfirmationGate: Send + Sync {
    /// Present `req`; the receiver resolves when the human decides. Dropping
    /// the sender counts as a denial.
    fn request(&self, req: ConfirmationRequest) -> oneshot::Receiver<HumanDecision>;

    /// The request is no longer pending (aborted, timed out).
    fn dismiss(&self, _request_id: u64) {}
}

/// Default for headless / agent-driven sessions: every Red action is denied.
#[derive(Clone, Copy, Debug, Default)]
pub struct DenyAllGate;

impl ConfirmationGate for DenyAllGate {
    fn request(&self, _req: ConfirmationRequest) -> oneshot::Receiver<HumanDecision> {
        let (tx, rx) = oneshot::channel();
        let _ = tx.send(HumanDecision::Deny);
        rx
    }
}

/// The overlay's review card as the gate: the engine shows the card, and the
/// overlay reports which button a *physical* click chose
/// ([`PlatformOverlay::on_review`] only ever reports untagged clicks). A
/// decision resolves only the request it names; decisions for requests that
/// are no longer pending (dismissed, timed out, unknown) are dropped.
type Pending = std::sync::Arc<
    std::sync::Mutex<
        std::collections::HashMap<u64, (oneshot::Sender<HumanDecision>, ApprovalProof)>,
    >,
>;

pub struct OverlayGate {
    pending: Pending,
}

impl std::fmt::Debug for OverlayGate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let n = self.pending.lock().map(|p| p.len()).unwrap_or(0);
        f.debug_struct("OverlayGate").field("pending", &n).finish()
    }
}

impl OverlayGate {
    /// Subscribe to `overlay`'s review decisions.
    pub fn new(
        overlay: &dyn crate::platform::PlatformOverlay,
    ) -> crate::platform::PlatformResult<Self> {
        let pending: Pending = Default::default();
        let resolve = pending.clone();
        overlay.on_review(Box::new(move |d| {
            let (id, approve) = match d {
                crate::platform::ReviewDecision::Continue(id) => (id, true),
                crate::platform::ReviewDecision::Cancel(id) => (id, false),
            };
            let entry = resolve
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&id);
            if let Some((tx, proof)) = entry {
                let _ = tx.send(if approve {
                    HumanDecision::Approve(proof)
                } else {
                    HumanDecision::Deny
                });
            }
        }))?;
        Ok(Self { pending })
    }
}

impl ConfirmationGate for OverlayGate {
    fn request(&self, req: ConfirmationRequest) -> oneshot::Receiver<HumanDecision> {
        let (tx, rx) = oneshot::channel();
        let proof = ApprovalProof::for_request(&req);
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(req.id, (tx, proof));
        rx
    }

    fn dismiss(&self, request_id: u64) {
        // Dropping the sender resolves the receiver as a denial.
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&request_id);
    }
}

/// Scripted decisions for tests and the offline benchmark. Never wire this
/// to a model-controlled channel.
#[cfg(any(test, feature = "testkit"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scripted {
    Approve,
    Deny,
    /// Approve with a proof for a different request id.
    ApproveWrongRequest,
    /// Approve with a proof whose fingerprint does not match.
    ApproveWrongFingerprint,
    /// Never answer.
    Hang,
}

#[cfg(any(test, feature = "testkit"))]
use std::{collections::VecDeque, sync::Mutex};

#[cfg(any(test, feature = "testkit"))]
#[derive(Debug, Default)]
pub struct ScriptedGate {
    script: Mutex<VecDeque<Scripted>>,
    seen: Mutex<Vec<ConfirmationRequest>>,
    hanging: Mutex<Vec<oneshot::Sender<HumanDecision>>>,
}

#[cfg(any(test, feature = "testkit"))]
impl ScriptedGate {
    pub fn new(script: impl IntoIterator<Item = Scripted>) -> Self {
        Self {
            script: Mutex::new(script.into_iter().collect()),
            ..Default::default()
        }
    }

    pub fn requests(&self) -> Vec<ConfirmationRequest> {
        self.seen.lock().unwrap().clone()
    }
}

#[cfg(any(test, feature = "testkit"))]
impl ConfirmationGate for ScriptedGate {
    fn request(&self, req: ConfirmationRequest) -> oneshot::Receiver<HumanDecision> {
        let (tx, rx) = oneshot::channel();
        let step = self
            .script
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Scripted::Deny);
        let decision = match step {
            Scripted::Approve => Some(HumanDecision::Approve(ApprovalProof::for_request(&req))),
            Scripted::Deny => Some(HumanDecision::Deny),
            Scripted::ApproveWrongRequest => Some(HumanDecision::Approve(ApprovalProof::forged(
                req.id + 1,
                req.fingerprint.clone(),
            ))),
            Scripted::ApproveWrongFingerprint => Some(HumanDecision::Approve(
                ApprovalProof::forged(req.id, Fingerprint(b"other".to_vec())),
            )),
            Scripted::Hang => None,
        };
        self.seen.lock().unwrap().push(req);
        match decision {
            Some(d) => {
                let _ = tx.send(d);
            }
            None => self.hanging.lock().unwrap().push(tx),
        }
        rx
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::action::Target;

    fn req(id: u64, action: Action, frame: Rect) -> ConfirmationRequest {
        let app = AppContext {
            bundle_id: Some("com.apple.mail".into()),
            ..Default::default()
        };
        let t = TargetIdentity::new(ElementSource::Ax, 9, "button", "Send", &frame);
        ConfirmationRequest {
            id,
            batch_id: "b".into(),
            step: 0,
            fingerprint: Fingerprint::of(&action, Some(&t), &app, &Scene::default()),
            action,
            summary: String::new(),
            verdict: Verdict::default(),
            target_rect: Some(frame),
            app,
        }
    }

    #[test]
    fn proofs_bind_to_request_and_content() {
        let send = Action::Press {
            target: Target::label("Send"),
        };
        let r1 = req(1, send.clone(), Rect::new(10.0, 10.0, 60.0, 20.0));
        let proof = ApprovalProof::for_request(&r1);
        assert!(proof.matches(&r1));
        // Same content, different request id: not transferable.
        assert!(!proof.matches(&req(2, send.clone(), Rect::new(10.0, 10.0, 60.0, 20.0))));
        // The target moved after approval: fingerprint differs.
        let moved = req(1, send, Rect::new(10.0, 40.0, 60.0, 20.0));
        assert!(!proof.matches(&moved));
        // A different action under the same id.
        let other = req(
            1,
            Action::Press {
                target: Target::label("Delete"),
            },
            Rect::new(10.0, 10.0, 60.0, 20.0),
        );
        assert!(!proof.matches(&other));
    }

    #[test]
    fn fingerprint_is_deterministic() {
        let a = req(1, Action::Observe {}, Rect::default());
        let b = req(1, Action::Observe {}, Rect::default());
        assert_eq!(a.fingerprint, b.fingerprint);
    }

    /// An overlay whose review decisions the test drives by hand.
    #[derive(Default)]
    struct FakeOverlay {
        handlers: std::sync::Mutex<Vec<crate::platform::ReviewHandler>>,
    }

    impl FakeOverlay {
        fn click(&self, d: crate::platform::ReviewDecision) {
            for h in self.handlers.lock().unwrap().iter() {
                h(d);
            }
        }
    }

    impl crate::platform::PlatformOverlay for FakeOverlay {
        fn apply(
            &self,
            _cmd: crate::platform::OverlayCommand,
        ) -> crate::platform::PlatformResult<()> {
            Ok(())
        }
        fn guard_rects(&self) -> Vec<Rect> {
            Vec::new()
        }
        fn on_review(
            &self,
            h: crate::platform::ReviewHandler,
        ) -> crate::platform::PlatformResult<()> {
            self.handlers.lock().unwrap().push(h);
            Ok(())
        }
    }

    #[tokio::test]
    async fn overlay_gate_resolves_only_the_named_pending_request() {
        use crate::platform::ReviewDecision::{Cancel, Continue};
        let overlay = FakeOverlay::default();
        let gate = OverlayGate::new(&overlay).unwrap();
        let send = Action::Press {
            target: Target::label("Send"),
        };
        let r7 = req(7, send.clone(), Rect::new(0.0, 0.0, 10.0, 10.0));
        let r8 = req(8, send.clone(), Rect::new(0.0, 0.0, 10.0, 10.0));
        let rx7 = gate.request(r7.clone());
        let mut rx8 = gate.request(r8.clone());
        // A decision for an unknown request changes nothing.
        overlay.click(Continue(99));
        overlay.click(Continue(7));
        match rx7.await.unwrap() {
            HumanDecision::Approve(p) => {
                assert!(p.matches(&r7));
                assert!(!p.matches(&r8), "a proof never transfers");
            }
            HumanDecision::Deny => panic!("approved"),
        }
        assert!(rx8.try_recv().is_err(), "still pending");
        // A second decision for an already decided request is dropped.
        overlay.click(Cancel(7));
        overlay.click(Cancel(8));
        assert!(matches!(rx8.await.unwrap(), HumanDecision::Deny));
        // Dismissed (timeout, abort): resolves as a denial, and a late click
        // cannot approve it.
        let r9 = req(9, send, Rect::default());
        let rx9 = gate.request(r9);
        gate.dismiss(9);
        overlay.click(Continue(9));
        assert!(rx9.await.is_err(), "dropped sender = denial");
    }

    #[tokio::test]
    async fn deny_all_denies() {
        let rx = DenyAllGate.request(req(1, Action::Observe {}, Rect::default()));
        assert!(matches!(rx.await, Ok(HumanDecision::Deny)));
    }
}
