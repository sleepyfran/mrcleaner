//! What is installed and what is running.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::model::Candidate;

#[derive(Debug, Clone)]
pub struct App {
    pub name: String,
    pub bundle_id: String,
    pub path: PathBuf,
}

#[derive(Debug, Default)]
pub struct System {
    pub apps: Vec<App>,
    /// Lowercase names of Homebrew formulae and casks.
    pub brew: HashSet<String>,
    /// Command line of every running process.
    pub processes: Vec<String>,
}

impl System {
    pub fn detect(home: &Path) -> System {
        let mut apps = Vec::new();
        for dir in [
            Path::new("/Applications"),
            Path::new("/System/Applications"),
            &home.join("Applications"),
        ] {
            find_apps(dir, 2, &mut apps);
        }
        let brew = ["/opt/homebrew", "/usr/local"]
            .iter()
            .flat_map(|p| ["Cellar", "Caskroom"].map(|d| Path::new(p).join(d)))
            .filter_map(|d| fs::read_dir(d).ok())
            .flat_map(|entries| entries.flatten())
            .map(|e| e.file_name().to_string_lossy().to_lowercase())
            .collect();
        let processes = processes().unwrap_or_default();
        System {
            apps,
            brew,
            processes,
        }
    }

    pub fn is_running(&self, needle: &str) -> bool {
        self.processes.iter().any(|p| p.contains(needle))
    }

    /// Whether a program with this file name runs, directly or as a script.
    pub fn command_is_running(&self, name: &str) -> bool {
        self.processes.iter().any(|p| {
            p.split_whitespace()
                .take(2)
                .any(|word| Path::new(word).file_name().is_some_and(|f| f == name))
        })
    }

    /// Unticks every candidate that a running process names in its command line.
    pub fn untick_in_use(&self, candidates: &mut [Candidate]) {
        for c in candidates {
            if self.processes.iter().any(|p| names_folder(p, &c.path)) {
                c.selected = false;
                c.in_use = true;
                c.notes.push("a running program is using it".into());
            }
        }
    }

    pub fn app_is_running(&self, app: &App) -> bool {
        self.is_running(&format!("{}/Contents/", app.path.display()))
    }
}

/// Whether a command line names something inside `folder`.
pub fn names_folder(process: &str, folder: &Path) -> bool {
    let inside = format!("{}/", folder.display());
    // /tmp is a symlink to /private/tmp, and programs use either name.
    process.contains(&inside)
        || inside
            .strip_prefix("/private")
            .is_some_and(|short| short.starts_with("/tmp/") && process.contains(short))
}

/// Command lines of running processes, plus the path of this program.
pub fn processes() -> Result<Vec<String>, String> {
    let output = Command::new("/bin/ps")
        .args(["-axww", "-o", "args="])
        .output()
        .map_err(|e| format!("cannot list running programs: {e}"))?;
    if !output.status.success() {
        return Err("cannot list running programs".into());
    }
    let mut lines: Vec<String> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::to_owned)
        .collect();
    if let Ok(exe) = std::env::current_exe() {
        lines.push(exe.display().to_string());
    }
    Ok(lines)
}

fn find_apps(dir: &Path, depth: u32, apps: &mut Vec<App>) {
    #[derive(serde::Deserialize)]
    struct Info {
        #[serde(rename = "CFBundleIdentifier")]
        id: String,
    }
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.extension().is_some_and(|e| e == "app") {
            if let Ok(info) = plist::from_file::<_, Info>(path.join("Contents/Info.plist")) {
                apps.push(App {
                    name: path
                        .file_stem()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into(),
                    bundle_id: info.id,
                    path,
                });
            }
        } else if depth > 1 && path.is_dir() {
            find_apps(&path, depth - 1, apps);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Category;

    #[test]
    fn unticks_folders_with_running_programs() {
        let item = |path: &str| Candidate {
            category: Category::PackageCache,
            label: String::new(),
            path: path.into(),
            selected: true,
            bytes: 0,
            last_used: None,
            cost: "",
            notes: vec![],
            action: crate::model::Action::Delete,
            identity: None,
            in_use: false,
        };
        let system = System {
            processes: vec!["node /Users/me/.npm/_npx/ab/server.js".into()],
            ..System::default()
        };
        let mut items = [item("/Users/me/.npm/_npx"), item("/Users/me/.npm/_np")];
        system.untick_in_use(&mut items);
        assert!(!items[0].selected);
        assert!(items[1].selected);
    }

    #[test]
    fn recognises_both_names_of_the_temp_folder() {
        let folder = Path::new("/private/tmp/claude-501/s/1");
        assert!(names_folder("/private/tmp/claude-501/s/1/app", folder));
        assert!(names_folder("node /tmp/claude-501/s/1/app.js", folder));
        assert!(!names_folder("node /tmp/claude-501/s/12/app.js", folder));
    }

    #[test]
    fn finds_running_commands() {
        let system = System {
            processes: vec!["node /opt/bin/codex".into(), "vim a b claude".into()],
            ..System::default()
        };
        assert!(system.command_is_running("codex"));
        assert!(!system.command_is_running("claude"));
    }
}
