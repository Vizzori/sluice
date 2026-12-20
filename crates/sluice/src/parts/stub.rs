//! The parts that are not implemented yet. A stub starts the way its part will, opens the
//! listeners its configuration names, and answers every request `501 not_implemented`. It asks
//! for no client certificate.

use std::{path::Path, time::Duration};

use anyhow::{Context, Result, bail};
use http_body_util::BodyExt;
use hyper::{Request, Response, StatusCode, body::Incoming};
use serde_json::json;
use tokio::task::JoinSet;

use crate::{
    kernel::log,
    net::{
        http::{Body, Listener, Peer, json_response, stop_signal},
        tls,
    },
};

/// Every table of a part's configuration that can be a listener.
const LISTENERS: [&str; 3] = ["broker", "edge", "mock"];
/// How long a stub reads a request it will refuse.
const READ_WITHIN: Duration = Duration::from_secs(10);

pub async fn run(config_path: &Path) -> Result<()> {
    let text = std::fs::read_to_string(config_path)
        .with_context(|| format!("reading {}", config_path.display()))?;
    let config: toml::Table = toml::from_str(&text)?;
    let base = config_path.parent().unwrap_or(Path::new("."));
    let mut tasks = JoinSet::new();
    let stop = stop_signal()?;
    for name in LISTENERS {
        let table = config.get(name).and_then(toml::Value::as_table);
        let field = |f: &str| table.and_then(|t| t.get(f)).and_then(toml::Value::as_str);
        let Some(listen) = field("listen") else {
            continue;
        };
        let tls = match (field("cert"), field("key")) {
            (Some(cert), Some(key)) => {
                Some(tls::acceptor(&base.join(cert), &base.join(key), None)?)
            }
            (None, None) => None,
            _ => bail!("[{name}] needs both cert and key"),
        };
        warn(name);
        let listener = Listener::bind(name, listen, tls).await?;
        tasks.spawn(listener.serve(stop.clone(), not_implemented));
    }
    if tasks.is_empty() {
        bail!("the configuration names no listener");
    }
    tasks.join_all().await;
    Ok(())
}

/// Say at the start that `listener` is a stub's, so that nobody takes it for a working gateway.
pub fn warn(listener: &str) {
    log::warn(
        "this part is a stub: it answers every request 501",
        json!({"listener": listener}),
    );
}

pub async fn not_implemented(mut request: Request<Incoming>, _: Peer) -> Response<Body> {
    // A caller that is still sending would see a broken connection in place of the answer.
    let rest = async { while let Some(Ok(_)) = request.body_mut().frame().await {} };
    #[expect(
        clippy::let_underscore_must_use,
        reason = "read to its end or not, the request gets the same answer"
    )]
    let _ = tokio::time::timeout(READ_WITHIN, rest).await;
    json_response(
        StatusCode::NOT_IMPLEMENTED,
        &json!({
            "type": "not_implemented",
            "code": "not_implemented",
            "message": format!("{} {} is not implemented", request.method(), request.uri().path()),
        }),
    )
}
