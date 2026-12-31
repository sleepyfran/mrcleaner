//! Removes confirmed candidates, one at a time, re-checking each one first.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::SystemTime;

use anyhow::{Context, Result};

use crate::guard::Guard;
use crate::model::{Action, Candidate, Category};
use crate::size::measure;
use crate::{projects, system};

pub fn identity(path: &Path) -> Option<(u64, u64)> {
    let meta = fs::symlink_metadata(path).ok()?;
    Some((meta.dev(), meta.ino()))
}

/// Append-only record of every removal, one JSON object per line.
pub struct Log {
    file: File,
    pub path: PathBuf,
}

impl Log {
    pub fn open(home: &Path) -> Result<Log> {
        let path = home.join("Library/Logs/mrcleaner.log");
        fs::create_dir_all(path.parent().unwrap_or(home))
            .and_then(|()| OpenOptions::new().create(true).append(true).open(&path))
            .map(|file| Log {
                file,
                path: path.clone(),
            })
            .with_context(|| format!("cannot open the log {}", path.display()))
    }

    fn write(&mut self, event: &str, c: &Candidate, detail: Option<&str>) -> io::Result<()> {
        let line = serde_json::json!({
            "time": humantime::format_rfc3339_seconds(SystemTime::now()).to_string(),
            "event": event,
            "action": format!("{:?}", c.action),
            "path": c.path.to_string_lossy(),
            "estimated_bytes": c.bytes,
            "detail": detail,
        });
        writeln!(self.file, "{line}")
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Removed,
    /// A check failed, so nothing was touched.
    Refused(String),
    /// Removal started and failed, so part of it may be gone.
    Failed(String),
}

/// Checks and removes one candidate. An error means the log failed, and the
/// caller must stop.
pub fn remove(c: &Candidate, guard: &Guard, log: &mut Log) -> Result<Outcome> {
    let outcome = match check(c, guard) {
        Err(reason) => Outcome::Refused(reason),
        Ok(()) => {
            log.write("start", c, None)
                .context("cannot write to the log")?;
            match act(c, guard) {
                Ok(()) => Outcome::Removed,
                Err(e) => Outcome::Failed(e),
            }
        }
    };
    let (event, detail) = match &outcome {
        Outcome::Removed => ("removed", None),
        Outcome::Refused(r) => ("refused", Some(r.as_str())),
        Outcome::Failed(r) => ("failed", Some(r.as_str())),
    };
    log.write(event, c, detail)
        .context("cannot write to the log")?;
    Ok(outcome)
}

fn check(c: &Candidate, guard: &Guard) -> Result<(), String> {
    if let Action::SimulatorRuntime(_) = c.action {
        // Not a folder of ours: simctl does its own checks.
        return Ok(());
    }
    let scratchpad = guard.is_scratchpad(&c.path);
    if !scratchpad && (c.path == guard.home || !c.path.starts_with(&guard.home)) {
        return Err("is outside the home folder".into());
    }
    if guard.check(&c.path)?.is_none() {
        return Err("no longer exists".into());
    }
    if c.identity.is_none() || identity(&c.path) != c.identity {
        return Err("was replaced since the scan".into());
    }
    if c.category == Category::Project {
        projects::recheck(&c.path)?;
    }
    if scratchpad && measure(&c.path).newest != c.last_used {
        return Err("changed since the scan".into());
    }
    if !c.in_use
        && system::processes()?
            .iter()
            .any(|p| system::names_folder(p, &c.path))
    {
        return Err("a program started using it since the scan".into());
    }
    let mounts = Command::new("/sbin/mount")
        .output()
        .map_err(|e| format!("cannot list mounted volumes: {e}"))?;
    if !mounts.status.success() {
        return Err("cannot list mounted volumes".into());
    }
    if has_mount(&String::from_utf8_lossy(&mounts.stdout), &c.path) {
        return Err("has another volume mounted inside".into());
    }
    Ok(())
}

/// Reads `mount` output: `<device> on <path> (<options>)`.
fn has_mount(mounts: &str, path: &Path) -> bool {
    mounts
        .lines()
        .filter_map(|l| Some(l.split_once(" on ")?.1.rsplit_once(" (")?.0))
        .any(|m| Path::new(m).starts_with(path))
}

fn act(c: &Candidate, guard: &Guard) -> Result<(), String> {
    match &c.action {
        // The standard library removes symlinks themselves, never their targets.
        Action::Delete => fs::remove_dir_all(&c.path).map_err(|e| e.to_string()),
        Action::Trash => {
            let mut ctx = trash::TrashContext::default();
            // The default drives Finder, which needs a permission prompt.
            use trash::macos::{DeleteMethod, TrashContextExtMacos};
            ctx.set_delete_method(DeleteMethod::NsFileManager);
            ctx.delete(&c.path).map_err(|e| e.to_string())
        }
        Action::GoClean => {
            // Point Go at the folder that was checked, whatever its settings say.
            run(Command::new("go")
                .args(["clean", "-modcache"])
                .env("GOMODCACHE", &c.path)
                .env("GOTOOLCHAIN", "local")
                .env("GOFLAGS", "")
                .current_dir(&guard.home))
        }
        Action::SimulatorRuntime(id) => {
            return run(Command::new("/usr/bin/xcrun").args(["simctl", "runtime", "delete", id]));
        }
    }?;
    if fs::symlink_metadata(&c.path).is_ok() {
        return Err("the folder is still there".into());
    }
    Ok(())
}

fn run(cmd: &mut Command) -> Result<(), String> {
    let program = cmd.get_program().to_string_lossy().into_owned();
    let output = cmd
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run {program}: {e}"))?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    Err(format!(
        "{program} failed: {}",
        stderr.lines().next().unwrap_or("no message")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        _tmp: tempfile::TempDir,
        guard: Guard,
        log: Log,
    }

    impl Fixture {
        fn new() -> Fixture {
            let tmp = tempfile::tempdir().unwrap();
            let guard = Guard::new(tmp.path(), &[]).unwrap();
            let log = Log::open(&guard.home).unwrap();
            Fixture {
                _tmp: tmp,
                guard,
                log,
            }
        }

        fn candidate(&self, rel: &str, category: Category) -> Candidate {
            let path = self.guard.home.join(rel);
            fs::create_dir_all(path.join("sub")).unwrap();
            fs::write(path.join("sub/file"), "x").unwrap();
            Candidate {
                category,
                label: String::new(),
                selected: true,
                bytes: 1,
                last_used: None,
                cost: "",
                notes: vec![],
                action: Action::Delete,
                identity: identity(&path),
                in_use: false,
                path,
            }
        }

        fn remove(&mut self, c: &Candidate) -> Outcome {
            remove(c, &self.guard, &mut self.log).unwrap()
        }

        fn log_text(&self) -> String {
            fs::read_to_string(&self.log.path).unwrap()
        }
    }

    fn refused(o: Outcome, why: &str) {
        assert!(
            matches!(&o, Outcome::Refused(r) if r.contains(why)),
            "{o:?}"
        );
    }

    #[test]
    fn removes_and_logs_without_following_symlinks() {
        let mut f = Fixture::new();
        let c = f.candidate(".npm/_cacache", Category::PackageCache);
        let keep = f.candidate("keep", Category::PackageCache);
        std::os::unix::fs::symlink(&keep.path, c.path.join("link")).unwrap();
        assert_eq!(f.remove(&c), Outcome::Removed);
        assert!(!c.path.exists() && c.path.parent().unwrap().exists());
        assert!(keep.path.join("sub/file").exists());
        let log = f.log_text();
        let events: Vec<serde_json::Value> = log
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(events[0]["event"], "start");
        assert_eq!(events[1]["event"], "removed");
    }

    #[test]
    fn refuses_a_folder_swapped_since_the_scan() {
        let mut f = Fixture::new();
        let c = f.candidate("cache", Category::PackageCache);
        fs::rename(&c.path, f.guard.home.join("old")).unwrap();
        fs::create_dir(&c.path).unwrap();
        refused(f.remove(&c), "replaced");
        assert!(c.path.exists());

        fs::remove_dir(&c.path).unwrap();
        std::os::unix::fs::symlink(f.guard.home.join("old"), &c.path).unwrap();
        refused(f.remove(&c), "symlink");
        assert!(f.guard.home.join("old/sub/file").exists());
    }

    #[test]
    fn refuses_home_and_anything_outside_it() {
        let mut f = Fixture::new();
        let mut c = f.candidate("cache", Category::PackageCache);
        c.path = f.guard.home.clone();
        refused(f.remove(&c), "outside");
        let other = tempfile::tempdir().unwrap();
        c.path = fs::canonicalize(other.path()).unwrap();
        c.identity = identity(&c.path);
        refused(f.remove(&c), "outside");
        assert!(c.path.exists());
    }

    #[test]
    fn removes_only_unchanged_session_folders_from_the_claude_temp_folder() {
        let mut f = Fixture::new();
        let tmp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        f.guard.claude_tmp = root.clone();
        let mut c = f.candidate("unused", Category::Agent);
        for path in [root.clone(), root.join("s"), root.join("s/1/scratchpad")] {
            fs::create_dir_all(&path).unwrap();
            c.identity = identity(&path);
            c.path = path;
            refused(f.remove(&c), "outside");
        }
        c.path = root.join("s/1");
        c.identity = identity(&c.path);
        refused(f.remove(&c), "changed since");
        c.last_used = measure(&c.path).newest;
        assert_eq!(f.remove(&c), Outcome::Removed);
        assert!(root.join("s").exists());
    }

    #[test]
    fn refuses_a_project_folder_that_lost_its_proof() {
        let mut f = Fixture::new();
        let c = f.candidate("Developer/app/target", Category::Project);
        refused(f.remove(&c), "no longer looks like");
        fs::write(f.guard.home.join("Developer/app/Cargo.toml"), "").unwrap();
        refused(f.remove(&c), "git repository");
        assert!(c.path.join("sub/file").exists());
    }

    #[test]
    fn refuses_a_folder_a_program_started_using() {
        let mut f = Fixture::new();
        let mut c = f.candidate("cache", Category::PackageCache);
        let mut child = Command::new("/usr/bin/tail")
            .arg("-f")
            .arg(c.path.join("sub/file"))
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let first = f.remove(&c);
        // Ticking it despite the warning is the user's call.
        c.in_use = true;
        let second = f.remove(&c);
        child.kill().unwrap();
        child.wait().unwrap();
        refused(first, "started using");
        assert_eq!(second, Outcome::Removed);
    }

    #[test]
    fn finds_mounts_inside_a_folder() {
        let mounts = "/dev/disk3s1 on / (apfs, local)\n/dev/disk9 on /Users/me/a b (1)/x (hfs)\n";
        assert!(has_mount(mounts, Path::new("/Users/me/a b (1)")));
        assert!(!has_mount(mounts, Path::new("/Users/me/a")));
    }
}
