//! Red-tier confirmation gate.
//!
//! When the firewall returns Red, the runner pauses and asks a
//! [`ConfirmationGate`] — implemented only by **human-facing** surfaces (the
//! overlay review card clicked with a physical mouse, or a TTY prompt read
//! from `/dev/tty`). There is deliberately no protocol message or MCP tool
//! that produces an approval: a model cannot approve its own Red actions.
//!
//! An approval is bound to the exact request: its id and a [`Fingerprint`]
//! of the canonical action, the live target identity *and geometry*, and the
//! app/page context. After approval the runner re-reads the target; if
//! anything changed (the element moved, its label changed, a different page
//! loaded) the fingerprint no longer matches and the action is not executed.

use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;

use crate::action::Action;
use crate::firewall::Verdict;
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

/// Canonical bytes of what the human is asked to approve.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Fingerprint(Vec<u8>);

impl Fingerprint {
    pub fn of(action: &Action, target: Option<&TargetIdentity>, app: &AppContext) -> Self {
        // serde_json's default map is ordered, so this encoding is canonical.
        let v = serde_json::json!({
            "action": action,
            "target": target,
            "bundle": app.bundle_id,
            "pid": app.pid,
            "url": app.url,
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
            fingerprint: Fingerprint::of(&action, Some(&t), &app),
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

    #[tokio::test]
    async fn deny_all_denies() {
        let rx = DenyAllGate.request(req(1, Action::Observe {}, Rect::default()));
        assert!(matches!(rx.await, Ok(HumanDecision::Deny)));
    }
}
