//! One test deployment of sluice per scenario: every part as its own process of the built
//! binary, each with the configuration a deployment would give it, over the listeners and the
//! mutual TLS the requirements describe. See `docs/design/test-seams.md`.

use std::{
    collections::BTreeMap,
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use serde_json::Value;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Child,
    sync::OnceCell,
};

use crate::{
    pki::{ATTEMPT_EDGE_NAME, Pem, Pki},
    store::{PgServer, SLUICE, StoreSwitch},
};

/// The largest request body this test deployment allows (OQ-33 lets a deployment set it).
pub const MAX_BODY_BYTES: usize = 1024 * 1024;
/// The sweep age this test deployment sets (OQ-33), so that a sweep happens within a scenario.
pub const SWEEP_AFTER_SECONDS: u64 = 3;
/// The request log retention period this test deployment sets.
pub const RETENTION_DAYS: u64 = 30;
/// How long a raw request waits for its answer: longer than sluice waits for a request's body.
const ANSWER_WITHIN: Duration = Duration::from_secs(15);
/// How long a part may take to stop after SIGTERM.
const STOP_WITHIN: Duration = Duration::from_secs(30);

/// The provider key references the core holds, and the provider each key is for.
pub const PROVIDER_KEYS: &[(&str, &str)] = &[
    ("anthropic-key-a", "mock-anthropic"),
    ("anthropic-key-b", "mock-anthropic"),
    ("openai-key-a", "mock-openai"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum PartName {
    Mock,
    Core,
    Broker,
    AttemptEdge,
    TrustedEdge,
}

impl PartName {
    fn subcommand(self) -> &'static str {
        match self {
            PartName::Mock => "mock-provider",
            PartName::Core => "core",
            PartName::Broker => "broker",
            PartName::AttemptEdge => "attempt-edge",
            PartName::TrustedEdge => "trusted-edge",
        }
    }
    const ALL: [PartName; 5] = [
        PartName::Mock,
        PartName::Core,
        PartName::Broker,
        PartName::AttemptEdge,
        PartName::TrustedEdge,
    ];
}

struct Part {
    config: PathBuf,
    log: PathBuf,
    ports: Vec<u16>,
    child: Option<Child>,
}

#[derive(Clone, Copy, Debug)]
pub struct Ports {
    pub admin: u16,
    pub internal: u16,
    pub broker: u16,
    pub attempt_edge: u16,
    pub trusted_edge: u16,
    pub mock: u16,
}

pub struct Deployment {
    pub dir: tempfile::TempDir,
    pub pki: Arc<Pki>,
    pub database: String,
    pub store: StoreSwitch,
    pub ports: Ports,
    /// The provider key the core holds under each reference: random test values, never real.
    pub provider_keys: BTreeMap<String, String>,
    parts: BTreeMap<PartName, Part>,
}

static PKI: OnceCell<(tempfile::TempDir, Arc<Pki>)> = OnceCell::const_new();

pub async fn shared_pki() -> Result<Arc<Pki>> {
    let (_, pki) = PKI
        .get_or_try_init(|| async {
            let dir = tempfile::Builder::new().prefix("sluice-pki-").tempdir()?;
            let pki = Arc::new(Pki::generate(dir.path())?);
            Ok::<_, anyhow::Error>((dir, pki))
        })
        .await?;
    Ok(pki.clone())
}

/// The sluice binary under test: `SLUICE_BIN`, or the workspace's debug build.
pub fn sluice_bin() -> PathBuf {
    if let Ok(p) = std::env::var("SLUICE_BIN") {
        return PathBuf::from(p);
    }
    workspace_root().join("target/debug/sluice")
}

pub fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// A port no other part of this run was given: bound while it is picked, and never handed out
/// twice, so two listeners of one deployment, or of two scenarios, never collide.
fn free_port() -> Result<u16> {
    static GIVEN: std::sync::Mutex<Vec<u16>> = std::sync::Mutex::new(Vec::new());
    let mut given = GIVEN
        .lock()
        .map_err(|e| anyhow::anyhow!("the port registry: {e}"))?;
    for _ in 0..100 {
        let l = std::net::TcpListener::bind("127.0.0.1:0")?;
        let port = l.local_addr()?.port();
        if !given.contains(&port) {
            given.push(port);
            return Ok(port);
        }
    }
    bail!("no free port after 100 tries")
}

fn p(path: &Path) -> String {
    path.display().to_string()
}

impl Deployment {
    pub async fn start() -> Result<Self> {
        let pki = shared_pki().await?;
        let pg = PgServer::get().await?;
        let database = pg.create_database().await?;
        let store = StoreSwitch::start(pg.host.clone(), pg.port).await?;
        let dir = tempfile::Builder::new()
            .prefix("sluice-deploy-")
            .tempdir()?;
        let ports = Ports {
            admin: free_port()?,
            internal: free_port()?,
            broker: free_port()?,
            attempt_edge: free_port()?,
            trusted_edge: free_port()?,
            mock: free_port()?,
        };
        let mut provider_keys = BTreeMap::new();
        let secrets = dir.path().join("secrets");
        std::fs::create_dir_all(&secrets)?;
        for (name, _) in PROVIDER_KEYS {
            let value = format!("test-only-not-a-provider-key-{name}-{}", random_hex(16));
            std::fs::write(secrets.join(name), &value)?;
            provider_keys.insert((*name).to_string(), value);
        }
        let store_url = pg.url_for(&SLUICE, store.port, &database);
        let mut d = Self {
            dir,
            pki,
            database,
            store,
            ports,
            provider_keys,
            parts: BTreeMap::new(),
        };
        d.write_configs(&store_url, "test")?;
        for part in PartName::ALL {
            d.spawn(part).await?;
        }
        Ok(d)
    }

    pub fn core_config(&self) -> PathBuf {
        self.dir.path().join("core.toml")
    }

    fn write_configs(&mut self, store_url: &str, mode: &str) -> Result<()> {
        let pki = self.pki.clone();
        let ports = self.ports;
        let dir = self.dir.path().to_path_buf();
        let secrets = dir.join("secrets");
        let mock_url = format!("http://127.0.0.1:{}", ports.mock);
        let mut provider_keys = String::new();
        for (name, provider) in PROVIDER_KEYS {
            provider_keys.push_str(&format!(
                "[provider_keys.{name}]\nprovider = \"{provider}\"\nsecret_file = \"{}\"\n\n",
                p(&secrets.join(name))
            ));
        }
        let core = format!(
            r#"# sluice core, test deployment. Generated by the acceptance suite.
mode = "{mode}"

[admin]
listen = "127.0.0.1:{admin}"
cert = "{admin_cert}"
key = "{admin_key}"
client_ca = "{root}"
clients = ["plow-admin"]

[internal]
listen = "127.0.0.1:{internal}"
cert = "{int_cert}"
key = "{int_key}"
client_ca = "{root}"

[store]
url = "{store_url}"

[deployment]
max_body_bytes = {max_body}
month_time_zone = "UTC"
caller_key_ttl_seconds = 900
sweep_after_seconds = {sweep}
request_log_retention_days = {retention}

[mock]
enabled = true

[providers.mock-anthropic]
format = "anthropic"
base_url = "{mock_url}"

[providers.mock-openai]
format = "openai"
base_url = "{mock_url}"

{provider_keys}[attempt_edges.{edge}]
client_cn = "attempt-edge:{edge}"

[trusted_edge]
client_cn = "trusted-edge"
callers = ["plow-core", "plumb-review", "trusted-repo"]
"#,
            admin = ports.admin,
            admin_cert = p(&pki.core_admin_server.cert),
            admin_key = p(&pki.core_admin_server.key),
            root = p(&pki.root.cert),
            internal = ports.internal,
            int_cert = p(&pki.core_internal_server.cert),
            int_key = p(&pki.core_internal_server.key),
            max_body = MAX_BODY_BYTES,
            sweep = SWEEP_AFTER_SECONDS,
            retention = RETENTION_DAYS,
            edge = ATTEMPT_EDGE_NAME,
        );
        let client_block = |section: &str, url: String, client: &Pem| {
            format!(
                "[{section}]\nurl = \"{url}\"\nca = \"{}\"\ncert = \"{}\"\nkey = \"{}\"\n",
                p(&pki.root.cert),
                p(&client.cert),
                p(&client.key)
            )
        };
        let core_url = format!("https://127.0.0.1:{}", ports.internal);
        let broker_url = format!("https://127.0.0.1:{}", ports.broker);
        let broker = format!(
            "[broker]\nlisten = \"127.0.0.1:{}\"\ncert = \"{}\"\nkey = \"{}\"\nclient_ca = \"{}\"\n\n{}",
            ports.broker,
            p(&pki.broker_server.cert),
            p(&pki.broker_server.key),
            p(&pki.root.cert),
            client_block("core", core_url.clone(), &pki.broker_client),
        );
        let attempt_edge = format!(
            "name = \"{edge}\"\nmax_body_bytes = {max}\n\n[edge]\nlisten = \"127.0.0.1:{port}\"\ncert = \"{cert}\"\nkey = \"{key}\"\n\n{broker}\n{core}",
            edge = ATTEMPT_EDGE_NAME,
            max = MAX_BODY_BYTES,
            port = ports.attempt_edge,
            cert = p(&pki.attempt_edge_server.cert),
            key = p(&pki.attempt_edge_server.key),
            broker = client_block("broker", broker_url.clone(), &pki.attempt_edge_client),
            core = client_block("core", core_url.clone(), &pki.attempt_edge_client),
        );
        let trusted_edge = format!(
            "max_body_bytes = {max}\n\n[edge]\nlisten = \"127.0.0.1:{port}\"\ncert = \"{cert}\"\nkey = \"{key}\"\nclient_ca = \"{root}\"\n\n{broker}\n{core}",
            max = MAX_BODY_BYTES,
            port = ports.trusted_edge,
            cert = p(&pki.trusted_edge_server.cert),
            key = p(&pki.trusted_edge_server.key),
            root = p(&pki.root.cert),
            broker = client_block("broker", broker_url, &pki.trusted_edge_client),
            core = client_block("core", core_url, &pki.trusted_edge_client),
        );
        let mock = format!("[mock]\nlisten = \"127.0.0.1:{}\"\n", ports.mock);
        let files = [
            (
                PartName::Core,
                "core.toml",
                core,
                vec![ports.admin, ports.internal],
            ),
            (PartName::Broker, "broker.toml", broker, vec![ports.broker]),
            (
                PartName::AttemptEdge,
                "attempt-edge.toml",
                attempt_edge,
                vec![ports.attempt_edge],
            ),
            (
                PartName::TrustedEdge,
                "trusted-edge.toml",
                trusted_edge,
                vec![ports.trusted_edge],
            ),
            (PartName::Mock, "mock.toml", mock, vec![ports.mock]),
        ];
        for (name, file, text, ports) in files {
            let config = dir.join(file);
            std::fs::write(&config, text)?;
            let log = dir.join(format!("{}.log", name.subcommand()));
            self.parts.insert(
                name,
                Part {
                    config,
                    log,
                    ports,
                    child: None,
                },
            );
        }
        Ok(())
    }

    fn command(&self, part: PartName) -> Result<tokio::process::Command> {
        let p = self.parts.get(&part).context("unknown part")?;
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&p.log)?;
        let mut cmd = tokio::process::Command::new(sluice_bin());
        cmd.arg(part.subcommand())
            .arg("--config")
            .arg(&p.config)
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log)
            .kill_on_drop(true);
        Ok(cmd)
    }

    /// Start one part and wait until every listener it names accepts connections.
    pub async fn spawn(&mut self, part: PartName) -> Result<()> {
        let bin = sluice_bin();
        if !bin.exists() {
            bail!(
                "the sluice binary {} does not exist; build it with `cargo build -p sluice`",
                bin.display()
            );
        }
        let mut child = self.command(part)?.spawn()?;
        let ports = self
            .parts
            .get(&part)
            .map(|p| p.ports.clone())
            .unwrap_or_default();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        for port in ports {
            loop {
                if tokio::net::TcpStream::connect(("127.0.0.1", port))
                    .await
                    .is_ok()
                {
                    break;
                }
                if let Some(status) = child.try_wait()? {
                    bail!(
                        "sluice {} exited with {status} before it listened on {port}:\n{}",
                        part.subcommand(),
                        self.log(part)
                    );
                }
                if tokio::time::Instant::now() > deadline {
                    bail!(
                        "sluice {} did not listen on {port} within 20 s:\n{}",
                        part.subcommand(),
                        self.log(part)
                    );
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
        if let Some(p) = self.parts.get_mut(&part) {
            p.child = Some(child);
        }
        Ok(())
    }

    /// Kill a part at once (SIGKILL), as a crash would.
    pub async fn kill(&mut self, part: PartName) -> Result<()> {
        if let Some(p) = self.parts.get_mut(&part)
            && let Some(mut child) = p.child.take()
        {
            child.kill().await?;
            child.wait().await?;
        }
        Ok(())
    }

    /// Stop every part as a deployment does, with SIGTERM, and wait for it to exit. A part that
    /// exits by itself also writes its coverage counters; one that is killed loses them.
    #[expect(
        clippy::print_stderr,
        reason = "a part that does not stop is worth telling whoever runs the suite"
    )]
    pub async fn stop(&mut self) {
        let mut stopping = Vec::new();
        for (name, part) in &mut self.parts {
            let Some(child) = part.child.take() else {
                continue;
            };
            let pid = child
                .id()
                .and_then(|id| i32::try_from(id).ok())
                .and_then(rustix::process::Pid::from_raw);
            if let Some(pid) = pid {
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "a part that is gone already needs no signal"
                )]
                let _ = rustix::process::kill_process(pid, rustix::process::Signal::TERM);
            }
            stopping.push((*name, child));
        }
        for (name, mut child) in stopping {
            if tokio::time::timeout(STOP_WITHIN, child.wait())
                .await
                .is_err()
            {
                eprintln!(
                    "sluice {} was still running {} s after SIGTERM; killing it",
                    name.subcommand(),
                    STOP_WITHIN.as_secs()
                );
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "what is left is to leave it to the end of the run"
                )]
                let _ = child.kill().await;
            }
        }
    }

    pub async fn restart(&mut self, part: PartName) -> Result<()> {
        self.kill(part).await?;
        self.spawn(part).await
    }

    /// Everything a part wrote to stdout and stderr so far.
    pub fn log(&self, part: PartName) -> String {
        self.parts
            .get(&part)
            .and_then(|p| std::fs::read_to_string(&p.log).ok())
            .unwrap_or_default()
    }

    /// Start a core with a production configuration and the mock enabled, and wait for it to
    /// exit. Returns the exit status (None if it was still running after `wait`) and its output.
    pub async fn start_production_core_with_mock(
        &mut self,
        wait: Duration,
    ) -> Result<(Option<std::process::ExitStatus>, String, bool)> {
        let core = std::fs::read_to_string(self.core_config())?;
        let prod = core.replacen("mode = \"test\"", "mode = \"production\"", 1);
        let admin = free_port()?;
        let internal = free_port()?;
        let prod = prod
            .replace(
                &format!("127.0.0.1:{}", self.ports.admin),
                &format!("127.0.0.1:{admin}"),
            )
            .replace(
                &format!("127.0.0.1:{}", self.ports.internal),
                &format!("127.0.0.1:{internal}"),
            );
        let config = self.dir.path().join("core-2.toml");
        std::fs::write(&config, prod)?;
        let output = tokio::process::Command::new(sluice_bin())
            .arg("core")
            .arg("--config")
            .arg(&config)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let mut child = output;
        let status = tokio::time::timeout(wait, child.wait())
            .await
            .ok()
            .transpose()?;
        let listening = tokio::net::TcpStream::connect(("127.0.0.1", admin))
            .await
            .is_ok()
            || tokio::net::TcpStream::connect(("127.0.0.1", internal))
                .await
                .is_ok();
        if status.is_none() {
            child.kill().await?;
        }
        let out = child.wait_with_output().await?;
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        Ok((status, text, listening))
    }

    /// Run an operator command (`sluice ops <command> --config core.toml`) and read its
    /// JSON-lines output.
    pub async fn ops(&self, command: &str) -> Result<Vec<Value>> {
        let out = tokio::process::Command::new(sluice_bin())
            .args(["ops", command, "--config"])
            .arg(self.core_config())
            .output()
            .await?;
        if !out.status.success() {
            bail!(
                "`sluice ops {command}` exited with {}: {}",
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).with_context(|| format!("not JSON: {l}")))
            .collect()
    }

    /// Open a TLS connection to `addr` with `identity` (or none), send one request, and report
    /// what came back. The report starts with `ANSWERED` when the listener read the request.
    pub async fn raw_request(
        &self,
        addr: SocketAddr,
        identity: Option<&Pem>,
        request: &str,
    ) -> Result<String> {
        let config = rustls_client_config(&self.pki.root.cert_pem, identity)?;
        raw_request_of(Arc::new(config), addr, request).await
    }

    pub fn admin_base(&self) -> String {
        format!("https://127.0.0.1:{}", self.ports.admin)
    }
    pub fn attempt_edge_base(&self) -> String {
        format!("https://127.0.0.1:{}", self.ports.attempt_edge)
    }
    pub fn trusted_edge_base(&self) -> String {
        format!("https://127.0.0.1:{}", self.ports.trusted_edge)
    }
    pub fn mock_base(&self) -> String {
        format!("http://127.0.0.1:{}", self.ports.mock)
    }
    pub fn trusted_edge_addr(&self) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], self.ports.trusted_edge))
    }
    pub fn admin_addr(&self) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], self.ports.admin))
    }
    pub fn internal_addr(&self) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], self.ports.internal))
    }

    /// Everything every part has logged so far.
    pub fn logs(&self) -> String {
        self.parts.keys().map(|p| self.log(*p)).collect()
    }

    /// The admin client: plow, with its admin client certificate.
    pub fn admin_client(&self) -> Result<reqwest::Client> {
        https_client(&self.pki.root.cert_pem, Some(&self.pki.admin_client), None)
    }

    /// A client inside an attempt VM, at the given source address. It trusts the attempt
    /// edge's server certificate and holds no client certificate and no key.
    pub fn vm_client(&self, source: IpAddr) -> Result<reqwest::Client> {
        https_client(&self.pki.root.cert_pem, None, Some(source))
    }

    /// A caller of the trusted edge, with the given client certificate.
    pub fn trusted_client(&self, identity: Option<&Pem>) -> Result<reqwest::Client> {
        https_client(&self.pki.root.cert_pem, identity, None)
    }
}

/// As `Deployment::raw_request`, for a client that keeps its configuration, and with it the TLS
/// sessions it may take up again.
pub async fn raw_request_of(
    client: Arc<rustls::ClientConfig>,
    addr: SocketAddr,
    request: &str,
) -> Result<String> {
    let connector = tokio_rustls::TlsConnector::from(client);
    let tcp = tokio::net::TcpStream::connect(addr).await?;
    let name = rustls::pki_types::ServerName::try_from("localhost")?;
    let mut tls = match connector.connect(name, tcp).await {
        Ok(t) => t,
        Err(e) => return Ok(format!("refused in the handshake: {e}")),
    };
    if let Err(e) = tls.write_all(request.as_bytes()).await {
        return Ok(format!("refused before the request was read: {e}"));
    }
    let mut buf = Vec::new();
    Ok(
        match tokio::time::timeout(ANSWER_WITHIN, tls.read_to_end(&mut buf)).await {
            Ok(Err(e)) if buf.is_empty() => format!("refused before the request was read: {e}"),
            Ok(_) if buf.is_empty() => "closed with no answer".into(),
            Ok(_) => format!(
                "ANSWERED: {}",
                String::from_utf8_lossy(&buf[..buf.len().min(1000)])
            ),
            Err(_) => "ANSWERED: nothing, but the connection stayed open".into(),
        },
    )
}

pub fn random_hex(bytes: usize) -> String {
    use std::{
        collections::hash_map::RandomState,
        hash::{BuildHasher, Hasher},
    };
    let mut out = String::new();
    while out.len() < bytes * 2 {
        let mut h = RandomState::new().build_hasher();
        h.write_usize(out.len());
        out.push_str(&format!("{:016x}", h.finish()));
    }
    out.truncate(bytes * 2);
    out
}

/// A rustls client configuration that trusts `root_pem` only and presents `identity`.
pub fn rustls_client_config(
    root_pem: &str,
    identity: Option<&Pem>,
) -> Result<rustls::ClientConfig> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut roots = rustls::RootCertStore::empty();
    for c in rustls_pemfile::certs(&mut root_pem.as_bytes()) {
        roots.add(c?)?;
    }
    let builder = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots);
    let mut config = match identity {
        Some(id) => {
            let certs = rustls_pemfile::certs(&mut id.cert_pem.as_bytes())
                .collect::<Result<Vec<_>, _>>()?;
            let key = rustls_pemfile::private_key(&mut id.key_pem.as_bytes())?
                .context("no private key")?;
            builder.with_client_auth_cert(certs, key)?
        }
        None => builder.with_no_client_auth(),
    };
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(config)
}

fn https_client(
    root_pem: &str,
    identity: Option<&Pem>,
    source: Option<IpAddr>,
) -> Result<reqwest::Client> {
    let mut builder = reqwest::Client::builder()
        .tls_backend_preconfigured(rustls_client_config(root_pem, identity)?)
        .timeout(Duration::from_secs(30))
        .pool_max_idle_per_host(0);
    if let Some(source) = source {
        builder = builder.local_address(source);
    }
    Ok(builder.build()?)
}

/// A plain HTTP client, for the mock provider's control API.
pub fn plain_client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()?)
}
