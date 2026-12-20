//! Test certificates. The suite makes its own private certificate authority for sluice's parts
//! and the admin client (the "sluice root" of SLUICE-ARCH-KEYS-IN-CORE), a second authority that
//! sluice must never trust, and every leaf certificate the deployment needs. Nothing here is a
//! real credential; every key is generated for one run and lives only in a temporary directory.

use std::{
    net::{IpAddr, Ipv4Addr},
    path::{Path, PathBuf},
};

use anyhow::Result;
use rcgen::{
    BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair,
    KeyUsagePurpose, SanType,
};
use time::{Duration, OffsetDateTime};

/// One certificate with its private key, written as PEM files.
#[derive(Clone, Debug)]
pub struct Pem {
    pub cert: PathBuf,
    pub key: PathBuf,
    pub cert_pem: String,
    pub key_pem: String,
}

impl Pem {
    /// Certificate and key concatenated, the form `reqwest::Identity::from_pem` reads.
    pub fn identity_pem(&self) -> Vec<u8> {
        format!("{}\n{}", self.cert_pem, self.key_pem).into_bytes()
    }
}

/// Every certificate a test deployment uses.
#[derive(Clone, Debug)]
pub struct Pki {
    /// The root kept for sluice alone.
    pub root: Pem,
    /// A root sluice does not trust.
    pub foreign_root: Pem,
    pub core_admin_server: Pem,
    pub core_internal_server: Pem,
    pub broker_server: Pem,
    pub attempt_edge_server: Pem,
    pub trusted_edge_server: Pem,
    /// plow's admin client certificate.
    pub admin_client: Pem,
    /// The attempt edge `edge-1`, as a client of the core and the broker.
    pub attempt_edge_client: Pem,
    /// The key broker, as a client of the core.
    pub broker_client: Pem,
    /// The trusted edge, as a client of the core and the broker.
    pub trusted_edge_client: Pem,
    /// Trusted callers of the trusted edge.
    pub plow_core_client: Pem,
    pub plumb_review_client: Pem,
    pub trusted_repo_client: Pem,
    /// A client certificate from the foreign root.
    pub foreign_client: Pem,
}

pub const ATTEMPT_EDGE_NAME: &str = "edge-1";
const ROOT_NAME: &str = "sluice-test-root";
const ADMIN_CLIENT_NAME: &str = "plow-admin";
/// With the hour before they are made, between the 24 and 72 hours SLUICE-ARCH-KEYS-IN-CORE asks of
/// every certificate between sluice's parts and of the admin client certificate.
const LIVES: Duration = Duration::hours(47);

fn write(dir: &Path, name: &str, cert_pem: String, key_pem: String) -> Result<Pem> {
    let cert = dir.join(format!("{name}.crt"));
    let key = dir.join(format!("{name}.key"));
    std::fs::write(&cert, &cert_pem)?;
    std::fs::write(&key, &key_pem)?;
    Ok(Pem {
        cert,
        key,
        cert_pem,
        key_pem,
    })
}

fn ca_params(name: &str) -> Result<CertificateParams> {
    let mut params = CertificateParams::new(Vec::<String>::new())?;
    params.distinguished_name.push(DnType::CommonName, name);
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    params.not_before = OffsetDateTime::now_utc() - Duration::hours(1);
    params.not_after = OffsetDateTime::now_utc() + Duration::hours(48);
    Ok(params)
}

fn ca(dir: &Path, name: &str) -> Result<(Pem, CertificateParams, KeyPair)> {
    let params = ca_params(name)?;
    let key = KeyPair::generate()?;
    let cert = params.self_signed(&key)?;
    let pem = write(dir, name, cert.pem(), key.serialize_pem())?;
    Ok((pem, params, key))
}

enum Role {
    Server,
    Client,
}

/// A certificate authority, the directory its certificates are written to, and how long they live.
struct Authority<'a> {
    dir: &'a Path,
    lives: Duration,
    issuer: Issuer<'a, &'a KeyPair>,
}

impl Authority<'_> {
    fn leaf(&self, file: &str, common_name: &str, role: Role) -> Result<Pem> {
        let mut params = CertificateParams::new(vec!["localhost".to_string()])?;
        params
            .subject_alt_names
            .push(SanType::IpAddress(IpAddr::V4(Ipv4Addr::LOCALHOST)));
        params
            .distinguished_name
            .push(DnType::CommonName, common_name);
        params.is_ca = IsCa::ExplicitNoCa;
        params.key_usages = vec![
            KeyUsagePurpose::DigitalSignature,
            KeyUsagePurpose::KeyEncipherment,
        ];
        params.extended_key_usages = match role {
            Role::Server => vec![ExtendedKeyUsagePurpose::ServerAuth],
            Role::Client => vec![ExtendedKeyUsagePurpose::ClientAuth],
        };
        params.not_before = OffsetDateTime::now_utc() - Duration::hours(1);
        params.not_after = OffsetDateTime::now_utc() + self.lives;
        let key = KeyPair::generate()?;
        let cert = params.signed_by(&key, &self.issuer)?;
        write(self.dir, file, cert.pem(), key.serialize_pem())
    }
}

impl Pki {
    pub fn generate(dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(dir)?;
        let (root, root_params, root_key) = ca(dir, ROOT_NAME)?;
        let (foreign_root, foreign_params, foreign_key) = ca(dir, "foreign-test-root")?;
        let sluice = Authority {
            dir,
            lives: LIVES,
            issuer: Issuer::from_params(&root_params, &root_key),
        };
        let foreign = Authority {
            dir,
            lives: LIVES,
            issuer: Issuer::from_params(&foreign_params, &foreign_key),
        };
        Ok(Self {
            core_admin_server: sluice.leaf("core-admin", "sluice-core-admin", Role::Server)?,
            core_internal_server: sluice.leaf("core-internal", "sluice-core", Role::Server)?,
            broker_server: sluice.leaf("broker", "sluice-broker", Role::Server)?,
            attempt_edge_server: sluice.leaf(
                "attempt-edge-server",
                "sluice-attempt-edge",
                Role::Server,
            )?,
            trusted_edge_server: sluice.leaf(
                "trusted-edge-server",
                "sluice-trusted-edge",
                Role::Server,
            )?,
            admin_client: sluice.leaf("plow-admin", ADMIN_CLIENT_NAME, Role::Client)?,
            attempt_edge_client: sluice.leaf(
                "attempt-edge-client",
                &format!("attempt-edge:{ATTEMPT_EDGE_NAME}"),
                Role::Client,
            )?,
            broker_client: sluice.leaf("broker-client", "sluice-broker", Role::Client)?,
            trusted_edge_client: sluice.leaf(
                "trusted-edge-client",
                "trusted-edge",
                Role::Client,
            )?,
            plow_core_client: sluice.leaf("plow-core", "plow-core", Role::Client)?,
            plumb_review_client: sluice.leaf("plumb-review", "plumb-review", Role::Client)?,
            trusted_repo_client: sluice.leaf("trusted-repo", "trusted-repo", Role::Client)?,
            foreign_client: foreign.leaf("foreign-client", "plow-core", Role::Client)?,
            root,
            foreign_root,
        })
    }

    /// Another certificate of plow's admin client, which expires when `lives` has passed.
    pub fn admin_client_for(&self, dir: &Path, lives: Duration) -> Result<Pem> {
        let (params, key) = (
            ca_params(ROOT_NAME)?,
            KeyPair::from_pem(&self.root.key_pem)?,
        );
        let sluice = Authority {
            dir,
            lives,
            issuer: Issuer::from_params(&params, &key),
        };
        sluice.leaf("plow-admin-short", ADMIN_CLIENT_NAME, Role::Client)
    }
}
