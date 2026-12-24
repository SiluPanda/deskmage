//! D-Bus plumbing shared by the AT-SPI, portal and Secret Service clients.
//!
//! Every connection is built and driven on a private runtime thread
//! ([`BusThread`]). The engine's async calls await work sent there; the
//! synchronous trait methods (input, capture, secrets) block their own
//! thread on it, never the thread that drives the connection. zbus's
//! `block_on` is not used: with the `tokio` feature it shares one runtime
//! per process, which a caller inside another runtime could deadlock.

use std::future::Future;
use std::time::Duration;

use deskmage_core::platform::{PlatformError, PlatformResult};
use serde::de::DeserializeOwned;
use zbus::{Connection, OwnedVariant, Type, fdo};

/// How long one D-Bus call may take before it is given up as a timeout.
/// An unresponsive app must not stall the engine; zbus's own default is
/// 25 s.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(3);

/// A thread running a current-thread Tokio runtime that owns this
/// component's D-Bus connections. Dropping it stops the thread, and the
/// connections with it.
pub struct BusThread {
    handle: tokio::runtime::Handle,
    _stop: tokio::sync::oneshot::Sender<()>,
}

impl BusThread {
    pub fn start(name: &str) -> PlatformResult<BusThread> {
        let (handle_tx, handle_rx) = std::sync::mpsc::channel();
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                let rt = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(e) => {
                        let _ = handle_tx.send(Err(e.to_string()));
                        return;
                    }
                };
                let _ = handle_tx.send(Ok(rt.handle().clone()));
                // Until the owner is dropped (the sender with it).
                rt.block_on(async {
                    let _ = stopped.await;
                });
            })
            .map_err(|e| PlatformError::Backend(format!("{name}: {e}")))?;
        let handle = handle_rx
            .recv()
            .map_err(|_| PlatformError::Backend(format!("{name}: the thread did not start")))?
            .map_err(|e| PlatformError::Backend(format!("{name}: {e}")))?;
        Ok(BusThread {
            handle,
            _stop: stop,
        })
    }

    /// Run `work` on the bus thread and await it from any runtime.
    pub async fn run<T: Send + 'static>(
        &self,
        work: impl Future<Output = PlatformResult<T>> + Send + 'static,
    ) -> PlatformResult<T> {
        self.handle
            .spawn(work)
            .await
            .map_err(|e| PlatformError::Backend(format!("D-Bus task: {e}")))?
    }

    /// Run `work` on the bus thread in the background.
    pub fn spawn<T: Send + 'static>(
        &self,
        work: impl Future<Output = T> + Send + 'static,
    ) -> tokio::task::JoinHandle<T> {
        self.handle.spawn(work)
    }

    /// Run `work` on the bus thread, blocking the calling thread (which
    /// must not be the bus thread) until it is done.
    pub fn block<T: Send + 'static>(
        &self,
        work: impl Future<Output = PlatformResult<T>> + Send + 'static,
    ) -> PlatformResult<T> {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        self.handle.spawn(async move {
            let _ = tx.send(work.await);
        });
        rx.recv()
            .map_err(|_| PlatformError::Backend("the D-Bus thread stopped".into()))?
    }
}

/// Call `iface.method(body)` on `path` at `dest` and decode the reply,
/// within [`CALL_TIMEOUT`].
pub async fn call<B, R>(
    conn: &Connection,
    dest: &str,
    path: &str,
    iface: &str,
    method: &str,
    body: &B,
) -> PlatformResult<R>
where
    B: serde::Serialize + zbus::DynamicType,
    R: DeserializeOwned + Type,
{
    let dest = (!dest.is_empty()).then_some(dest);
    let reply = tokio::time::timeout(
        CALL_TIMEOUT,
        conn.call_method(dest, path, Some(iface), method, body),
    )
    .await
    .map_err(|_| PlatformError::Timeout(format!("{iface}.{method} on {path}")))?
    .map_err(|e| from_zbus(e, &format!("{iface}.{method}")))?;
    reply
        .body()
        .deserialize::<R>()
        .map_err(|e| PlatformError::Backend(format!("{iface}.{method} reply: {e}")))
}

/// `org.freedesktop.DBus.Properties.Get(iface, name)`, decoded.
pub async fn property<R>(
    conn: &Connection,
    dest: &str,
    path: &str,
    iface: &str,
    name: &str,
) -> PlatformResult<R>
where
    R: TryFrom<OwnedVariant>,
    R::Error: std::fmt::Display,
{
    let v: OwnedVariant = call(
        conn,
        dest,
        path,
        "org.freedesktop.DBus.Properties",
        "Get",
        &(iface, name),
    )
    .await?;
    R::try_from(v).map_err(|e| PlatformError::Backend(format!("{iface}.{name}: {e}")))
}

/// The next message of a stream (none: the connection closed).
pub async fn next_message(stream: &mut zbus::MessageStream) -> Option<zbus::Result<zbus::Message>> {
    use zbus::export::futures_core::Stream;
    std::future::poll_fn(|cx| std::pin::Pin::new(&mut *stream).poll_next(cx)).await
}

/// A D-Bus failure as a platform error: an object or peer that is no
/// longer there is a gone element (the app quit, or the widget was
/// destroyed), not a backend fault.
pub fn from_zbus(e: zbus::Error, what: &str) -> PlatformError {
    if let zbus::Error::FDO(f) = &e {
        return match f.as_ref() {
            fdo::Error::UnknownObject(_)
            | fdo::Error::ServiceUnknown(_)
            | fdo::Error::NameHasNoOwner(_)
            | fdo::Error::Disconnected(_) => PlatformError::ElementGone,
            fdo::Error::AccessDenied(m) | fdo::Error::AuthFailed(m) => {
                PlatformError::PermissionDenied(format!("{what}: {m}"))
            }
            fdo::Error::NoReply(_) | fdo::Error::Timeout(_) => {
                PlatformError::Timeout(what.to_string())
            }
            fdo::Error::UnknownMethod(m)
            | fdo::Error::UnknownInterface(m)
            | fdo::Error::UnknownProperty(m)
            | fdo::Error::NotSupported(m) => PlatformError::Unsupported(format!("{what}: {m}")),
            other => PlatformError::Backend(format!("{what}: {other}")),
        };
    }
    if let zbus::Error::MethodError(name, msg, _) = &e {
        // Error names zbus does not map (toolkits' own, or the AT-SPI
        // registry's for a defunct object).
        let name = name.as_str();
        if name.ends_with(".UnknownObject") || name.ends_with(".Defunct") {
            return PlatformError::ElementGone;
        }
        return PlatformError::Backend(format!(
            "{what}: {name}{}",
            msg.as_deref().map(|m| format!(": {m}")).unwrap_or_default()
        ));
    }
    if matches!(e, zbus::Error::InputOutput(_)) {
        return PlatformError::Backend(format!("{what}: the bus connection failed: {e}"));
    }
    PlatformError::Backend(format!("{what}: {e}"))
}

#[cfg(test)]
pub(crate) mod testing {
    //! Two connected peers over a socket pair, for fake services.

    use zbus::Connection;
    use zbus::connection::Builder;

    /// A client connection to a server built by `serve` (which is handed
    /// the server's builder to add its objects to). Call inside a runtime.
    pub async fn pair(
        serve: impl FnOnce(Builder) -> Builder,
    ) -> (Connection /* client */, Connection /* server */) {
        let (a, b) = std::os::unix::net::UnixStream::pair().expect("socket pair");
        let guid = zbus::Guid::generate();
        let server = serve(Builder::unix_stream(a).server(guid).p2p()).build();
        let client = Builder::unix_stream(b).p2p().build();
        let (server, client) = tokio::join!(server, client);
        (client.expect("client"), server.expect("server"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gone_objects_and_peers_are_gone_elements_not_faults() {
        for f in [
            fdo::Error::UnknownObject("x".into()),
            fdo::Error::ServiceUnknown("x".into()),
            fdo::Error::NameHasNoOwner("x".into()),
        ] {
            assert_eq!(
                from_zbus(zbus::Error::FDO(Box::new(f)), "GetRole"),
                PlatformError::ElementGone
            );
        }
        assert!(matches!(
            from_zbus(
                zbus::Error::FDO(Box::new(fdo::Error::AccessDenied("no".into()))),
                "x"
            ),
            PlatformError::PermissionDenied(_)
        ));
        assert!(matches!(
            from_zbus(
                zbus::Error::FDO(Box::new(fdo::Error::UnknownMethod("m".into()))),
                "x"
            ),
            PlatformError::Unsupported(_)
        ));
    }

    #[test]
    fn the_bus_thread_serves_sync_and_async_callers() {
        let bus = BusThread::start("test-bus").unwrap();
        // From plain synchronous code.
        assert_eq!(bus.block(async { Ok(41 + 1) }).unwrap(), 42);
        // From inside another runtime's task, both ways.
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let got = rt.block_on(async {
            let a = bus.run(async { Ok("async") }).await.unwrap();
            let b = bus.block(async { Ok("sync inside a task") }).unwrap();
            (a, b)
        });
        assert_eq!(got, ("async", "sync inside a task"));
        // An error comes back as itself.
        assert_eq!(
            bus.block::<()>(async { Err(PlatformError::ElementGone) }),
            Err(PlatformError::ElementGone)
        );
    }
}
