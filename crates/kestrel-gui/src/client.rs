//! Bridge between the GTK main loop and the async D-Bus client: calls run
//! on a small tokio runtime, results come back on the GTK thread.

use kestrel_core::client::DaemonProxy;
use std::future::Future;
use std::sync::OnceLock;
use tokio::runtime::Runtime;
use tokio::sync::OnceCell;

fn rt() -> &'static Runtime {
    static RT: OnceLock<Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("tokio runtime")
    })
}

async fn proxy() -> zbus::Result<DaemonProxy<'static>> {
    static P: OnceCell<DaemonProxy<'static>> = OnceCell::const_new();
    P.get_or_try_init(|| async {
        let conn = zbus::Connection::system().await?;
        DaemonProxy::new(&conn).await
    })
    .await
    .cloned()
}

/// Human-readable D-Bus error (drops the error-name prefix).
fn pretty(e: zbus::Error) -> String {
    match e {
        zbus::Error::MethodError(_, Some(msg), _) => msg,
        zbus::Error::FDO(f) => {
            let s = f.to_string();
            s.split_once(": ").map(|(_, m)| m.to_string()).unwrap_or(s)
        }
        other => other.to_string(),
    }
}

/// Run `f` against the daemon and deliver the result to `done` on the GTK thread.
pub fn call<T, F, Fut>(f: F, done: impl FnOnce(Result<T, String>) + 'static)
where
    T: Send + 'static,
    F: FnOnce(DaemonProxy<'static>) -> Fut + Send + 'static,
    Fut: Future<Output = zbus::Result<T>> + Send + 'static,
{
    let (tx, rx) = async_channel::bounded(1);
    rt().spawn(async move {
        let r = match proxy().await {
            Ok(p) => f(p).await.map_err(pretty),
            Err(e) => Err(pretty(e)),
        };
        let _ = tx.send(r).await;
    });
    gtk::glib::spawn_future_local(async move {
        if let Ok(r) = rx.recv().await {
            done(r);
        }
    });
}
