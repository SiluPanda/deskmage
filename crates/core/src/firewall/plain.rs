//! What the rules found, in plain words: for the person who is asked.

use super::{Reason, Verdict};

impl Verdict {
    /// The reasons at the verdict's tier as sentences, for the approval
    /// card. ([`Self::summary`] gives the rules' names, for programs.)
    pub fn explain(&self) -> String {
        let mut said: Vec<String> = Vec::new();
        for r in self.reasons.iter().filter(|r| r.tier == self.tier) {
            let s = sentence(r);
            if !said.contains(&s) {
                said.push(s);
            }
        }
        said.join(" ")
    }
}

/// Of a command, this much is shown.
const MAX_COMMAND: usize = 120;
const MAX_DETAIL: usize = 60;

fn sentence(r: &Reason) -> String {
    // What the button says is in the card's title.
    let whole = match r.code.as_str() {
        "send_message" => "This sends a message.",
        "asked_not_to_send" => "Your request seems to say not to send this.",
        "not_asked_to_send" => "Your request does not clearly say to send this.",
        "may_send_a_form" => "A line break in this field can send the form.",
        "delete_data" => "This deletes something.",
        "replaces_a_file" => "This replaces a file that is already there.",
        "reset_settings" => "This puts settings back to how they were at first.",
        "call_off" => "This calls something off.",
        "financial" => "This has to do with a payment.",
        "security_change" => "This changes a security setting.",
        "past_a_warning" => "This goes on in spite of a warning.",
        "security_prompt" => "This answers a security prompt of the system.",
        "system_settings" => "This can change this computer's settings.",
        "credential_store" => "This app keeps passwords.",
        "credential_entry" => "This types into a password field.",
        "policy_label" => "Your own rules ask about this label.",
        "unverified_click" => "What is at this spot can't be read.",
        "terminal_control_char" => "This sends a control character to a terminal.",
        "unknown_terminal_line" => "What this terminal would run can't be read.",
        "terminal_paste" => "A terminal may run what is pasted at once, whatever that is.",
        "terminal_continuation" => "An earlier line goes on here: the shell runs both.",
        "menu_letter" => "A letter picks something in an open menu.",
        "control_char" => "The text has a character in it that works like a key.",
        "press_after_tab" => "After its Tab, this text can press a button.",
        "access_key" => "This key can press a button, and which one can't be told.",
        "script_url" => "This address can run code.",
        "network" => "It may use the network.",
        "unsandboxed" => "No sandbox holds it: it can reach all that you can.",
        _ => "",
    };
    if !whole.is_empty() {
        return whole.into();
    }
    let what = match r.code.as_str() {
        "pressed_by_key" => return format!("It presses {} here.", cut(&r.detail, MAX_DETAIL)),
        "text_loss" => return format!("This takes away {}.", cut(&r.detail, MAX_DETAIL)),
        "terminal_execute" | "shell_command" => {
            return format!("Command: {}", cut(&r.detail, MAX_COMMAND));
        }
        "secret_material" => "The text has a secret in it",
        "policy_host" => "Your own rules ask about this site",
        "delete" | "shell_delete" => "It deletes",
        "outside_workspace" => "It is outside the folder that tools may use",
        "credentials_file" | "shell_credential_access" => "It is about passwords or keys",
        "repository_internals" => "It changes a repository's own files",
        "semantic_risk" => "The model that checks steps finds it risky",
        "shell_disk" => "It changes a disk",
        "shell_permissions" => "It changes who may use files",
        "shell_sensitive_write" => "It writes where settings or keys are kept",
        "shell_network_write" => "It sends data out",
        "shell_kill" => "It stops programs",
        "shell_system" => "It changes the system",
        "shell_publish" => "It publishes",
        "shell_privilege" => "It runs with full rights",
        "shell_remote_code" => "It runs code from the internet",
        "shell_inline_code" | "shell_pipe_interpreter" | "shell_script" | "shell_stdin_code" => {
            "It runs code that isn't checked"
        }
        "shell_git_destructive" => "It can lose work",
        "shell_git_push" => "It changes a repository others use",
        "shell_dynamic_command" | "shell_parse_error" | "shell_unanalyzable" | "shell_unknown" => {
            "What it does can't be told in advance"
        }
        code => &code.trim_start_matches("shell_").replace('_', " "),
    };
    match r.detail.as_str() {
        "" => format!("{what}."),
        d => format!("{what}: {}.", cut(d, MAX_DETAIL)),
    }
}

fn cut(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let kept: String = s.chars().take(max - 1).collect();
    format!("{kept}…")
}

#[cfg(test)]
mod tests {
    use super::super::*;

    fn verdict(reasons: &[(RiskTier, &str, &str)]) -> Verdict {
        let mut v = Verdict::default();
        for (tier, code, detail) in reasons {
            v.raise(*tier, code, *detail);
        }
        v
    }

    #[test]
    fn the_reasons_that_count_are_said_once_and_in_words() {
        use RiskTier::*;
        let v = verdict(&[
            (Red, "send_message", "\"Send\""),
            (Red, "send_message", "\"Send now\""),
            (Yellow, "ui_click", "button \"Send\""),
        ]);
        assert_eq!(v.explain(), "This sends a message.");
        let v = verdict(&[
            (Red, "shell_delete", "rm -rf build"),
            (Red, "terminal_execute", "cd app && rm -rf build"),
        ]);
        assert_eq!(
            v.explain(),
            "It deletes: rm -rf build. Command: cd app && rm -rf build"
        );
        let v = verdict(&[(Red, "shell_some_new_rule", "")]);
        assert_eq!(v.explain(), "some new rule.");
        let v = verdict(&[(Red, "shell_kill", &"x".repeat(200))]);
        assert_eq!(
            v.explain().chars().count(),
            "It stops programs: .".len() + 60
        );
    }
}
