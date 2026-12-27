//! The daemon's config: JSON from init's `Configure`, `null` when none is given.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Where the volume is mounted.
    pub path: PathBuf,
    /// The host service.
    pub host: SocketAddr,
    /// The address to reach it from; the kernel's choice if absent.
    pub local: Option<IpAddr>,
    /// Milliseconds a file operation may wait for the host service before it fails.
    pub wait_ms: u64,
    /// The net device whose address is watched.
    pub net: String,
    /// Whether users other than the daemon's may use the mount.
    pub everyone: bool,
    /// How many threads answer the kernel.
    pub threads: usize,
    /// Microseconds between two looks at the signs of a fork; 0 looks without rest.
    pub poll_us: u64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            path: "/fools".into(),
            host: SocketAddr::from(([169, 254, 77, 1], fools_proto::wire::PORT)),
            local: None,
            wait_ms: 30_000,
            net: "eth0".into(),
            everyone: true,
            threads: 2,
            poll_us: 1000,
        }
    }
}

impl Config {
    pub fn parse(text: &str) -> Result<Self> {
        let config: Option<Self> = serde_json::from_str(text).context("the config is not what fools-guest takes")?;
        let config = config.unwrap_or_default();
        anyhow::ensure!(config.path.is_absolute(), "path {} is not absolute", config.path.display());
        anyhow::ensure!(config.threads > 0, "threads is 0");
        Ok(config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn null_is_the_default_and_a_field_may_stand_alone() {
        assert_eq!(Config::parse("null").unwrap(), Config::default());
        assert_eq!(Config::parse(r#"{"path":"/work"}"#).unwrap(), Config { path: "/work".into(), ..Config::default() });
    }

    #[test]
    fn refuses_what_it_does_not_know() {
        assert!(Config::parse(r#"{"pth":"/work"}"#).is_err());
        assert!(Config::parse(r#"{"path":"work"}"#).is_err());
        assert!(Config::parse(r#"{"threads":0}"#).is_err());
    }
}
