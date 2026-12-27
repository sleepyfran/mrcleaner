use std::collections::HashMap;
use std::fs::{self, Metadata};
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::SystemTime;

use rayon::prelude::*;

use crate::guard::is_dataless;

#[derive(Debug, Default)]
pub struct Usage {
    /// Space deletion should free. APFS clones can still make this an overestimate.
    pub bytes: u64,
    pub newest: Option<SystemTime>,
    pub unreadable: u64,
    /// Inode -> (links seen, total links, bytes).
    links: HashMap<u64, (u64, u64, u64)>,
}

impl Usage {
    fn merge(mut self, other: Usage) -> Usage {
        self.bytes += other.bytes;
        self.newest = self.newest.max(other.newest);
        self.unreadable += other.unreadable;
        for (ino, (seen, total, bytes)) in other.links {
            self.links.entry(ino).or_insert((0, total, bytes)).0 += seen;
        }
        self
    }
}

/// Measures a folder without following symlinks or leaving its volume.
pub fn measure(root: &Path) -> Usage {
    let Ok(meta) = fs::symlink_metadata(root) else {
        return Usage {
            unreadable: 1,
            ..Usage::default()
        };
    };
    let mut usage = walk(root, &meta, meta.dev());
    // A hard-linked file only frees space once every link to it is gone.
    usage.bytes += usage
        .links
        .drain()
        .filter(|(_, (seen, total, _))| seen >= total)
        .map(|(_, (_, _, bytes))| bytes)
        .sum::<u64>();
    usage
}

fn walk(path: &Path, meta: &Metadata, dev: u64) -> Usage {
    let mut usage = Usage {
        newest: meta.modified().ok(),
        ..Usage::default()
    };
    let bytes = meta.blocks() * 512;
    if !meta.is_dir() {
        if meta.nlink() > 1 {
            usage.links.insert(meta.ino(), (1, meta.nlink(), bytes));
        } else {
            usage.bytes = bytes;
        }
        return usage;
    }
    usage.bytes = bytes;
    if is_dataless(meta) {
        return usage;
    }
    let Ok(entries) = fs::read_dir(path) else {
        usage.unreadable = 1;
        return usage;
    };
    let entries: Vec<_> = entries.collect();
    entries
        .into_par_iter()
        .map(|entry| {
            let Ok((path, meta)) = entry.and_then(|e| Ok((e.path(), e.metadata()?))) else {
                return Usage {
                    unreadable: 1,
                    ..Usage::default()
                };
            };
            if meta.dev() != dev {
                return Usage::default();
            }
            walk(&path, &meta, dev)
        })
        .reduce(Usage::default, Usage::merge)
        .merge(usage)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_hard_links_only_when_all_are_inside() {
        let tmp = tempfile::tempdir().unwrap();
        let inside = tmp.path().join("inside");
        fs::create_dir(&inside).unwrap();
        fs::write(inside.join("a"), vec![1u8; 1 << 20]).unwrap();
        let single = measure(&inside).bytes;
        assert!(single >= 1 << 20);

        fs::hard_link(inside.join("a"), inside.join("b")).unwrap();
        let both = measure(&inside).bytes;
        assert!((1 << 20..2 << 20).contains(&both), "counted once: {both}");

        fs::hard_link(inside.join("a"), tmp.path().join("outside")).unwrap();
        assert!(measure(&inside).bytes < 1 << 20);
    }

    #[test]
    fn does_not_follow_symlinks() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("dir");
        fs::create_dir(&dir).unwrap();
        fs::write(tmp.path().join("big"), vec![1u8; 1 << 20]).unwrap();
        std::os::unix::fs::symlink(tmp.path().join("big"), dir.join("link")).unwrap();
        assert!(measure(&dir).bytes < 1 << 20);
    }
}
