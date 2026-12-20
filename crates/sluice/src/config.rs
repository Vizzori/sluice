//! The core's configuration (`core.toml`), as `docs/design/test-seams.md` describes it. A field
//! the core does not know is an error: a misspelt limit must not pass for one that is set.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use hyper::Uri;
use serde::Deserialize;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CoreConfig {
    #[serde(default)]
    pub mode: Mode,
    pub admin: AdminListener,
    pub internal: ListenerConfig,
    pub store: StoreConfig,
    pub deployment: DeploymentConfig,
    #[serde(default)]
    pub mock: MockConfig,
    #[serde(default)]
    pub providers: BTreeMap<String, ProviderConfig>,
    #[serde(default)]
    pub provider_keys: BTreeMap<String, ProviderKeyConfig>,
    #[serde(default)]
    pub attempt_edges: BTreeMap<String, AttemptEdgeConfig>,
    pub trusted_edge: Option<TrustedEdgeConfig>,
}

/// A configuration that does not say is a production one.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    #[default]
    Production,
    Test,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdminListener {
    pub listen: String,
    pub cert: PathBuf,
    pub key: PathBuf,
    pub client_ca: PathBuf,
    /// The common names of the admin client certificates. In the family plow's is the only one.
    pub clients: BTreeSet<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListenerConfig {
    pub listen: String,
    pub cert: PathBuf,
    pub key: PathBuf,
    pub client_ca: PathBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoreConfig {
    /// Carries the database password, so it is never printed.
    pub url: String,
}

impl std::fmt::Debug for StoreConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("StoreConfig { .. }")
    }
}

/// The values a deployment sets. The defaults are the ones sluice proposes for OQ-33; the request
/// log's retention period has none, by requirement.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeploymentConfig {
    #[serde(default = "default_max_body_bytes")]
    pub max_body_bytes: u64,
    #[serde(default = "default_time_zone")]
    pub month_time_zone: String,
    #[serde(default = "quarter_of_an_hour")]
    pub caller_key_ttl_seconds: u64,
    #[serde(default = "quarter_of_an_hour")]
    pub sweep_after_seconds: u64,
    pub request_log_retention_days: u64,
}

fn default_max_body_bytes() -> u64 {
    32 * 1024 * 1024
}

fn default_time_zone() -> String {
    "UTC".into()
}

fn quarter_of_an_hour() -> u64 {
    900
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MockConfig {
    #[serde(default)]
    pub enabled: bool,
}

/// The request format a provider speaks.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    Anthropic,
    Openai,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderConfig {
    pub format: Format,
    pub base_url: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderKeyConfig {
    pub provider: String,
    pub secret_file: PathBuf,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttemptEdgeConfig {
    pub client_cn: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrustedEdgeConfig {
    pub client_cn: String,
    pub callers: BTreeSet<String>,
}

/// What is wrong with a configuration and on which line, without the line itself: the one with the
/// store's address holds the database password, and this text goes to the log. A message that
/// quotes an address, as one about a value of the wrong type does, is left out for the same reason.
fn unquoted(mut e: toml::de::Error, text: &str) -> anyhow::Error {
    let before = e.span().map_or(0, |span| span.start);
    let breaks = text.bytes().take(before).filter(|b| *b == b'\n').count();
    e.set_input(None);
    let said = match e.message() {
        quoting if quoting.contains("://") => "an address where none belongs",
        said => said,
    };
    anyhow!("line {}: {said}", breaks.saturating_add(1))
}

impl CoreConfig {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading the configuration {}", path.display()))?;
        let mut config = Self::parse(&text)
            .with_context(|| format!("in the configuration {}", path.display()))?;
        config.resolve(path.parent().unwrap_or(Path::new(".")));
        Ok(config)
    }

    fn parse(text: &str) -> Result<Self> {
        let config: Self = toml::from_str(text).map_err(|e| unquoted(e, text))?;
        config.check()?;
        Ok(config)
    }

    /// Paths in the file are absolute or relative to it.
    fn resolve(&mut self, base: &Path) {
        for path in [
            &mut self.admin.cert,
            &mut self.admin.key,
            &mut self.admin.client_ca,
            &mut self.internal.cert,
            &mut self.internal.key,
            &mut self.internal.client_ca,
        ] {
            *path = base.join(&path);
        }
        for key in self.provider_keys.values_mut() {
            key.secret_file = base.join(&key.secret_file);
        }
    }

    fn check(&self) -> Result<()> {
        ensure!(
            !(self.mode == Mode::Production && self.mock.enabled),
            "the mock provider is enabled in a production configuration: \
             set [mock] enabled = false, or mode = \"test\""
        );
        ensure!(
            !self.admin.clients.is_empty(),
            "[admin] clients names no admin client"
        );
        let d = &self.deployment;
        for (name, value) in [
            ("max_body_bytes", d.max_body_bytes),
            ("caller_key_ttl_seconds", d.caller_key_ttl_seconds),
            ("sweep_after_seconds", d.sweep_after_seconds),
            ("request_log_retention_days", d.request_log_retention_days),
        ] {
            ensure!(value > 0, "[deployment] {name} must be at least 1");
        }
        for (name, provider) in &self.providers {
            let url: Uri = provider
                .base_url
                .parse()
                .with_context(|| format!("[providers.{name}] base_url"))?;
            ensure!(
                matches!(url.scheme_str(), Some("http" | "https")) && url.host().is_some(),
                "[providers.{name}] base_url is no http or https address"
            );
        }
        for (name, key) in &self.provider_keys {
            ensure!(
                self.providers.contains_key(&key.provider),
                "[provider_keys.{name}] names the provider {:?}, which the configuration does not have",
                key.provider
            );
        }
        // Each inner client is known by its certificate's name alone, so no two may share one.
        let mut names = BTreeSet::from([BROKER_CN]);
        let edges = self.attempt_edges.values().map(|e| &e.client_cn);
        for cn in edges.chain(self.trusted_edge.as_ref().map(|t| &t.client_cn)) {
            if !names.insert(cn) {
                bail!("two of sluice's parts have the client certificate name {cn:?}");
            }
        }
        if let Some(t) = &self.trusted_edge {
            ensure!(
                !t.callers.is_empty(),
                "[trusted_edge] callers names no caller"
            );
        }
        Ok(())
    }

    /// The certificate names of the parts that may open the internal listener: the edges and the
    /// key broker.
    pub fn internal_clients(&self) -> BTreeSet<String> {
        self.attempt_edges
            .values()
            .map(|e| e.client_cn.clone())
            .chain(self.trusted_edge.as_ref().map(|t| t.client_cn.clone()))
            .chain([BROKER_CN.to_string()])
            .collect()
    }

    /// Fail unless every provider key the configuration names can be read. Only the core calls
    /// this: no other part, and no operator command, holds a provider key.
    pub fn check_provider_keys(&self) -> Result<()> {
        for (name, key) in &self.provider_keys {
            let secret = std::fs::read_to_string(&key.secret_file).with_context(|| {
                format!(
                    "[provider_keys.{name}] reading {}",
                    key.secret_file.display()
                )
            })?;
            ensure!(
                !secret.trim().is_empty(),
                "[provider_keys.{name}] {} is empty",
                key.secret_file.display()
            );
        }
        Ok(())
    }
}

/// The common name of the key broker's client certificate.
const BROKER_CN: &str = "sluice-broker";

#[cfg(test)]
mod tests {
    use super::*;

    const VALID: &str = r#"
        mode = "test"
        [admin]
        listen = "127.0.0.1:1"
        cert = "a.crt"
        key = "a.key"
        client_ca = "root.crt"
        clients = ["plow-admin"]
        [internal]
        listen = "127.0.0.1:2"
        cert = "i.crt"
        key = "i.key"
        client_ca = "root.crt"
        [store]
        url = "postgres://sluice:secret@localhost/sluice"
        [deployment]
        request_log_retention_days = 30
        [mock]
        enabled = true
        [providers.p]
        format = "anthropic"
        base_url = "http://127.0.0.1:3"
        [provider_keys.k]
        provider = "p"
        secret_file = "k"
        [attempt_edges.edge-1]
        client_cn = "attempt-edge:edge-1"
        [trusted_edge]
        client_cn = "trusted-edge"
        callers = ["plow-core"]
    "#;

    fn refused(text: &str) -> String {
        format!(
            "{:#}",
            CoreConfig::parse(text).expect_err("must be refused")
        )
    }

    #[test]
    fn the_defaults_are_the_ones_oq_33_proposes() {
        let d = CoreConfig::parse(VALID).expect("valid").deployment;
        assert_eq!(d.max_body_bytes, 33_554_432);
        assert_eq!(d.month_time_zone, "UTC");
        assert_eq!(d.caller_key_ttl_seconds, 900);
        assert_eq!(d.sweep_after_seconds, 900);
    }

    #[test]
    fn the_retention_period_has_no_default() {
        let text = VALID.replace("request_log_retention_days = 30", "");
        assert!(refused(&text).contains("request_log_retention_days"));
    }

    #[test]
    fn a_configuration_that_names_no_mode_is_a_production_one() {
        let text = VALID.replace("mode = \"test\"", "");
        assert!(refused(&text).contains("production"));
        let text = text.replace("enabled = true", "enabled = false");
        assert_eq!(
            CoreConfig::parse(&text).expect("valid").mode,
            Mode::Production
        );
    }

    #[test]
    fn a_misspelt_field_is_refused() {
        let text = VALID.replace("[deployment]", "[deployment]\nsweep_after_second = 1");
        assert!(refused(&text).contains("sweep_after_second"));
    }

    #[test]
    fn a_configuration_error_never_shows_the_stores_password() {
        let url = "url = \"postgres://sluice:secret@localhost/sluice\"";
        let address = url.strip_prefix("url = ").expect("the address");
        let mode = "mode = \"test\"";
        for (right, wrong) in [
            (url, format!("urll = {address}")),
            (url, format!("url {address}")),
            (url, format!("url = 5 {address}")),
            (mode, format!("mode = {address}")),
            (mode, format!("store = {address}")),
        ] {
            let text = VALID.replace(right, &wrong);
            let text = if wrong.starts_with("store") {
                text.replace("[store]", "[stores]")
            } else {
                text
            };
            let said = refused(&text);
            assert!(said.contains("line "), "{wrong}: {said}");
            assert!(!said.contains("secret"), "{wrong}: {said}");
        }
        assert!(refused(&VALID.replace("url = ", "urll = ")).contains("urll"));
    }

    #[test]
    fn a_zero_limit_is_refused() {
        let text = VALID.replace("[deployment]", "[deployment]\nmax_body_bytes = 0");
        assert!(refused(&text).contains("max_body_bytes"));
    }

    #[test]
    fn a_provider_key_needs_its_provider() {
        let text = VALID.replace("provider = \"p\"", "provider = \"q\"");
        assert!(refused(&text).contains("\"q\""));
    }

    #[test]
    fn two_parts_never_share_a_certificate_name() {
        for taken in ["trusted-edge", "sluice-broker"] {
            let text = VALID.replace("attempt-edge:edge-1", taken);
            assert!(refused(&text).contains(taken));
        }
    }

    #[test]
    fn the_internal_listener_is_for_the_edges_and_the_broker() {
        let clients = CoreConfig::parse(VALID).expect("valid").internal_clients();
        let want = ["attempt-edge:edge-1", "sluice-broker", "trusted-edge"];
        assert!(clients.iter().map(String::as_str).eq(want));
    }

    #[test]
    fn the_store_url_is_never_printed() {
        let config = CoreConfig::parse(VALID).expect("valid");
        assert!(!format!("{config:?}").contains("secret@"));
    }
}
