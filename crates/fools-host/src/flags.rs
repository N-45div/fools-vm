//! The arguments a virtax worker gives a host service, after the service's own:
//! `--listen=ADDRESS --config=FILE --worker=SOCKET`. FILE holds the service's
//! `config` from cluster.toml as JSON, `null` when it has none.

use anyhow::{Context, Result};
use serde::Deserialize;
use std::net::IpAddr;
use std::path::{Path, PathBuf};

#[derive(Debug, PartialEq, Eq)]
pub struct Flags {
    pub listen: IpAddr,
    pub config: PathBuf,
    pub worker: PathBuf,
}

impl Flags {
    pub fn parse(arguments: impl Iterator<Item = String>) -> Result<Self> {
        let (mut listen, mut config, mut worker) = (None, None, None);
        for argument in arguments {
            match argument.split_once('=') {
                Some(("--listen", at)) => listen = Some(at.parse().with_context(|| format!("--listen={at}"))?),
                Some(("--config", path)) => config = Some(path.into()),
                Some(("--worker", path)) => worker = Some(path.into()),
                _ => anyhow::bail!("unknown argument {argument:?}"),
            }
        }
        Ok(Self { listen: listen.context("no --listen=")?, config: config.context("no --config=")?, worker: worker.context("no --worker=")? })
    }
}

#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub port: u16,
    /// The volume's log. A relative path starts at the directory the config file is in.
    pub store: PathBuf,
    /// Branching switched off: every machine is on the main branch, a fork with the machine
    /// it is a copy of, as on a file system that knows nothing of forks. For the baseline
    /// the proof run is compared with; never for a volume that is to be kept.
    pub plain: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self { port: fools_proto::wire::PORT, store: "store/volume.log".into(), plain: false }
    }
}

impl Config {
    pub fn parse(text: &str) -> Result<Self> {
        let config: Option<Self> = serde_json::from_str(text).context("the config is not what fools-host takes")?;
        Ok(config.unwrap_or_default())
    }

    /// Where the log is, for the config read from `file`.
    pub fn store_beside(&self, file: &Path) -> PathBuf {
        file.parent().unwrap_or(Path::new("")).join(&self.store)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(arguments: &[&str]) -> Result<Flags> {
        Flags::parse(arguments.iter().map(|a| a.to_string()))
    }

    #[test]
    fn takes_what_a_worker_gives() {
        let flags = parse(&["--listen=169.254.77.1", "--config=/a/config", "--worker=/a/sock"]).unwrap();
        assert_eq!(flags, Flags { listen: "169.254.77.1".parse().unwrap(), config: "/a/config".into(), worker: "/a/sock".into() });
    }

    #[test]
    fn refuses_a_missing_or_unknown_argument() {
        assert!(parse(&["--listen=169.254.77.1", "--config=/a"]).is_err());
        assert!(parse(&["--listen=169.254.77.1", "--config=/a", "--worker=/b", "--more=1"]).is_err());
        assert!(parse(&["--listen=nowhere", "--config=/a", "--worker=/b"]).is_err());
    }

    #[test]
    fn a_null_config_is_the_default() {
        assert_eq!(Config::parse("null").unwrap(), Config::default());
        assert_eq!(Config::parse("{\"port\":9}").unwrap().port, 9);
        assert!(Config::parse("{\"prot\":9}").is_err());
    }

    #[test]
    fn the_store_is_beside_the_config_unless_it_says_where() {
        let config = |text| Config::parse(text).unwrap().store_beside(Path::new("/run/host/config"));
        assert_eq!(config("null"), Path::new("/run/host/store/volume.log"));
        assert_eq!(config(r#"{"store":"other.log"}"#), Path::new("/run/host/other.log"));
        assert_eq!(config(r#"{"store":"/data/volume.log"}"#), Path::new("/data/volume.log"));
    }
}
