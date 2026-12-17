//! The Secret Service (`org.freedesktop.secrets`) as a read-only
//! [`SecretStore`]. GNOME Keyring, KWallet (in its Secret Service mode)
//! and KeePassXC all serve it.
//!
//! A key is an item with the attributes `service` =
//! [`KEYCHAIN_SERVICE`](opendive_core::secret::KEYCHAIN_SERVICE) and
//! `account` = the provider. Users store one with
//! `secret-tool store --label="opendive gemini" service dev.opendive.app account gemini`,
//! which asks for the key, so it stays out of shell history.
//!
//! opendive only reads. It never creates or changes an item, and never
//! unlocks a collection (that would prompt): a key in a locked keyring is
//! reported as such, not asked for.
//!
//! The secret travels in a `plain` session. The session bus is a socket
//! private to this user, and any program that could read it there could
//! ask the Secret Service for the key itself. Every copy opendive makes is
//! wiped when dropped; the reply buffer inside zbus is freed, not wiped.

use std::collections::HashMap;

use opendive_core::platform::{PlatformError, PlatformResult};
use opendive_core::secret::{Secret, SecretStore};
use zbus::{Connection, OwnedObjectPath, OwnedVariant, Variant};
use zeroize::{Zeroize, Zeroizing};

use crate::dbus::{BusThread, call};

/// The Secret Service's well-known bus name and object.
pub const BUS_NAME: &str = "org.freedesktop.secrets";
pub const PATH: &str = "/org/freedesktop/secrets";
const SERVICE: &str = "org.freedesktop.Secret.Service";
const ITEM: &str = "org.freedesktop.Secret.Item";
const SESSION: &str = "org.freedesktop.Secret.Session";

/// The user's Secret Service, read-only.
#[derive(Clone, Copy, Debug, Default)]
pub struct SecretService;

impl SecretStore for SecretService {
    fn find(&self, service: &str, account: &str) -> PlatformResult<Option<Secret>> {
        let bus = BusThread::start("opendive-secrets")?;
        let (service, account) = (service.to_string(), account.to_string());
        bus.block(async move {
            let conn = Connection::session().await.map_err(|e| {
                PlatformError::Unsupported(format!(
                    "no D-Bus session bus, so no Secret Service to read keys from: {e}"
                ))
            })?;
            lookup(&conn, BUS_NAME, &service, &account).await
        })
    }
}

/// Find the item for `service` / `account` at the Secret Service `dest`
/// on `conn` and read its secret.
pub async fn lookup(
    conn: &Connection,
    dest: &str,
    service: &str,
    account: &str,
) -> PlatformResult<Option<Secret>> {
    let attrs = HashMap::from([("service", service), ("account", account)]);
    let found: PlatformResult<(Vec<OwnedObjectPath>, Vec<OwnedObjectPath>)> =
        call(conn, dest, PATH, SERVICE, "SearchItems", &(attrs,)).await;
    let (unlocked, locked) = match found {
        Err(PlatformError::ElementGone) => {
            return Err(PlatformError::Unsupported(
                "no Secret Service is running (GNOME Keyring, KWallet or KeePassXC provide one)"
                    .into(),
            ));
        }
        other => other?,
    };
    let Some(item) = unlocked.first() else {
        if locked.is_empty() {
            return Ok(None);
        }
        return Err(PlatformError::PermissionDenied(format!(
            "the key {service} / {account} is in a locked keyring: unlock it (logging in \
             usually does), and opendive will read it without asking"
        )));
    };
    let (_, session): (OwnedVariant, OwnedObjectPath) = call(
        conn,
        dest,
        PATH,
        SERVICE,
        "OpenSession",
        &("plain", Variant::from("")),
    )
    .await?;
    let got: PlatformResult<(OwnedObjectPath, Vec<u8>, Vec<u8>, String)> =
        call(conn, dest, item.as_str(), ITEM, "GetSecret", &(&session,)).await;
    // The session is closed whatever the read gave.
    let _: PlatformResult<()> = call(conn, dest, session.as_str(), SESSION, "Close", &()).await;
    let (_, mut parameters, value, _content_type) = got?;
    parameters.zeroize();
    let value = Zeroizing::new(value);
    match std::str::from_utf8(&value) {
        Ok(text) => Ok(Secret::new(text)),
        Err(_) => Err(PlatformError::Backend(format!(
            "the Secret Service item {service} / {account} is not text"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use zbus::fdo;

    use super::*;
    use crate::dbus::testing::pair;

    const ITEM_PATH: &str = "/org/freedesktop/secrets/collection/login/7";
    const SESSION_PATH: &str = "/org/freedesktop/secrets/session/s1";

    /// What the fake saw: sessions opened and closed, and any call that
    /// would change the keyring or prompt the user.
    #[derive(Default)]
    struct Seen {
        opened: AtomicUsize,
        closed: AtomicUsize,
        forbidden: AtomicUsize,
    }

    struct FakeService {
        /// The attributes of the one item, whether it is locked.
        attrs: HashMap<String, String>,
        locked: bool,
        seen: Arc<Seen>,
    }

    #[zbus::interface(name = "org.freedesktop.Secret.Service")]
    impl FakeService {
        fn open_session(
            &self,
            algorithm: &str,
            _input: OwnedVariant,
        ) -> fdo::Result<(OwnedVariant, OwnedObjectPath)> {
            if algorithm != "plain" {
                return Err(fdo::Error::NotSupported(algorithm.into()));
            }
            self.seen.opened.fetch_add(1, Ordering::SeqCst);
            Ok((
                OwnedVariant::try_from(Variant::from("")).unwrap(),
                OwnedObjectPath::try_from(SESSION_PATH).unwrap(),
            ))
        }

        fn search_items(
            &self,
            attributes: HashMap<String, String>,
        ) -> (Vec<OwnedObjectPath>, Vec<OwnedObjectPath>) {
            let hit = attributes.iter().all(|(k, v)| self.attrs.get(k) == Some(v));
            let found = if hit {
                vec![OwnedObjectPath::try_from(ITEM_PATH).unwrap()]
            } else {
                vec![]
            };
            if self.locked {
                (vec![], found)
            } else {
                (found, vec![])
            }
        }

        fn unlock(&self, objects: Vec<OwnedObjectPath>) -> (Vec<OwnedObjectPath>, OwnedObjectPath) {
            self.seen.forbidden.fetch_add(1, Ordering::SeqCst);
            (objects, OwnedObjectPath::try_from("/").unwrap())
        }
    }

    struct FakeItem {
        secret: Vec<u8>,
        seen: Arc<Seen>,
    }

    #[zbus::interface(name = "org.freedesktop.Secret.Item")]
    impl FakeItem {
        fn get_secret(
            &self,
            session: OwnedObjectPath,
        ) -> fdo::Result<(OwnedObjectPath, Vec<u8>, Vec<u8>, String)> {
            if session.as_str() != SESSION_PATH {
                return Err(fdo::Error::InvalidArgs("no such session".into()));
            }
            Ok((session, vec![], self.secret.clone(), "text/plain".into()))
        }

        fn set_secret(&self, _secret: (OwnedObjectPath, Vec<u8>, Vec<u8>, String)) {
            self.seen.forbidden.fetch_add(1, Ordering::SeqCst);
        }

        fn delete(&self) -> OwnedObjectPath {
            self.seen.forbidden.fetch_add(1, Ordering::SeqCst);
            OwnedObjectPath::try_from("/").unwrap()
        }
    }

    struct FakeSession {
        seen: Arc<Seen>,
    }

    #[zbus::interface(name = "org.freedesktop.Secret.Session")]
    impl FakeSession {
        fn close(&self) {
            self.seen.closed.fetch_add(1, Ordering::SeqCst);
        }
    }

    async fn store(secret: &[u8], locked: bool) -> (Connection, Connection, Arc<Seen>) {
        let seen = Arc::new(Seen::default());
        let attrs = HashMap::from([
            ("service".to_string(), "dev.opendive.app".to_string()),
            ("account".to_string(), "gemini".to_string()),
        ]);
        let (service, item, session) = (
            FakeService {
                attrs,
                locked,
                seen: seen.clone(),
            },
            FakeItem {
                secret: secret.to_vec(),
                seen: seen.clone(),
            },
            FakeSession { seen: seen.clone() },
        );
        let (client, server) = pair(|b| {
            b.serve_at(PATH, service)
                .serve_at(ITEM_PATH, item)
                .serve_at(SESSION_PATH, session)
        })
        .await;
        (client, server, seen)
    }

    #[tokio::test]
    async fn a_stored_key_is_read_in_a_plain_session_that_is_then_closed() {
        let (client, _server, seen) = store(b"AIza-test-key\n", false).await;
        let got = lookup(&client, BUS_NAME, "dev.opendive.app", "gemini")
            .await
            .unwrap()
            .expect("the key");
        assert_eq!(got.expose(), "AIza-test-key");
        assert_eq!(seen.opened.load(Ordering::SeqCst), 1);
        assert_eq!(seen.closed.load(Ordering::SeqCst), 1);
        assert_eq!(seen.forbidden.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn no_item_is_no_key_and_opens_no_session() {
        let (client, _server, seen) = store(b"k", false).await;
        let got = lookup(&client, BUS_NAME, "dev.opendive.app", "openai").await;
        assert_eq!(got, Ok(None));
        assert_eq!(seen.opened.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn a_locked_key_is_reported_never_unlocked() {
        let (client, _server, seen) = store(b"k", true).await;
        let got = lookup(&client, BUS_NAME, "dev.opendive.app", "gemini").await;
        match got {
            Err(PlatformError::PermissionDenied(m)) => assert!(m.contains("locked"), "{m}"),
            other => panic!("{other:?}"),
        }
        assert_eq!(seen.forbidden.load(Ordering::SeqCst), 0);
        assert_eq!(seen.opened.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn a_key_that_is_not_text_is_an_error_not_garbage() {
        let (client, _server, seen) = store(&[0xff, 0xfe, 0x00], false).await;
        let got = lookup(&client, BUS_NAME, "dev.opendive.app", "gemini").await;
        assert!(matches!(got, Err(PlatformError::Backend(_))), "{got:?}");
        assert_eq!(seen.closed.load(Ordering::SeqCst), 1);
    }
}
