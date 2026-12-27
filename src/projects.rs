//! Build output and dependency folders inside project roots.
//!
//! A folder name alone proves nothing, so a match also needs the right project
//! file, and git must ignore the folder and track nothing inside it.

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime};

use rayon::prelude::*;

use crate::config::Config;
use crate::guard::{Guard, is_dataless};
use crate::model::{Action, Candidate, Category, ScanResult};
use crate::size::measure;

const GRADLE: &[&str] = &[
    "build.gradle",
    "build.gradle.kts",
    "settings.gradle",
    "settings.gradle.kts",
];
const PYTHON: &[&str] = &[
    "pyproject.toml",
    "requirements.txt",
    "uv.lock",
    "setup.py",
    "Pipfile",
];

struct Kind {
    label: &'static str,
    cost: &'static str,
    note: Option<&'static str>,
}

fn has_any(siblings: &HashSet<String>, names: &[&str]) -> bool {
    names.iter().any(|n| siblings.contains(*n))
}

fn identify(path: &Path, name: &str, siblings: &HashSet<String>) -> Option<Kind> {
    let kind = |label, cost| {
        Some(Kind {
            label,
            cost,
            note: None,
        })
    };
    let has = |names: &[&str]| has_any(siblings, names);
    match name {
        "target" if has(&["Cargo.toml"]) => kind("Cargo target", "rebuild"),
        "target" if has(&["pom.xml"]) => kind("Maven target", "rebuild"),
        "build" if has(GRADLE) => kind("Gradle build", "rebuild"),
        "build" if has(&["pubspec.yaml"]) => kind("Flutter build", "rebuild"),
        "build" if has(&["CMakeLists.txt"]) => kind("CMake build", "reconfigure and rebuild"),
        ".gradle" | ".cxx" | ".kotlin" if has(GRADLE) => kind("Gradle project cache", "rebuild"),
        ".build" if has(&["Package.swift"]) => kind("SwiftPM build", "rebuild"),
        "Pods" if has(&["Podfile"]) => kind("CocoaPods", "reinstall"),
        "node_modules" if has(&["package.json"]) => kind("node_modules", "reinstall"),
        ".next" if has(&["package.json"]) => kind("Next.js build", "rebuild"),
        "bin" | "obj"
            if siblings.iter().any(|s| {
                [".csproj", ".fsproj", ".vbproj"]
                    .iter()
                    .any(|e| s.ends_with(e))
            }) =>
        {
            kind(".NET build", "rebuild")
        }
        ".venv" | "venv" if path.join("pyvenv.cfg").is_file() => Some(Kind {
            label: "Python venv",
            cost: "reinstall",
            note: (!has_any(siblings, PYTHON))
                .then_some("no dependency file beside it, so it may be hard to recreate"),
        }),
        _ => None,
    }
}

struct Found {
    path: PathBuf,
    kind: Kind,
}

fn find(dir: &Path, guard: &Guard, found: &mut Vec<Found>, out: &mut ScanResult) {
    let Ok(entries) = fs::read_dir(dir) else {
        out.skip(dir, "cannot be read");
        return;
    };
    let entries: Vec<_> = entries.flatten().collect();
    let siblings: HashSet<String> = entries
        .iter()
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    for entry in entries {
        let path = entry.path();
        // Does not follow symlinks.
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_dir() || is_dataless(&meta) || guard.blocks_entry(&path) {
            continue;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name == ".git" || name == ".jj" {
            continue;
        }
        if let Some(kind) = identify(&path, &name, &siblings) {
            match guard.check(&path) {
                Ok(Some(_)) => found.push(Found { path, kind }),
                Ok(None) => {}
                Err(reason) => out.skip(path, reason),
            }
        } else if name != "node_modules" {
            find(&path, guard, found, out);
        }
    }
}

fn git(dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    // A repository's own config must not be able to run a monitor program.
    cmd.args(["-c", "core.fsmonitor=false", "-C"]).arg(dir);
    for var in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
        cmd.env_remove(var);
    }
    cmd.stdin(Stdio::null()).stderr(Stdio::null());
    cmd
}

/// Returns the repository root if git ignores `path` and tracks nothing in it.
fn prove_ignored(path: &Path) -> Result<PathBuf, &'static str> {
    const FAILED: &str = "git could not be run";
    let dir = path.parent().ok_or("has no parent folder")?;
    let name = path.file_name().unwrap_or(OsStr::new(""));
    if path.join(".git").exists() {
        return Err("is itself a git repository");
    }
    let top = git(dir)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .map_err(|_| FAILED)?;
    if !top.status.success() {
        return Err("is not in a git repository");
    }
    let mut root = top.stdout;
    if root.last() == Some(&b'\n') {
        root.pop();
    }
    let ignored = git(dir)
        .args(["check-ignore", "-q", "--"])
        .arg(name)
        .status()
        .map_err(|_| FAILED)?;
    if !ignored.success() {
        return Err("is not ignored by git");
    }
    let tracked = git(dir)
        .args(["--literal-pathspecs", "ls-files", "-z", "--"])
        .arg(name)
        .output()
        .map_err(|_| FAILED)?;
    if !tracked.status.success() {
        return Err(FAILED);
    }
    if !tracked.stdout.is_empty() {
        return Err("contains files tracked by git");
    }
    Ok(PathBuf::from(std::ffi::OsString::from_vec(root)))
}

/// Proves again, right before deletion, that `path` is a project artifact.
pub fn recheck(path: &Path) -> Result<(), &'static str> {
    let dir = path.parent().ok_or("has no parent folder")?;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let siblings = fs::read_dir(dir)
        .map_err(|_| "its project folder cannot be read")?
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    identify(path, &name, &siblings).ok_or("no longer looks like a project artifact")?;
    prove_ignored(path).map(|_| ())
}

/// Newest change in a project, leaving out the artifacts themselves.
fn newest_source(dir: &Path, artifacts: &HashSet<&Path>, guard: &Guard) -> Option<SystemTime> {
    let mut newest = fs::metadata(dir.join(".git/logs/HEAD"))
        .and_then(|m| m.modified())
        .ok();
    for entry in fs::read_dir(dir).ok()?.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        if name == ".git" || name == ".DS_Store" || artifacts.contains(path.as_path()) {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        if meta.is_dir() {
            if !is_dataless(&meta) && !guard.blocks_entry(&path) {
                newest = newest.max(newest_source(&path, artifacts, guard));
            }
        } else {
            newest = newest.max(meta.modified().ok());
        }
    }
    newest
}

pub fn scan(config: &Config, guard: &Guard, now: SystemTime) -> ScanResult {
    let mut out = ScanResult::default();
    let mut found = Vec::new();
    let mut roots = Vec::new();
    for configured in &config.project_roots {
        match fs::canonicalize(configured) {
            Ok(root) if guard.blocks_entry(&root) => out.skip(root, "is excluded"),
            Ok(root) => roots.push(root),
            Err(e) => out.skip(configured, format!("project folder cannot be read: {e}")),
        }
    }
    // Drop roots nested in other roots, so nothing is listed twice.
    roots.sort();
    roots.dedup_by(|b, a| b.starts_with(&*a));
    for root in &roots {
        find(root, guard, &mut found, &mut out);
    }

    let checked: Vec<_> = found
        .into_par_iter()
        .map(|f| {
            let repo = prove_ignored(&f.path);
            (f, repo)
        })
        .collect();
    let mut proven = Vec::new();
    for (f, repo) in checked {
        match repo {
            Ok(repo) if roots.iter().any(|r| repo.starts_with(r)) => proven.push((f, repo)),
            // A repository spanning more than the project folders, such as the
            // whole home folder: judge activity by the enclosing folder instead.
            Ok(_) => {
                let parent = f.path.parent().unwrap_or(&f.path).to_path_buf();
                proven.push((f, parent));
            }
            Err(reason) => out.skip(f.path, reason),
        }
    }

    let artifacts: HashSet<&Path> = proven.iter().map(|(f, _)| f.path.as_path()).collect();
    let repos: HashSet<&PathBuf> = proven.iter().map(|(_, r)| r).collect();
    let activity: HashMap<&PathBuf, Option<SystemTime>> = repos
        .into_par_iter()
        .map(|r| (r, newest_source(r, &artifacts, guard)))
        .collect();
    let idle = Duration::from_secs(config.idle_days * 86_400);

    let candidates: Vec<Candidate> = proven
        .par_iter()
        .map(|(f, repo)| {
            let usage = measure(&f.path);
            let last_used = activity[repo].max(usage.newest);
            // An unknown or future time counts as recent.
            let is_idle = last_used
                .and_then(|t| now.duration_since(t).ok())
                .is_some_and(|age| age >= idle);
            let mut notes: Vec<String> = f.kind.note.iter().map(|n| n.to_string()).collect();
            if !is_idle {
                notes.push(format!("active in the last {} days", config.idle_days));
            }
            if usage.unreadable > 0 {
                notes.push(format!("{} items could not be read", usage.unreadable));
            }
            Candidate {
                category: Category::Project,
                label: f.kind.label.into(),
                path: f.path.clone(),
                selected: is_idle && f.kind.note.is_none() && usage.unreadable == 0,
                bytes: usage.bytes,
                last_used,
                cost: f.kind.cost,
                notes,
                action: match f.kind.note {
                    Some(_) => Action::Trash,
                    None => Action::Delete,
                },
                identity: None,
                in_use: false,
            }
        })
        .collect();
    out.candidates = candidates;
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        _tmp: tempfile::TempDir,
        home: PathBuf,
    }

    impl Fixture {
        fn new() -> Fixture {
            let tmp = tempfile::tempdir().unwrap();
            let home = fs::canonicalize(tmp.path()).unwrap();
            fs::create_dir(home.join("Developer")).unwrap();
            Fixture { _tmp: tmp, home }
        }

        fn write(&self, path: &str) {
            self.write_text(path, "x");
        }

        fn write_text(&self, path: &str, text: &str) {
            let p = self.home.join("Developer").join(path);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, text).unwrap();
        }

        fn git(&self, repo: &str, args: &[&str]) {
            let ok = git(&self.home.join("Developer").join(repo))
                .args(args)
                .stdout(Stdio::null())
                .status()
                .unwrap()
                .success();
            assert!(ok, "git {args:?}");
        }

        fn scan(&self, days_ahead: u64) -> ScanResult {
            let config = Config {
                project_roots: vec![self.home.join("Developer")],
                ..Config::default()
            };
            let guard = Guard::new(&self.home, &[]).unwrap();
            let now = SystemTime::now() + Duration::from_secs(days_ahead * 86_400);
            scan(&config, &guard, now)
        }
    }

    fn reason(r: &ScanResult, end: &str) -> String {
        r.skipped
            .iter()
            .find(|s| s.path.ends_with(end))
            .unwrap_or_else(|| panic!("{end} not skipped: {r:?}"))
            .reason
            .clone()
    }

    #[test]
    fn ticks_ignored_artifacts_only_once_idle() {
        let f = Fixture::new();
        f.write("app/Cargo.toml");
        f.write("app/target/debug/app");
        f.write_text("app/.gitignore", "target\n");
        f.git("app", &["init", "-q"]);

        let recent = f.scan(1);
        assert_eq!(recent.candidates.len(), 1);
        assert!(!recent.candidates[0].selected);
        assert!(f.scan(15).candidates[0].selected);
    }

    #[test]
    fn a_file_dated_in_the_future_counts_as_recent() {
        let f = Fixture::new();
        f.write("app/Cargo.toml");
        f.write("app/target/x");
        f.write_text("app/.gitignore", "target\n");
        f.git("app", &["init", "-q"]);
        let src = fs::File::open(f.home.join("Developer/app/Cargo.toml")).unwrap();
        src.set_modified(SystemTime::now() + Duration::from_secs(90 * 86_400))
            .unwrap();
        assert!(!f.scan(30).candidates[0].selected);
    }

    #[test]
    fn name_without_project_file_is_not_a_match() {
        let f = Fixture::new();
        f.write("sdk/bin/tool");
        f.write("sdk/target/x");
        f.write("sdk/build/x");
        let r = f.scan(30);
        assert!(r.candidates.is_empty() && r.skipped.is_empty());
    }

    #[test]
    fn rejects_folders_git_does_not_vouch_for() {
        let f = Fixture::new();
        f.write("nogit/Cargo.toml");
        f.write("nogit/target/x");
        f.write("unignored/Cargo.toml");
        f.write("unignored/target/x");
        f.git("unignored", &["init", "-q"]);
        f.write("tracked/Cargo.toml");
        f.write("tracked/target/keep");
        f.write_text("tracked/.gitignore", "target\n");
        f.git("tracked", &["init", "-q"]);
        f.git("tracked", &["add", "-f", "target/keep"]);

        let r = f.scan(30);
        assert!(r.candidates.is_empty(), "{:?}", r.candidates);
        assert_eq!(reason(&r, "nogit/target"), "is not in a git repository");
        assert_eq!(reason(&r, "unignored/target"), "is not ignored by git");
        // git itself does not report a folder holding tracked files as ignored
        // in every version, so either rejection is right.
        assert!(reason(&r, "tracked/target").contains("git"));
    }

    #[test]
    fn venv_without_dependency_file_stays_unticked() {
        let f = Fixture::new();
        f.write("py/.venv/pyvenv.cfg");
        f.write_text("py/.gitignore", ".venv\n");
        f.git("py", &["init", "-q"]);
        let r = f.scan(30);
        assert_eq!(r.candidates.len(), 1);
        assert!(!r.candidates[0].selected);
    }

    #[test]
    fn symlinked_artifacts_are_ignored() {
        let f = Fixture::new();
        f.write("app/Cargo.toml");
        f.write("elsewhere/data");
        let dev = f.home.join("Developer");
        std::os::unix::fs::symlink(dev.join("elsewhere"), dev.join("app/target")).unwrap();
        assert!(f.scan(30).candidates.is_empty());
    }
}
