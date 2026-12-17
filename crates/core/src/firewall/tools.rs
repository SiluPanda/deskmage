//! The firewall's rules for shadow tool calls ([`crate::shadow`]), judged
//! on the facts read from the file system, never on what a model wrote:
//!
//! * reading in the workspace: Green;
//! * writing in the workspace: Yellow (an undo record is kept);
//! * Red, so a human approves: deleting; any path outside the workspace;
//!   credentials files and folders (reading one would send it to a model,
//!   writing one could plant a key); a repository's internals (a hook or a
//!   config entry can run code later); and every shell command, more so
//!   with the network or without a sandbox, plus whatever the shell
//!   analyzer finds in the command line.

use super::{Firewall, RiskTier, Verdict, shell};
use crate::shadow::{Access, ToolFacts};

impl Firewall {
    pub fn classify_tool(&self, facts: &ToolFacts) -> Verdict {
        let mut v = Verdict::default();
        if let Some(sh) = &facts.shell {
            let line: String = sh.command.chars().take(120).collect();
            v.add(RiskTier::Red, "shell_command", line);
            for r in shell::analyze(&sh.command).reasons {
                if r.tier > RiskTier::Green {
                    v.add(r.tier, &r.code, r.detail);
                }
            }
            if sh.network {
                v.add(RiskTier::Red, "network", "the command may use the network");
            }
            if !sh.sandboxed {
                v.add(
                    RiskTier::Red,
                    "unsandboxed",
                    "no sandbox on this system: the command can reach anything you can",
                );
            }
        }
        for p in &facts.paths {
            if !p.inside {
                v.add(RiskTier::Red, "outside_workspace", p.shown.clone());
            }
            if let Some(kind) = p.credentials {
                v.add(
                    RiskTier::Red,
                    "credentials_file",
                    format!("{}: {kind}", p.shown),
                );
            }
            if p.repository_internals {
                v.add(RiskTier::Red, "repository_internals", p.shown.clone());
            }
            match p.access {
                Access::Delete => v.add(RiskTier::Red, "delete", p.shown.clone()),
                Access::Write if p.exists => v.add(
                    RiskTier::Yellow,
                    "overwrite",
                    if p.inside {
                        format!("{} (a copy is kept for undo)", p.shown)
                    } else {
                        format!("{} (the old file is kept in opendive's trash)", p.shown)
                    },
                ),
                Access::Write => v.add(RiskTier::Yellow, "write", p.shown.clone()),
                Access::Read => v.add(RiskTier::Green, "read", p.shown.clone()),
            }
        }
        if facts.tool == "undo" {
            v.add(
                RiskTier::Yellow,
                "undo",
                "puts back the last tool call's changes",
            );
        }
        if v.reasons.is_empty() {
            v.add(RiskTier::Green, "tool", facts.tool);
        }
        v
    }
}

/// `text` with every secret [`super::secret_kind`] recognises replaced by
/// `[redacted: <kind>]`, and the kinds found. Private key blocks go whole.
pub fn redact_secrets(text: &str) -> (String, Vec<&'static str>) {
    let mut kinds = Vec::new();
    let mut s = text.to_string();
    // PEM private key blocks, BEGIN through END.
    const MARK: &str = "[redacted: private key]";
    let mut from = 0;
    while let Some(rel) = s[from..].find("-----BEGIN") {
        let b = from + rel;
        let header_end = s[b..].find('\n').map_or(s.len(), |i| b + i);
        if !s[b..header_end].contains("PRIVATE KEY") {
            from = b + "-----BEGIN".len();
            continue;
        }
        // To the end of the footer line's closing dashes, whatever its
        // label (`-----END PGP PRIVATE KEY BLOCK-----`); without a footer,
        // the rest is key.
        let end = s[header_end..]
            .find("-----END")
            .and_then(|e| {
                let label = header_end + e + "-----END".len();
                s[label..].find("-----").map(|k| label + k + "-----".len())
            })
            .unwrap_or(s.len());
        s.replace_range(b..end, MARK);
        kinds.push("private key");
        from = b + MARK.len();
    }
    let mut out = String::with_capacity(s.len());
    let mut token = String::new();
    let flush = |token: &mut String, out: &mut String, kinds: &mut Vec<&'static str>| {
        if token.is_empty() {
            return;
        }
        let mut redact = |part: &str, out: &mut String| match super::token_secret(part) {
            Some(kind) => {
                out.push_str(&format!("[redacted: {kind}]"));
                kinds.push(kind);
            }
            None => out.push_str(part),
        };
        if super::token_secret(token).is_some() || !token.contains('/') {
            redact(token, out);
        } else {
            // A path or URL: only the parts that are secrets go.
            for (i, part) in token.split('/').enumerate() {
                if i > 0 {
                    out.push('/');
                }
                redact(part, out);
            }
        }
        token.clear();
    };
    for c in s.chars() {
        if super::is_token_sep(c) {
            flush(&mut token, &mut out, &mut kinds);
            out.push(c);
        } else {
            token.push(c);
        }
    }
    flush(&mut token, &mut out, &mut kinds);
    (out, dedup(kinds))
}

fn dedup(mut kinds: Vec<&'static str>) -> Vec<&'static str> {
    kinds.sort_unstable();
    kinds.dedup();
    kinds
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shadow::{PathFact, ShellFacts};

    fn path(access: Access, shown: &str, inside: bool, exists: bool) -> PathFact {
        PathFact {
            access,
            shown: shown.into(),
            inside,
            exists,
            credentials: None,
            repository_internals: false,
        }
    }

    fn facts(tool: &'static str, paths: Vec<PathFact>) -> ToolFacts {
        ToolFacts {
            tool,
            paths,
            shell: None,
        }
    }

    fn tier(f: &ToolFacts) -> RiskTier {
        Firewall::default().classify_tool(f).tier
    }

    #[test]
    fn reads_are_green_writes_yellow_and_deletes_red() {
        use Access::*;
        assert_eq!(
            tier(&facts("read_file", vec![path(Read, "a.txt", true, true)])),
            RiskTier::Green
        );
        assert_eq!(
            tier(&facts(
                "write_file",
                vec![path(Write, "b.txt", true, false)]
            )),
            RiskTier::Yellow
        );
        let over = Firewall::default()
            .classify_tool(&facts("write_file", vec![path(Write, "b.txt", true, true)]));
        assert_eq!(over.tier, RiskTier::Yellow);
        assert!(over.summary().contains("a copy is kept for undo"));
        assert_eq!(
            tier(&facts("delete", vec![path(Delete, "old.csv", true, true)])),
            RiskTier::Red
        );
        assert_eq!(tier(&facts("undo", vec![])), RiskTier::Yellow);
        // A move's source and destination: Yellow inside, Red if either is out.
        let mv = |out: bool| {
            facts(
                "move",
                vec![
                    path(Write, "a", true, true),
                    path(Write, "/elsewhere/a", !out, false),
                ],
            )
        };
        assert_eq!(tier(&mv(false)), RiskTier::Yellow);
        let v = Firewall::default().classify_tool(&mv(true));
        assert_eq!(v.tier, RiskTier::Red);
        assert!(v.summary().contains("outside_workspace: /elsewhere/a"));
    }

    #[test]
    fn credentials_and_repository_internals_are_red_even_to_read() {
        let mut key = path(Access::Read, ".ssh/id_ed25519", true, true);
        key.credentials = Some("SSH keys");
        let v = Firewall::default().classify_tool(&facts("read_file", vec![key]));
        assert_eq!(v.tier, RiskTier::Red);
        assert_eq!(v.summary(), "credentials_file: .ssh/id_ed25519: SSH keys");
        let mut hook = path(Access::Write, "repo/.git/hooks/pre-commit", true, false);
        hook.repository_internals = true;
        assert_eq!(tier(&facts("write_file", vec![hook])), RiskTier::Red);
    }

    #[test]
    fn every_shell_command_is_red_and_says_why() {
        let sh = |command: &str, network: bool, sandboxed: bool| ToolFacts {
            tool: "shell",
            paths: vec![],
            shell: Some(ShellFacts {
                command: command.into(),
                network,
                sandboxed,
            }),
        };
        let fw = Firewall::default();
        let v = fw.classify_tool(&sh("ls -la", false, true));
        assert_eq!(v.tier, RiskTier::Red);
        assert_eq!(
            v.reasons.iter().filter(|r| r.tier == RiskTier::Red).count(),
            1
        );
        let v = fw.classify_tool(&sh("rm -rf build", true, false));
        let codes: Vec<&str> = v.reasons.iter().map(|r| r.code.as_str()).collect();
        assert!(codes.contains(&"shell_command"));
        assert!(codes.contains(&"network"));
        assert!(codes.contains(&"unsandboxed"));
        assert!(
            v.reasons.len() > 3,
            "the shell analyzer adds its own reasons: {codes:?}"
        );
    }

    #[test]
    fn secrets_are_redacted_and_ordinary_text_is_kept() {
        let text = "user=ana\nOPENAI_API_KEY=sk-proj-abcdefghijklmnopqrstuvwxyz0123\n\
                    token: ghp_0123456789abcdefghijklmnopqrstuvwxyzAB\n\
                    -----BEGIN OPENSSH PRIVATE KEY-----\nAAAAB3NzaC1\n-----END OPENSSH PRIVATE KEY-----\n\
                    note: see section 4, sha 9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";
        let (clean, kinds) = redact_secrets(text);
        assert!(clean.contains("user=ana"));
        assert!(clean.contains("OPENAI_API_KEY=[redacted: OpenAI API key]"));
        assert!(clean.contains("token: [redacted: GitHub token]"));
        assert!(clean.contains("[redacted: private key]"));
        assert!(!clean.contains("AAAAB3NzaC1"));
        assert!(clean.contains("9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"));
        assert_eq!(kinds, ["GitHub token", "OpenAI API key", "private key"]);
        let (same, none) = redact_secrets("-----BEGIN CERTIFICATE-----\nMIIB\n");
        assert_eq!(same, "-----BEGIN CERTIFICATE-----\nMIIB\n");
        assert!(none.is_empty());
        // Text before a certificate is still checked.
        let (clean, kinds) = redact_secrets(
            "k=sk-ant-api03-abcdefghijklmnopqrstuvwxyz\n-----BEGIN CERTIFICATE-----\nMIIB\n",
        );
        assert!(clean.starts_with("k=[redacted: Anthropic API key]\n-----BEGIN CERTIFICATE-----"));
        assert_eq!(kinds, ["Anthropic API key"]);
    }

    #[test]
    fn secrets_in_urls_and_code_are_redacted_and_a_pgp_block_ends_at_its_footer() {
        let (clean, kinds) =
            redact_secrets("GET /v1?key=AIzaSyA1234567890abcdefghijklmnopqrstuv&a=1 (ok)");
        assert_eq!(clean, "GET /v1?key=[redacted: Google API key]&a=1 (ok)");
        assert_eq!(kinds, ["Google API key"]);
        let (clean, _) = redact_secrets(
            "run `ghp_0123456789abcdefghijklmnopqrstuvwxyzAB`; url https://x.example/sk-ant-api03-abcdefghijklmnopqrstuvwxyz/raw",
        );
        assert_eq!(
            clean,
            "run `[redacted: GitHub token]`; url https://x.example/[redacted: Anthropic API key]/raw"
        );
        let (clean, kinds) = redact_secrets(
            "before\n-----BEGIN PGP PRIVATE KEY BLOCK-----\nlQOYBF\n=abcd\n-----END PGP PRIVATE KEY BLOCK-----\nafter the block",
        );
        assert_eq!(clean, "before\n[redacted: private key]\nafter the block");
        assert_eq!(kinds, ["private key"]);
    }
}
