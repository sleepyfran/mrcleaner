//! Decides which paths the scanner may look at or list.

use std::fs::{self, Metadata};
use std::os::macos::fs::MetadataExt as _;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// `SF_DATALESS`: contents live in the cloud, and reading them downloads them.
const SF_DATALESS: u32 = 0x4000_0000;

pub fn is_dataless(meta: &Metadata) -> bool {
    meta.st_flags() & SF_DATALESS != 0
}

pub struct Guard {
    /// Canonical home directory.
    pub home: PathBuf,
    /// Owner of the home directory.
    pub uid: u32,
    /// Where Claude Code keeps temporary files, the only place outside home
    /// that anything is removed from.
    pub claude_tmp: PathBuf,
    dev: u64,
    protected: Vec<PathBuf>,
    excluded: Vec<PathBuf>,
}

impl Guard {
    pub fn new(home: &Path, exclude: &[PathBuf]) -> Result<Guard> {
        let home = fs::canonicalize(home).context("cannot resolve the home directory")?;
        let meta = fs::metadata(&home)?;
        let (dev, uid) = (meta.dev(), meta.uid());
        let protected = ["Library/CloudStorage", "Library/Mobile Documents"]
            .map(|p| home.join(p))
            .to_vec();
        // Compare against both spellings, in case an exclusion goes through a symlink.
        let mut excluded = exclude.to_vec();
        excluded.extend(exclude.iter().filter_map(|p| fs::canonicalize(p).ok()));
        Ok(Guard {
            home,
            uid,
            claude_tmp: format!("/private/tmp/claude-{uid}").into(),
            dev,
            protected,
            excluded,
        })
    }

    /// Whether `path` is the temporary folder of a single Claude Code session.
    pub fn is_scratchpad(&self, path: &Path) -> bool {
        path.parent().and_then(Path::parent) == Some(&self.claude_tmp)
    }

    /// Whether a directory walk must stop before entering `path`.
    pub fn blocks_entry(&self, path: &Path) -> bool {
        self.protected
            .iter()
            .chain(&self.excluded)
            .any(|p| path.starts_with(p))
    }

    /// Checks that `path` is a real directory that may be listed as a candidate.
    /// `Ok(None)` means it does not exist.
    pub fn check(&self, path: &Path) -> Result<Option<Metadata>, String> {
        let meta = match fs::symlink_metadata(path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("cannot read: {e}")),
        };
        if meta.is_symlink() {
            return Err("is a symlink".into());
        }
        if !meta.is_dir() {
            return Err("is not a folder".into());
        }
        if meta.dev() != self.dev {
            return Err("is on another volume".into());
        }
        if is_dataless(&meta) {
            return Err("is stored in the cloud".into());
        }
        let real = fs::canonicalize(path).map_err(|e| format!("cannot resolve: {e}"))?;
        if real != path {
            return Err(format!(
                "is reached through a symlink to {}",
                real.display()
            ));
        }
        if self.blocks_entry(path) {
            return Err("is excluded".into());
        }
        if self
            .protected
            .iter()
            .chain(&self.excluded)
            .any(|p| p.starts_with(path))
        {
            return Err("contains an excluded folder".into());
        }
        Ok(Some(meta))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_symlinks_and_exclusions_in_both_directions() {
        let tmp = tempfile::tempdir().unwrap();
        let home = fs::canonicalize(tmp.path()).unwrap();
        fs::create_dir_all(home.join("a/b/c")).unwrap();
        fs::create_dir_all(home.join("Library/CloudStorage/OneDrive-Personal/x")).unwrap();
        std::os::unix::fs::symlink(home.join("a"), home.join("link")).unwrap();
        let g = Guard::new(&home, &[home.join("a/b")]).unwrap();

        assert!(g.check(&home.join("missing")).unwrap().is_none());
        assert!(g.check(&home.join("link")).is_err());
        assert!(g.check(&home.join("link/b")).is_err());
        assert!(g.check(&home.join("a/b")).is_err());
        assert!(g.check(&home.join("a/b/c")).is_err(), "inside an exclusion");
        assert!(g.check(&home.join("a")).is_err(), "contains an exclusion");
        assert!(
            g.check(&home.join("Library/CloudStorage/OneDrive-Personal/x"))
                .is_err()
        );

        let open = Guard::new(&home, &[]).unwrap();
        assert!(open.check(&home.join("a")).unwrap().is_some());
    }
}
