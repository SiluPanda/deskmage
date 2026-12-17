//! API keys: read from the environment or the OS keychain, held in memory
//! only, and kept out of logs, debug output and disk.
//!
//! A [`Secret`] has no `Display`, its `Debug` is redacted, and its memory
//! is wiped when it is dropped. The one way to read it is
//! [`Secret::expose`], which the network clients call to fill in an
//! authorization header (marked sensitive there too).
//!
//! Lookup order for a provider's key ([`find_key`]): its environment
//! variables, then the keychain item `dev.opendive.app` / `<provider>`
//! (a generic password). The keychain is only read, and never with a
//! prompt: a key that needs the user's approval is reported as such, not
//! asked for.

use std::fmt;

use serde::Serialize;
use zeroize::Zeroizing;

use crate::platform::{PlatformError, PlatformResult};

/// The keychain service opendive's keys live under.
pub const KEYCHAIN_SERVICE: &str = "dev.opendive.app";

/// A secret string (an API key).
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(Zeroizing<String>);

impl Secret {
    /// Surrounding whitespace is dropped (a pasted key often has a
    /// newline); an empty key is no key.
    pub fn new(s: impl Into<String>) -> Option<Self> {
        let s = Zeroizing::new(s.into());
        let t = s.trim();
        if t.is_empty() {
            return None;
        }
        Some(Secret(Zeroizing::new(t.to_string())))
    }

    /// The key itself, to put in a request header. Never log it.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

/// A read-only store of secrets: the OS keychain.
pub trait SecretStore: Send + Sync {
    /// The secret stored for `service` / `account`, without any prompt.
    /// `Ok(None)`: there is none. `PermissionDenied`: there is one, but
    /// reading it needs the user's approval.
    fn find(&self, service: &str, account: &str) -> PlatformResult<Option<Secret>>;
}

/// The model providers opendive holds keys for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    Gemini,
    OpenAi,
    Anthropic,
    /// TypeSafe's decision models (Jev).
    TypeSafe,
}

impl Provider {
    pub const ALL: [Provider; 4] = [
        Provider::Gemini,
        Provider::OpenAi,
        Provider::Anthropic,
        Provider::TypeSafe,
    ];

    /// The keychain account (and the name users type).
    pub fn id(self) -> &'static str {
        match self {
            Provider::Gemini => "gemini",
            Provider::OpenAi => "openai",
            Provider::Anthropic => "anthropic",
            Provider::TypeSafe => "typesafe",
        }
    }

    /// Environment variables holding the key, in order.
    pub fn env_vars(self) -> &'static [&'static str] {
        match self {
            Provider::Gemini => &["GEMINI_API_KEY", "GOOGLE_API_KEY"],
            Provider::OpenAi => &["OPENAI_API_KEY"],
            Provider::Anthropic => &["ANTHROPIC_API_KEY"],
            Provider::TypeSafe => &["TYPESAFE_API_KEY"],
        }
    }
}

/// Where a key was found (reported by name; never the key).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "from", content = "name")]
pub enum KeySource {
    Env(&'static str),
    Keychain,
}

/// The process environment.
pub fn process_env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// `provider`'s key: from `env` (the process environment, or a stand-in in
/// tests), then from `store`. A keychain that refuses without approval is
/// an error, so the caller can say so instead of "no key".
pub fn find_key(
    provider: Provider,
    env: impl Fn(&str) -> Option<String>,
    store: Option<&dyn SecretStore>,
) -> PlatformResult<Option<(Secret, KeySource)>> {
    for var in provider.env_vars() {
        if let Some(s) = env(var).and_then(Secret::new) {
            return Ok(Some((s, KeySource::Env(var))));
        }
    }
    let Some(store) = store else {
        return Ok(None);
    };
    match store.find(KEYCHAIN_SERVICE, provider.id()) {
        Ok(found) => Ok(found.map(|s| (s, KeySource::Keychain))),
        Err(PlatformError::Unsupported(_)) => Ok(None),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex;

    struct Store {
        items: HashMap<(String, String), String>,
        locked: bool,
        asked: Mutex<Vec<String>>,
    }

    impl SecretStore for Store {
        fn find(&self, service: &str, account: &str) -> PlatformResult<Option<Secret>> {
            self.asked
                .lock()
                .unwrap()
                .push(format!("{service}/{account}"));
            if self.locked {
                return Err(PlatformError::PermissionDenied(
                    "the keychain item needs approval".into(),
                ));
            }
            Ok(self
                .items
                .get(&(service.to_string(), account.to_string()))
                .and_then(|s| Secret::new(s.clone())))
        }
    }

    fn store(items: &[(&str, &str)], locked: bool) -> Store {
        Store {
            items: items
                .iter()
                .map(|(a, k)| ((KEYCHAIN_SERVICE.to_string(), a.to_string()), k.to_string()))
                .collect(),
            locked,
            asked: Mutex::default(),
        }
    }

    #[test]
    fn a_secret_never_shows_itself() {
        let s = Secret::new("  sk-live-123\n").unwrap();
        assert_eq!(s.expose(), "sk-live-123");
        let shown = format!("{s:?} {:?} {:#?}", Some(&s), vec![s.clone()]);
        assert!(!shown.contains("sk-live"), "{shown}");
        assert!(shown.contains("<redacted>"));
        assert!(Secret::new(" \n").is_none());
    }

    #[test]
    fn the_environment_comes_first_then_the_keychain() {
        let keychain = store(&[("gemini", "from-keychain")], false);
        let env = |v: &str| (v == "GOOGLE_API_KEY").then(|| "from-env".to_string());
        let (k, src) = find_key(Provider::Gemini, env, Some(&keychain))
            .unwrap()
            .unwrap();
        assert_eq!(
            (k.expose(), src),
            ("from-env", KeySource::Env("GOOGLE_API_KEY"))
        );
        assert!(keychain.asked.lock().unwrap().is_empty(), "env wins");

        let (k, src) = find_key(Provider::Gemini, |_| None, Some(&keychain))
            .unwrap()
            .unwrap();
        assert_eq!((k.expose(), src), ("from-keychain", KeySource::Keychain));
        assert_eq!(*keychain.asked.lock().unwrap(), ["dev.opendive.app/gemini"]);

        // An empty variable is no key.
        let blank = |_: &str| Some("   ".to_string());
        assert!(find_key(Provider::OpenAi, blank, None).unwrap().is_none());
    }

    #[test]
    fn a_keychain_that_needs_approval_says_so() {
        let keychain = store(&[], true);
        assert!(matches!(
            find_key(Provider::Anthropic, |_| None, Some(&keychain)),
            Err(PlatformError::PermissionDenied(_))
        ));
        assert_eq!(
            serde_json::to_value(KeySource::Env("OPENAI_API_KEY")).unwrap(),
            serde_json::json!({"from": "env", "name": "OPENAI_API_KEY"})
        );
    }
}
