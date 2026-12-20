//! What every part's listeners share: accepting connections, answering with the contract's
//! refusals, and stopping in an orderly way.

use std::{net::SocketAddr, time::Duration};

use anyhow::{Context, Result};
use http_body_util::Full;
use hyper::{
    Request, Response, StatusCode,
    body::{Bytes, Incoming},
    header::{CONTENT_TYPE, HeaderValue},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::{
    rt::{TokioIo, TokioTimer},
    server::graceful::{GracefulShutdown, Watcher},
};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::{TcpListener, TcpStream},
    signal::unix::{SignalKind, signal},
    sync::watch,
};
use tokio_rustls::TlsAcceptor;

use super::tls;
use crate::kernel::log;

pub type Body = Full<Bytes>;

/// How long a client may take over the TLS handshake, and over the head of a request.
const HANDSHAKE_WITHIN: Duration = Duration::from_secs(10);
const REQUEST_HEAD_WITHIN: Duration = Duration::from_secs(30);
/// How long requests in flight may go on after the part was told to stop.
const DRAIN_WITHIN: Duration = Duration::from_secs(20);

/// A refusal of the contract: its stable code, and a message for a person.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    pub code: Code,
    pub message: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Code {
    RequestRefused,
    BudgetExceeded,
    StoreUnavailable,
    TeamUnknown,
    AttemptUnknown,
    AttemptExists,
    AttemptClosed,
    RouteUnknown,
}

impl Code {
    pub fn as_str(self) -> &'static str {
        match self {
            Code::RequestRefused => "request_refused",
            Code::BudgetExceeded => "budget_exceeded",
            Code::StoreUnavailable => "store_unavailable",
            Code::TeamUnknown => "team_unknown",
            Code::AttemptUnknown => "attempt_unknown",
            Code::AttemptExists => "attempt_exists",
            Code::AttemptClosed => "attempt_closed",
            Code::RouteUnknown => "route_unknown",
        }
    }

    pub fn status(self) -> StatusCode {
        match self {
            Code::RequestRefused => StatusCode::BAD_REQUEST,
            Code::BudgetExceeded => StatusCode::UNPROCESSABLE_ENTITY,
            Code::StoreUnavailable => StatusCode::SERVICE_UNAVAILABLE,
            Code::TeamUnknown | Code::AttemptUnknown | Code::RouteUnknown => StatusCode::NOT_FOUND,
            Code::AttemptExists | Code::AttemptClosed => StatusCode::CONFLICT,
        }
    }

    /// The class of the error, as harnesses read it from a model gateway.
    fn class(self) -> &'static str {
        match self {
            Code::RequestRefused => "invalid_request_error",
            Code::BudgetExceeded => "budget_exceeded",
            Code::StoreUnavailable => "unavailable_error",
            Code::TeamUnknown | Code::AttemptUnknown | Code::RouteUnknown => "not_found_error",
            Code::AttemptExists | Code::AttemptClosed => "conflict_error",
        }
    }
}

impl Refusal {
    pub fn new(code: Code, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn response(&self) -> Response<Body> {
        json_response(
            self.code.status(),
            &json!({
                "type": self.code.class(),
                "code": self.code.as_str(),
                "message": self.message,
            }),
        )
    }
}

pub fn json_response(status: StatusCode, body: &Value) -> Response<Body> {
    let mut response = Response::new(Full::new(Bytes::from(body.to_string())));
    *response.status_mut() = status;
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    response
}

pub fn empty_response(status: StatusCode) -> Response<Body> {
    let mut response = Response::new(Full::default());
    *response.status_mut() = status;
    response
}

/// Who sent a request.
#[derive(Clone, Debug)]
pub struct Peer {
    /// The common name of the client certificate, on a mutual TLS listener.
    pub name: Option<String>,
}

pub struct Listener {
    name: &'static str,
    tcp: TcpListener,
    tls: Option<TlsAcceptor>,
}

impl Listener {
    pub async fn bind(name: &'static str, listen: &str, tls: Option<TlsAcceptor>) -> Result<Self> {
        let address: SocketAddr = listen
            .parse()
            .with_context(|| format!("[{name}] listen = {listen:?}"))?;
        let tcp = TcpListener::bind(address)
            .await
            .with_context(|| format!("opening [{name}] on {address}"))?;
        log::info("listening", json!({"listener": name, "address": listen}));
        Ok(Self { name, tcp, tls })
    }

    /// Answer requests with `handler` until `stop` says to stop, then let the ones in flight end.
    pub async fn serve<H, F>(self, mut stop: watch::Receiver<bool>, handler: H)
    where
        H: Fn(Request<Incoming>, Peer) -> F + Clone + Send + 'static,
        F: Future<Output = Response<Body>> + Send + 'static,
    {
        let graceful = GracefulShutdown::new();
        loop {
            let accepted = tokio::select! {
                accepted = self.tcp.accept() => accepted,
                _ = stop.wait_for(|stopped| *stopped) => break,
            };
            match accepted {
                Ok((stream, _)) => {
                    let connection = connection(
                        stream,
                        self.tls.clone(),
                        graceful.watcher(),
                        handler.clone(),
                    );
                    tokio::spawn(connection);
                }
                Err(e) => {
                    // Out of file descriptors, most likely: give the open connections time.
                    log::error(
                        "cannot accept a connection",
                        json!({"listener": self.name, "error": e.to_string()}),
                    );
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
        }
        drop(self.tcp);
        if tokio::time::timeout(DRAIN_WITHIN, graceful.shutdown())
            .await
            .is_err()
        {
            log::warn(
                "requests still in flight were cut off",
                json!({"listener": self.name}),
            );
        }
    }
}

async fn connection<H, F>(stream: TcpStream, tls: Option<TlsAcceptor>, watcher: Watcher, handler: H)
where
    H: Fn(Request<Incoming>, Peer) -> F + Send + 'static,
    F: Future<Output = Response<Body>> + Send + 'static,
{
    #[expect(
        clippy::let_underscore_must_use,
        reason = "without it the connection is slower, not wrong"
    )]
    let _ = stream.set_nodelay(true);
    let Some(acceptor) = tls else {
        return requests(stream, Peer { name: None }, watcher, handler).await;
    };
    // Whoever does not complete the handshake gets no answer at all.
    if let Ok(Ok(stream)) = tokio::time::timeout(HANDSHAKE_WITHIN, acceptor.accept(stream)).await {
        let certificate = stream
            .get_ref()
            .1
            .peer_certificates()
            .and_then(<[_]>::first);
        let name = certificate.and_then(tls::common_name);
        requests(stream, Peer { name }, watcher, handler).await;
    }
}

async fn requests<S, H, F>(stream: S, peer: Peer, watcher: Watcher, handler: H)
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    H: Fn(Request<Incoming>, Peer) -> F + Send + 'static,
    F: Future<Output = Response<Body>> + Send + 'static,
{
    let service = service_fn(move |request| {
        let answer = handler(request, peer.clone());
        async move { Ok::<_, std::convert::Infallible>(answer.await) }
    });
    let connection = http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(REQUEST_HEAD_WITHIN)
        .serve_connection(TokioIo::new(stream), service);
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the client closing its side is how most connections end"
    )]
    let _ = watcher.watch(connection).await;
}

/// Turns true when the part is told to stop: SIGTERM from the deployment, SIGINT from a person.
pub fn stop_signal() -> Result<watch::Receiver<bool>> {
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let (stop, stopped) = watch::channel(false);
    tokio::spawn(async move {
        tokio::select! {
            _ = terminate.recv() => {}
            _ = interrupt.recv() => {}
        }
        log::info("stopping", json!({}));
        #[expect(
            clippy::let_underscore_must_use,
            reason = "with no listener left there is nobody to tell"
        )]
        let _ = stop.send(true);
    });
    Ok(stopped)
}
