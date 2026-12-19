//! sluice, phase-1 stub.
//!
//! This binary implements no requirement. It exists so that the acceptance suite compiles,
//! starts every part of sluice the way a deployment would, reaches each listener over the TLS
//! or mutual TLS its configuration names, and fails on an assertion about behaviour. Every
//! request on every listener is answered `501 not_implemented`, and every operator command
//! exits with status 2.
//!
//! The command line (`sluice <part> --config <file>`) and the configuration layout are the
//! test seams described in `docs/design/test-seams.md`.

use std::{
    fs::File,
    io::BufReader,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use http_body_util::Full;
use hyper::{Request, Response, StatusCode, body::Bytes, server::conn::http1, service::service_fn};
use hyper_util::rt::TokioIo;
use rustls::{
    ServerConfig,
    pki_types::{CertificateDer, PrivateKeyDer},
};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;

#[derive(Parser)]
#[command(name = "sluice", about = "The narrow model gateway (phase-1 stub)")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// The core: provider keys, reservations, metering, the admin listener.
    Core(PartArgs),
    /// The key broker, on the core's side.
    Broker(PartArgs),
    /// The attempt edge, in the network of attempt VMs.
    AttemptEdge(PartArgs),
    /// The trusted edge, for plumb's review service and plow's validator.
    TrustedEdge(PartArgs),
    /// The mock provider, for tests and the rig; never in production.
    MockProvider(PartArgs),
    /// Operator commands that read the budget store.
    Ops {
        #[command(subcommand)]
        command: OpsCommand,
    },
}

#[derive(clap::Args)]
struct PartArgs {
    /// The part's configuration file (TOML).
    #[arg(long)]
    config: PathBuf,
}

#[derive(Subcommand)]
enum OpsCommand {
    /// Print the admin log as JSON lines.
    AdminLog(PartArgs),
    /// Print the request log as JSON lines.
    RequestLog(PartArgs),
    /// Run the request log retention job once.
    Retention(PartArgs),
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let config = match &cli.command {
        Command::Ops { .. } => {
            eprintln!("sluice ops: not implemented");
            std::process::exit(2);
        }
        Command::Core(a)
        | Command::Broker(a)
        | Command::AttemptEdge(a)
        | Command::TrustedEdge(a)
        | Command::MockProvider(a) => &a.config,
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(serve_all(config))
}

/// A listener the configuration names: any top-level table with a `listen` address.
struct ListenerSpec {
    name: String,
    addr: SocketAddr,
    tls: Option<TlsSpec>,
}

struct TlsSpec {
    cert: PathBuf,
    key: PathBuf,
    client_ca: Option<PathBuf>,
}

fn listeners(config_path: &Path) -> Result<Vec<ListenerSpec>> {
    let text = std::fs::read_to_string(config_path)
        .with_context(|| format!("reading {}", config_path.display()))?;
    let value: toml::Table = toml::from_str(&text).context("parsing the configuration")?;
    let base = config_path.parent().unwrap_or(Path::new("."));
    let path_of = |t: &toml::Table, k: &str| -> Option<PathBuf> {
        t.get(k).and_then(|v| v.as_str()).map(|s| base.join(s))
    };
    let mut out = Vec::new();
    for (name, v) in &value {
        let Some(t) = v.as_table() else { continue };
        let Some(listen) = t.get("listen").and_then(|v| v.as_str()) else {
            continue;
        };
        let addr: SocketAddr = listen.parse().with_context(|| format!("[{name}].listen"))?;
        let tls = match (path_of(t, "cert"), path_of(t, "key")) {
            (Some(cert), Some(key)) => Some(TlsSpec {
                cert,
                key,
                client_ca: path_of(t, "client_ca"),
            }),
            (None, None) => None,
            _ => bail!("[{name}] needs both cert and key"),
        };
        out.push(ListenerSpec {
            name: name.clone(),
            addr,
            tls,
        });
    }
    if out.is_empty() {
        bail!("the configuration names no listener");
    }
    Ok(out)
}

fn load_certs(path: &Path) -> Result<Vec<CertificateDer<'static>>> {
    let mut reader = BufReader::new(File::open(path).with_context(|| path.display().to_string())?);
    rustls_pemfile::certs(&mut reader)
        .collect::<Result<Vec<_>, _>>()
        .context("reading certificates")
}

fn load_key(path: &Path) -> Result<PrivateKeyDer<'static>> {
    let mut reader = BufReader::new(File::open(path).with_context(|| path.display().to_string())?);
    rustls_pemfile::private_key(&mut reader)?.context("no private key")
}

/// TLS for a listener. The stub serves TLS where the configuration names a certificate, but
/// does not ask for or check a client certificate even where the configuration names a
/// `client_ca`: mutual TLS is a requirement (SLUICE-ARCH-*), and the stub implements none.
fn tls_acceptor(spec: &TlsSpec) -> Result<TlsAcceptor> {
    let _not_checked_by_the_stub = &spec.client_ca;
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(load_certs(&spec.cert)?, load_key(&spec.key)?)?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(TlsAcceptor::from(Arc::new(config)))
}

async fn not_implemented(
    req: Request<hyper::body::Incoming>,
) -> Result<Response<Full<Bytes>>, std::convert::Infallible> {
    let body = serde_json::json!({
        "type": "not_implemented",
        "code": "not_implemented",
        "message": format!("sluice stub: {} {} is not implemented", req.method(), req.uri().path()),
    });
    let mut response = Response::new(Full::new(Bytes::from(body.to_string())));
    *response.status_mut() = StatusCode::NOT_IMPLEMENTED;
    response.headers_mut().insert(
        hyper::header::CONTENT_TYPE,
        hyper::header::HeaderValue::from_static("application/json"),
    );
    Ok(response)
}

async fn serve_all(config: &Path) -> Result<()> {
    let mut tasks = Vec::new();
    for spec in listeners(config)? {
        let acceptor = spec.tls.as_ref().map(tls_acceptor).transpose()?;
        let listener = TcpListener::bind(spec.addr)
            .await
            .with_context(|| format!("binding [{}] {}", spec.name, spec.addr))?;
        eprintln!("sluice stub: [{}] listening on {}", spec.name, spec.addr);
        tasks.push(tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    continue;
                };
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    let service = service_fn(not_implemented);
                    match acceptor {
                        Some(acceptor) => {
                            if let Ok(tls) = acceptor.accept(stream).await {
                                let _ = http1::Builder::new()
                                    .serve_connection(TokioIo::new(tls), service)
                                    .await;
                            }
                        }
                        None => {
                            let _ = http1::Builder::new()
                                .serve_connection(TokioIo::new(stream), service)
                                .await;
                        }
                    }
                });
            }
        }));
    }
    tokio::signal::ctrl_c().await?;
    for t in tasks {
        t.abort();
    }
    Ok(())
}
