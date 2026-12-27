use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Folders searched for project artifacts.
    pub project_roots: Vec<PathBuf>,
    /// Anything at, inside or containing one of these is never listed.
    pub exclude: Vec<PathBuf>,
    /// Projects touched more recently than this are listed but not ticked.
    pub idle_days: u64,
    /// Candidates smaller than this are left out of the report.
    pub min_size_mb: u64,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            project_roots: vec![PathBuf::from("~/Developer")],
            exclude: Vec::new(),
            idle_days: 14,
            min_size_mb: 1,
        }
    }
}

impl Config {
    /// Loads `explicit`, or the default location. Only the default may be missing.
    pub fn load(explicit: Option<&Path>, home: &Path) -> Result<Config> {
        let default_path = home.join(".config/mrcleaner/config.toml");
        let path = explicit.unwrap_or(&default_path);
        let mut config = match fs::read_to_string(path) {
            Ok(text) => toml::from_str::<Config>(&text)
                .with_context(|| format!("invalid config file {}", path.display()))?,
            Err(e) if explicit.is_none() && e.kind() == std::io::ErrorKind::NotFound => {
                Config::default()
            }
            Err(e) => {
                return Err(e).with_context(|| format!("cannot read config {}", path.display()));
            }
        };
        for p in config.project_roots.iter_mut().chain(&mut config.exclude) {
            *p = expand(p, home);
            anyhow::ensure!(
                p.is_absolute(),
                "config paths must be absolute or start with ~/: {}",
                p.display()
            );
        }
        Ok(config)
    }
}

fn expand(path: &Path, home: &Path) -> PathBuf {
    match path.strip_prefix("~") {
        Ok(rest) => home.join(rest),
        Err(_) => path.to_path_buf(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn load(text: &str) -> Result<Config> {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("c.toml");
        fs::write(&file, text).unwrap();
        Config::load(Some(&file), Path::new("/Users/me"))
    }

    #[test]
    fn expands_home_and_keeps_defaults() {
        let c = load("exclude = ['~/keep']").unwrap();
        assert_eq!(c.exclude, [PathBuf::from("/Users/me/keep")]);
        assert_eq!(c.project_roots, [PathBuf::from("/Users/me/Developer")]);
        assert_eq!(c.idle_days, 14);
    }

    #[test]
    fn rejects_typos_and_relative_paths() {
        assert!(load("excludes = ['~/keep']").is_err());
        assert!(load("exclude = ['keep']").is_err());
    }

    #[test]
    fn explicit_config_must_exist() {
        assert!(Config::load(Some(Path::new("/nope.toml")), Path::new("/Users/me")).is_err());
    }
}
