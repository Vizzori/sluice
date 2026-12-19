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

fn ca(dir: &Path, name: &str) -> Result<(Pem, CertificateParams, KeyPair)> {
    let mut params = CertificateParams::new(Vec::<String>::new())?;
    params.distinguished_name.push(DnType::CommonName, name);
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    params.not_before = OffsetDateTime::now_utc() - Duration::hours(1);
    params.not_after = OffsetDateTime::now_utc() + Duration::hours(48);
    let key = KeyPair::generate()?;
    let cert = params.self_signed(&key)?;
    let pem = write(dir, name, cert.pem(), key.serialize_pem())?;
    Ok((pem, params, key))
}

enum Role {
    Server,
    Client,
}

fn leaf(
    dir: &Path,
    file: &str,
    common_name: &str,
    role: Role,
    issuer: &Issuer<'_, &KeyPair>,
) -> Result<Pem> {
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
    // Between 24 and 72 hours, as SLUICE-ARCH-KEYS-IN-CORE asks of every certificate between
    // sluice's parts and of the admin client certificate.
    params.not_before = OffsetDateTime::now_utc() - Duration::hours(1);
    params.not_after = OffsetDateTime::now_utc() + Duration::hours(47);
    let key = KeyPair::generate()?;
    let cert = params.signed_by(&key, issuer)?;
    write(dir, file, cert.pem(), key.serialize_pem())
}

impl Pki {
    pub fn generate(dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(dir)?;
        let (root, root_params, root_key) = ca(dir, "sluice-test-root")?;
        let (foreign_root, foreign_params, foreign_key) = ca(dir, "foreign-test-root")?;
        let issuer = Issuer::from_params(&root_params, &root_key);
        let foreign = Issuer::from_params(&foreign_params, &foreign_key);
        Ok(Self {
            core_admin_server: leaf(
                dir,
                "core-admin",
                "sluice-core-admin",
                Role::Server,
                &issuer,
            )?,
            core_internal_server: leaf(dir, "core-internal", "sluice-core", Role::Server, &issuer)?,
            broker_server: leaf(dir, "broker", "sluice-broker", Role::Server, &issuer)?,
            attempt_edge_server: leaf(
                dir,
                "attempt-edge-server",
                "sluice-attempt-edge",
                Role::Server,
                &issuer,
            )?,
            trusted_edge_server: leaf(
                dir,
                "trusted-edge-server",
                "sluice-trusted-edge",
                Role::Server,
                &issuer,
            )?,
            admin_client: leaf(dir, "plow-admin", "plow-admin", Role::Client, &issuer)?,
            attempt_edge_client: leaf(
                dir,
                "attempt-edge-client",
                &format!("attempt-edge:{ATTEMPT_EDGE_NAME}"),
                Role::Client,
                &issuer,
            )?,
            broker_client: leaf(dir, "broker-client", "sluice-broker", Role::Client, &issuer)?,
            trusted_edge_client: leaf(
                dir,
                "trusted-edge-client",
                "trusted-edge",
                Role::Client,
                &issuer,
            )?,
            plow_core_client: leaf(dir, "plow-core", "plow-core", Role::Client, &issuer)?,
            plumb_review_client: leaf(dir, "plumb-review", "plumb-review", Role::Client, &issuer)?,
            trusted_repo_client: leaf(dir, "trusted-repo", "trusted-repo", Role::Client, &issuer)?,
            foreign_client: leaf(dir, "foreign-client", "plow-core", Role::Client, &foreign)?,
            root,
            foreign_root,
        })
    }
}
