//! Browser and page sessions over one DevTools connection.
//!
//! Pages are attached in flattened mode: every page session shares the
//! browser's socket, and its commands and events carry its session id.

use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::endpoint::LocalEndpoint;
use crate::transport::{ClientError, Connection, Event, EventListener, EventStream};

/// How long [`Browser::new_page`] waits for its page to load.
pub const LOAD_TIMEOUT: Duration = Duration::from_secs(30);

/// A connection to the browser target.
#[derive(Clone, Debug)]
pub struct Browser {
    conn: Connection,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct BrowserVersion {
    /// e.g. `HeadlessChrome/159.0.8154.59` or `Chrome/159.0.8154.59`.
    pub product: String,
    #[serde(rename = "protocolVersion")]
    pub protocol_version: String,
    #[serde(rename = "userAgent")]
    pub user_agent: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct TargetInfo {
    #[serde(rename = "targetId")]
    pub target_id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub title: String,
    pub url: String,
    #[serde(default)]
    pub attached: bool,
}

fn field<'a>(v: &'a Value, method: &str, key: &str) -> Result<&'a str, ClientError> {
    v.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| ClientError::Unexpected {
            method: method.to_string(),
            detail: format!("no {key}"),
        })
}

impl Browser {
    /// Connect to a browser-level endpoint (`/devtools/browser/<id>`).
    pub async fn connect(endpoint: &LocalEndpoint) -> Result<Self, ClientError> {
        Ok(Self {
            conn: Connection::connect(endpoint).await?,
        })
    }

    pub fn connection(&self) -> &Connection {
        &self.conn
    }

    pub async fn version(&self) -> Result<BrowserVersion, ClientError> {
        let v = self
            .conn
            .call("Browser.getVersion", json!({}), None)
            .await?;
        serde_json::from_value(v).map_err(|e| ClientError::Unexpected {
            method: "Browser.getVersion".into(),
            detail: e.to_string(),
        })
    }

    /// The browser process's pid, as the OS knows it.
    pub async fn pid(&self) -> Result<u32, ClientError> {
        const METHOD: &str = "SystemInfo.getProcessInfo";
        let v = self.conn.call(METHOD, json!({}), None).await?;
        v["processInfo"]
            .as_array()
            .and_then(|ps| ps.iter().find(|p| p["type"] == "browser"))
            .and_then(|p| p["id"].as_u64())
            .and_then(|id| u32::try_from(id).ok())
            .ok_or_else(|| ClientError::Unexpected {
                method: METHOD.into(),
                detail: "no browser process listed".into(),
            })
    }

    /// Open tabs (page targets).
    pub async fn pages(&self) -> Result<Vec<TargetInfo>, ClientError> {
        let v = self.conn.call("Target.getTargets", json!({}), None).await?;
        let all: Vec<TargetInfo> =
            serde_json::from_value(v["targetInfos"].clone()).map_err(|e| {
                ClientError::Unexpected {
                    method: "Target.getTargets".into(),
                    detail: e.to_string(),
                }
            })?;
        Ok(all.into_iter().filter(|t| t.kind == "page").collect())
    }

    /// Open a new tab in front, attach to it, and wait for `url` to load
    /// there (as [`Page::navigate`] does, for up to [`LOAD_TIMEOUT`]). The
    /// browser has switched tabs when this returns; each page hears of it
    /// a moment later, over its own channel (until then the tab left
    /// behind may still report focus).
    pub async fn new_page(&self, url: &str) -> Result<Page, ClientError> {
        // Opened blank, then navigated: a URL handed to `createTarget` goes
        // on loading after the call returns, with no loader to wait for.
        let v = self
            .conn
            .call("Target.createTarget", json!({ "url": "about:blank" }), None)
            .await?;
        let id = field(&v, "Target.createTarget", "targetId")?.to_string();
        let page = self.attach(&id).await?;
        if url.is_empty() || url == "about:blank" {
            return Ok(page);
        }
        let (a, b) = tokio::join!(
            page.call("Page.enable", json!({})),
            page.call("Page.setLifecycleEventsEnabled", json!({ "enabled": true })),
        );
        let loaded = match a.and(b) {
            Ok(_) => page.navigate(url, LOAD_TIMEOUT).await,
            Err(e) => Err(e),
        };
        if let Err(e) = loaded {
            // No tab left behind that never showed its page.
            let _ = self
                .conn
                .call("Target.closeTarget", json!({ "targetId": id }), None)
                .await;
            return Err(e);
        }
        Ok(page)
    }

    /// Attach to an existing tab.
    pub async fn attach(&self, target_id: &str) -> Result<Page, ClientError> {
        let v = self
            .conn
            .call(
                "Target.attachToTarget",
                json!({ "targetId": target_id, "flatten": true }),
                None,
            )
            .await?;
        Ok(Page {
            conn: self.conn.clone(),
            session: field(&v, "Target.attachToTarget", "sessionId")?.to_string(),
            target_id: target_id.to_string(),
        })
    }
}

/// One attached tab.
#[derive(Clone, Debug)]
pub struct Page {
    conn: Connection,
    session: String,
    target_id: String,
}

impl Page {
    pub fn session_id(&self) -> &str {
        &self.session
    }

    pub fn target_id(&self) -> &str {
        &self.target_id
    }

    pub fn connection(&self) -> &Connection {
        &self.conn
    }

    /// One command in this page's session.
    pub async fn call(&self, method: &str, params: Value) -> Result<Value, ClientError> {
        self.conn.call(method, params, Some(&self.session)).await
    }

    /// This page's events from now on.
    pub fn events(&self) -> EventStream {
        self.conn.events(Some(&self.session))
    }

    /// [`Connection::on_event`] for this page's events.
    pub fn on_event(&self, f: impl Fn(&Event) + Send + Sync + 'static) -> EventListener {
        self.conn.on_event(Some(&self.session), f)
    }

    /// Turn on the domains the backend relies on (one round trip).
    pub async fn enable(&self) -> Result<(), ClientError> {
        let (a, b, c, d) = tokio::join!(
            self.call("Page.enable", json!({})),
            self.call("Page.setLifecycleEventsEnabled", json!({ "enabled": true })),
            self.call("DOM.enable", json!({})),
            self.call("Accessibility.enable", json!({})),
        );
        a.and(b).and(c).and(d).map(drop)
    }

    /// Navigate the tab and wait for that document's `load`.
    pub async fn navigate(&self, url: &str, timeout: Duration) -> Result<(), ClientError> {
        // Subscribed before navigating: the load event cannot slip past.
        let mut events = self.events();
        let r = self.call("Page.navigate", json!({ "url": url })).await?;
        if let Some(err) = r.get("errorText").and_then(Value::as_str) {
            return Err(ClientError::Unexpected {
                method: "Page.navigate".into(),
                detail: err.to_string(),
            });
        }
        // No loader: a same-document navigation, already done.
        let Some(loader) = r.get("loaderId").and_then(Value::as_str) else {
            return Ok(());
        };
        events
            .wait_for(&format!("load of {url}"), timeout, |e| {
                e.method == "Page.lifecycleEvent"
                    && e.params["name"] == "load"
                    && e.params["loaderId"] == loader
            })
            .await
            .map(drop)
    }

    /// Replace the main frame's document with `html`.
    pub async fn set_content(&self, html: &str) -> Result<(), ClientError> {
        let tree = self.call("Page.getFrameTree", json!({})).await?;
        let frame = tree["frameTree"]["frame"]["id"]
            .as_str()
            .ok_or_else(|| ClientError::Unexpected {
                method: "Page.getFrameTree".into(),
                detail: "no main frame".into(),
            })?
            .to_string();
        self.call(
            "Page.setDocumentContent",
            json!({ "frameId": frame, "html": html }),
        )
        .await
        .map(drop)
    }

    /// Evaluate an expression in the page; its value is returned as JSON.
    pub async fn evaluate(&self, expression: &str) -> Result<Value, ClientError> {
        let r = self
            .call(
                "Runtime.evaluate",
                json!({ "expression": expression, "returnByValue": true, "awaitPromise": true }),
            )
            .await?;
        if let Some(ex) = r.get("exceptionDetails") {
            return Err(ClientError::Unexpected {
                method: "Runtime.evaluate".into(),
                detail: ex["exception"]["description"]
                    .as_str()
                    .or_else(|| ex["text"].as_str())
                    .unwrap_or("exception")
                    .to_string(),
            });
        }
        Ok(r["result"]["value"].clone())
    }

    /// End this session; the tab is left as it is.
    pub async fn detach(&self) -> Result<(), ClientError> {
        self.conn
            .call(
                "Target.detachFromTarget",
                json!({ "sessionId": self.session }),
                None,
            )
            .await
            .map(drop)
    }

    /// End this session without waiting for the browser to confirm: for
    /// cleanup where nothing can wait (a guard being dropped).
    pub fn detach_now(&self) {
        let _ = self.conn.send(
            "Target.detachFromTarget",
            json!({ "sessionId": self.session }),
            None,
        );
    }

    /// Close the tab.
    pub async fn close(&self) -> Result<(), ClientError> {
        self.conn
            .call(
                "Target.closeTarget",
                json!({ "targetId": self.target_id }),
                None,
            )
            .await
            .map(drop)
    }
}
