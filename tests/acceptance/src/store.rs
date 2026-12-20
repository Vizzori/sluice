//! The budget store: a real Postgres in a container, one database per scenario, and a TCP
//! switch between sluice and Postgres with which a scenario makes the store unreachable.

use std::{
    process::Command,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, bail};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::OnceCell,
    task::AbortHandle,
};
use tokio_postgres::{Client, NoTls};

/// A role of the run's Postgres server.
pub struct Role {
    name: &'static str,
    password: &'static str,
}

/// The role that owns sluice's budget store.
pub const SLUICE: Role = Role {
    name: "sluice",
    password: "sluice-test-only",
};
/// plow's role, which has no business in the budget store.
pub const PLOW: Role = Role {
    name: "plow",
    password: "plow-test-only",
};

/// The Postgres server of the run.
pub struct PgServer {
    pub host: String,
    pub port: u16,
    superuser_url: String,
    container: Option<String>,
}

static SERVER: OnceCell<PgServer> = OnceCell::const_new();
static DB_SEQ: AtomicU64 = AtomicU64::new(0);

const IMAGE: &str = "postgres:16-alpine";

impl PgServer {
    /// The server of the run: `SLUICE_TEST_DATABASE_URL` (a superuser URL, as a CI service
    /// container gives it), or else a container this run starts and removes.
    pub async fn get() -> Result<&'static PgServer> {
        SERVER.get_or_try_init(Self::start).await
    }

    async fn start() -> Result<PgServer> {
        let server = match std::env::var("SLUICE_TEST_DATABASE_URL") {
            Ok(url) => {
                let config: tokio_postgres::Config = url.parse()?;
                let host = match config.get_hosts().first() {
                    Some(tokio_postgres::config::Host::Tcp(h)) => h.clone(),
                    _ => "127.0.0.1".to_string(),
                };
                let port = config.get_ports().first().copied().unwrap_or(5432);
                PgServer {
                    host,
                    port,
                    superuser_url: url,
                    container: None,
                }
            }
            Err(_) => Self::start_container()?,
        };
        server.wait_ready().await?;
        server.prepare_roles().await?;
        Ok(server)
    }

    fn start_container() -> Result<PgServer> {
        let name = format!("sluice-acceptance-pg-{}", std::process::id());
        let out = Command::new("docker")
            .args([
                "run",
                "--rm",
                "-d",
                "--name",
                &name,
                "-e",
                "POSTGRES_PASSWORD=postgres-test-only",
                "-p",
                "127.0.0.1::5432",
                IMAGE,
                "-c",
                "max_connections=500",
            ])
            .output()
            .context("starting the Postgres container (is Docker running?)")?;
        if !out.status.success() {
            bail!(
                "docker run failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
        let port = Command::new("docker")
            .args(["port", &name, "5432/tcp"])
            .output()?;
        let port = String::from_utf8_lossy(&port.stdout);
        let port: u16 = port
            .lines()
            .next()
            .and_then(|l| l.rsplit(':').next())
            .context("no port mapped for Postgres")?
            .trim()
            .parse()?;
        Ok(PgServer {
            host: "127.0.0.1".to_string(),
            port,
            superuser_url: format!(
                "postgres://postgres:postgres-test-only@127.0.0.1:{port}/postgres"
            ),
            container: Some(name),
        })
    }

    async fn wait_ready(&self) -> Result<()> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        loop {
            match self.superuser().await {
                Ok(c) if c.simple_query("SELECT 1").await.is_ok() => return Ok(()),
                _ if tokio::time::Instant::now() > deadline => {
                    bail!("Postgres did not become ready within 60 s")
                }
                _ => tokio::time::sleep(Duration::from_millis(300)).await,
            }
        }
    }

    pub async fn superuser(&self) -> Result<Client> {
        connect(&self.superuser_url).await
    }

    async fn prepare_roles(&self) -> Result<()> {
        let c = self.superuser().await?;
        for Role {
            name: role,
            password,
        } in [SLUICE, PLOW]
        {
            let exists = c
                .query_opt("SELECT 1 FROM pg_roles WHERE rolname = $1", &[&role])
                .await?
                .is_some();
            if !exists {
                c.batch_execute(&format!("CREATE ROLE {role} LOGIN PASSWORD '{password}'"))
                    .await?;
            }
        }
        Ok(())
    }

    /// A fresh database for one scenario, owned by sluice's role.
    pub async fn create_database(&self) -> Result<String> {
        let name = format!(
            "sluice_s{}_{}",
            std::process::id(),
            DB_SEQ.fetch_add(1, Ordering::SeqCst)
        );
        let c = self.superuser().await?;
        c.batch_execute(&format!("CREATE DATABASE {name} OWNER {}", SLUICE.name))
            .await?;
        Ok(name)
    }

    pub fn url_for(&self, role: &Role, port: u16, db: &str) -> String {
        let Role { name, password } = role;
        format!("postgres://{name}:{password}@{}:{port}/{db}", self.host)
    }

    /// Connect to a scenario's database directly, as plow's role.
    pub async fn connect_as_plow(&self, db: &str) -> Result<Client> {
        connect(&self.url_for(&PLOW, self.port, db)).await
    }

    /// Connect to a scenario's database directly, as sluice's own role.
    pub async fn connect_as_sluice(&self, db: &str) -> Result<Client> {
        connect(&self.url_for(&SLUICE, self.port, db)).await
    }

    /// Every row of every table in a scenario's database, as text, one line per row.
    pub async fn dump(&self, db: &str) -> Result<String> {
        let c = self.connect_as_sluice(db).await?;
        let tables = c
            .query(
                "SELECT quote_ident(schemaname) || '.' || quote_ident(tablename) FROM pg_catalog.pg_tables \
                 WHERE schemaname NOT IN ('pg_catalog', 'information_schema')",
                &[],
            )
            .await?;
        let mut out = String::new();
        for t in &tables {
            let table: String = t.get(0);
            for row in c
                .query(&format!("SELECT t::text FROM {table} t"), &[])
                .await?
            {
                out.push_str(&format!("{table}: {}\n", row.get::<_, String>(0)));
            }
        }
        Ok(out)
    }

    /// Remove the container this run started, if any.
    pub fn shutdown() {
        if let Some(server) = SERVER.get()
            && let Some(name) = &server.container
        {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a container that stays behind fails no scenario"
            )]
            let _ = Command::new("docker").args(["rm", "-f", name]).output();
        }
    }
}

async fn connect(url: &str) -> Result<Client> {
    let (client, connection) = tokio_postgres::connect(url, NoTls).await?;
    tokio::spawn(async move {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the client the connection belongs to reports its end"
        )]
        let _ = connection.await;
    });
    Ok(client)
}

/// A TCP switch in front of Postgres. While it is cut, open connections are closed and new
/// ones are closed as soon as they are accepted: the budget store cannot be reached.
pub struct StoreSwitch {
    pub port: u16,
    cut: Arc<AtomicBool>,
    connections: Arc<Mutex<Vec<AbortHandle>>>,
    accept: AbortHandle,
}

impl StoreSwitch {
    pub async fn start(upstream_host: String, upstream_port: u16) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let cut = Arc::new(AtomicBool::new(false));
        let connections: Arc<Mutex<Vec<AbortHandle>>> = Arc::default();
        let (cut2, conns2) = (cut.clone(), connections.clone());
        let accept = tokio::spawn(async move {
            loop {
                let Ok((mut inbound, _)) = listener.accept().await else {
                    continue;
                };
                if cut2.load(Ordering::SeqCst) {
                    drop(inbound);
                    continue;
                }
                let upstream = format!("{upstream_host}:{upstream_port}");
                let handle = tokio::spawn(async move {
                    if let Ok(mut outbound) = TcpStream::connect(upstream).await {
                        #[expect(
                            clippy::let_underscore_must_use,
                            reason = "cutting the connection is what the switch is for"
                        )]
                        let _ = tokio::io::copy_bidirectional(&mut inbound, &mut outbound).await;
                    }
                })
                .abort_handle();
                if let Ok(mut list) = conns2.lock() {
                    list.retain(|h| !h.is_finished());
                    list.push(handle);
                }
            }
        })
        .abort_handle();
        Ok(Self {
            port,
            cut,
            connections,
            accept,
        })
    }

    pub fn cut(&self) {
        self.cut.store(true, Ordering::SeqCst);
        if let Ok(mut list) = self.connections.lock() {
            for h in list.drain(..) {
                h.abort();
            }
        }
    }

    pub fn restore(&self) {
        self.cut.store(false, Ordering::SeqCst);
    }

    pub fn is_cut(&self) -> bool {
        self.cut.load(Ordering::SeqCst)
    }
}

impl Drop for StoreSwitch {
    fn drop(&mut self) {
        self.accept.abort();
        self.cut();
    }
}
