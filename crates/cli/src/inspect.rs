//! `deskmage firewall`: show how the risk firewall classifies one action in
//! a described situation (the app it lands in, the element it hits, the
//! line a terminal would run, the workspace a tool works in). The rules
//! are the daemon's, unchanged.

use std::path::PathBuf;

use deskmage_brain::unsent::sending;
use deskmage_core::action::{Action, ExecMode};
use deskmage_core::firewall::{
    ActionContext, ElementInfo, Firewall, Sending, TerminalLine, Verdict,
};
use deskmage_core::shadow::ShadowTools;
use deskmage_core::snapshot::{AppContext, Role};

#[derive(Clone, Debug, Default)]
pub struct Situation {
    pub app_bundle: Option<String>,
    pub app_name: Option<String>,
    pub url: Option<String>,
    /// The element the action lands on (its target, or the focused element
    /// for `type` / `key`).
    pub label: Option<String>,
    /// Accessibility role, e.g. `AXButton`, `AXTextField`.
    pub role: Option<String>,
    pub secure: bool,
    pub autocomplete: Option<String>,
    pub input_type: Option<String>,
    /// Terminals: the current input line (prompt included or not).
    pub terminal_line: Option<String>,
    /// The dialog's default button, by its label.
    pub default_button: Option<String>,
    /// What the user asked for: whether it says not to send something.
    pub request: Option<String>,
    pub mode: ExecMode,
    /// A `tool` action's workspace folder (default: the current folder).
    pub workspace: Option<PathBuf>,
}

pub fn classify(action_json: &str, s: &Situation) -> Result<Verdict, String> {
    let action: Action =
        serde_json::from_str(action_json).map_err(|e| format!("invalid action: {e}"))?;
    action
        .validate()
        .map_err(|e| format!("invalid action: {e}"))?;
    if let Action::Tool { tool } = &action {
        // The same facts the engine judges on: read, never changed.
        let root = match &s.workspace {
            Some(w) => w.clone(),
            None => std::env::current_dir().map_err(|e| format!("the current folder: {e}"))?,
        };
        let tools = ShadowTools::open(&root).map_err(|e| format!("workspace: {e}"))?;
        let facts = tools.inspect_now(tool).map_err(|e| e.to_string())?;
        return Ok(Firewall::default().classify_tool(&facts));
    }
    let app = AppContext {
        bundle_id: s.app_bundle.clone(),
        name: s
            .app_name
            .clone()
            .or_else(|| s.app_bundle.clone())
            .unwrap_or_default(),
        pid: None,
        window_title: None,
        url: s.url.clone(),
    };
    let element = (s.label.is_some()
        || s.role.is_some()
        || s.secure
        || s.autocomplete.is_some()
        || s.input_type.is_some())
    .then(|| ElementInfo {
        role: Role::from_ax(s.role.as_deref().unwrap_or("AXUnknown"), None),
        label: s.label.clone().unwrap_or_default(),
        secure: s.secure,
        parent_label: None,
        autocomplete: s.autocomplete.clone(),
        input_type: s.input_type.clone(),
        recognized: None,
        described: None,
    });
    let terminal = s
        .terminal_line
        .as_deref()
        .map_or(TerminalLine::Unknown, TerminalLine::read);
    let button = s.default_button.as_deref();
    let button = button.map(|label| ElementInfo::new(Role::Button, label));
    let ctx = ActionContext {
        action: &action,
        mode: s.mode,
        app: &app,
        target: element.as_ref(),
        drop_target: None,
        focused: element.as_ref(),
        terminal_line: &terminal,
        default_button: button.as_ref(),
        access_keys: cfg!(not(target_os = "macos")),
        loses: None,
        sending: s.request.as_deref().map_or(Sending::Told, sending),
        ends_a_form: false,
    };
    Ok(Firewall::default().classify(&ctx))
}

pub fn render(v: &Verdict) -> String {
    let tier = |t| {
        serde_json::to_value(t)
            .ok()
            .and_then(|v| v.as_str().map(str::to_uppercase))
            .unwrap_or_default()
    };
    let mut out = format!("{}\n", tier(v.tier));
    for r in &v.reasons {
        out.push_str(&format!(
            "  {:<7} {:<28} {}\n",
            tier(r.tier).to_lowercase(),
            r.code,
            r.detail
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use deskmage_core::firewall::RiskTier;

    use super::*;

    fn terminal(line: Option<&str>) -> Situation {
        Situation {
            app_bundle: Some("com.apple.Terminal".into()),
            terminal_line: line.map(String::from),
            role: Some("AXTextArea".into()),
            ..Default::default()
        }
    }

    #[test]
    fn classifies_with_the_daemons_rules() {
        assert_eq!(
            classify(r#"{"op":"observe"}"#, &Situation::default())
                .unwrap()
                .tier,
            RiskTier::Green
        );
        let enter = r#"{"op":"key","combo":"Return"}"#;
        let dialog = |button: &str| Situation {
            default_button: Some(button.into()),
            ..Default::default()
        };
        let red = classify(enter, &dialog("Empty Trash")).unwrap();
        assert_eq!(red.tier, RiskTier::Red);
        let yellow = classify(enter, &dialog("Open")).unwrap();
        assert_eq!(yellow.tier, RiskTier::Yellow);
        assert_eq!(
            classify(enter, &terminal(Some("user@mac ~ % rm -rf ~")))
                .unwrap()
                .tier,
            RiskTier::Red
        );
        assert_eq!(
            classify(enter, &terminal(None)).unwrap().tier,
            RiskTier::Red,
            "an unknown line is never assumed safe"
        );
        assert_eq!(
            classify(
                r#"{"op":"key","combo":"ctrl+m"}"#,
                &terminal(Some("% sudo reboot"))
            )
            .unwrap()
            .tier,
            RiskTier::Red
        );
        assert!(
            classify(enter, &terminal(Some("% git status")))
                .unwrap()
                .tier
                < RiskTier::Red
        );
        let slack = Situation {
            app_bundle: Some("com.tinyspeck.slackmacgap".into()),
            role: Some("AXTextArea".into()),
            ..Default::default()
        };
        assert_eq!(classify(enter, &slack).unwrap().tier, RiskTier::Red);
        let v = classify(
            r#"{"op":"press","target":{"label":"Sénd"}}"#,
            &Situation {
                label: Some("Sénd".into()),
                role: Some("AXButton".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(v.tier, RiskTier::Red);
        assert!(render(&v).starts_with("RED\n"), "{}", render(&v));
    }

    #[test]
    fn tools_are_judged_on_the_workspace_as_it_is() {
        let base = tempfile::tempdir().unwrap();
        let ws = base.path().join("ws");
        std::fs::create_dir(&ws).unwrap();
        std::fs::write(ws.join("data.csv"), "a\n1\n").unwrap();
        std::fs::write(base.path().join("x"), "outside").unwrap();
        let at = Situation {
            workspace: Some(ws.clone()),
            ..Default::default()
        };
        let tool = |t: &str| format!(r#"{{"op":"tool","tool":{t}}}"#);
        let tier = |t: &str| classify(&tool(t), &at).unwrap().tier;
        assert_eq!(
            tier(r#"{"name":"read_file","path":"data.csv"}"#),
            RiskTier::Green
        );
        assert_eq!(
            tier(r#"{"name":"convert","from":"data.csv","to":"data.json"}"#),
            RiskTier::Yellow
        );
        assert_eq!(
            tier(r#"{"name":"delete","path":"data.csv"}"#),
            RiskTier::Red
        );
        assert_eq!(tier(r#"{"name":"read_file","path":"../x"}"#), RiskTier::Red);
        assert_eq!(tier(r#"{"name":"shell","command":"ls"}"#), RiskTier::Red);
        let e = classify(&tool(r#"{"name":"read_file","path":"nope.txt"}"#), &at).unwrap_err();
        assert!(e.contains("nope.txt"), "{e}");
        // Judging changes nothing.
        let names: Vec<_> = std::fs::read_dir(&ws)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["data.csv"]);
    }

    #[test]
    fn rejects_invalid_actions() {
        assert!(
            classify(r#"{"op":"rm"}"#, &Situation::default())
                .unwrap_err()
                .starts_with("invalid action")
        );
        assert!(
            classify(r#"{"op":"type","text":""}"#, &Situation::default())
                .unwrap_err()
                .starts_with("invalid action")
        );
    }
}
