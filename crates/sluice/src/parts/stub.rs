//! The parts that are not implemented yet. A stub starts the way its part will, opens the
//! listeners its configuration names, and answers every request `501 not_implemented`. It asks
//! for no client certificate.

use std::path::Path;

use anyhow::{Context, Result, bail};
use hyper::{Request, Response, StatusCode, body::Incoming};
use serde_json::json;
use tokio::task::JoinSet;

use crate::net::{
    http::{Body, Listener, Peer, json_response, stop_signal},
    tls,
};

/// Every table of a part's configuration that can be a listener.
const LISTENERS: [&str; 3] = ["broker", "edge", "mock"];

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
        let listener = Listener::bind(name, listen, tls).await?;
        tasks.spawn(listener.serve(stop.clone(), not_implemented));
    }
    if tasks.is_empty() {
        bail!("the configuration names no listener");
    }
    tasks.join_all().await;
    Ok(())
}

pub async fn not_implemented(request: Request<Incoming>, _: Peer) -> Response<Body> {
    json_response(
        StatusCode::NOT_IMPLEMENTED,
        &json!({
            "type": "not_implemented",
            "code": "not_implemented",
            "message": format!("{} {} is not implemented", request.method(), request.uri().path()),
        }),
    )
}
