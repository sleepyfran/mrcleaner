//! `~/Library/Caches`. Ownership here is guesswork, so nothing is ever ticked.

use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime};

use rayon::prelude::*;

use crate::guard::Guard;
use crate::model::{Action, Candidate, Category, ScanResult};
use crate::size::measure;
use crate::system::{App, System};

/// Folder name -> name of the app or Homebrew package that owns it.
const ALIASES: &[(&str, &str)] = &[
    ("BraveSoftware", "Brave Browser"),
    ("Google", "Google Chrome"),
    ("Mozilla", "Firefox"),
    ("com.docker.sandboxes", "Docker"),
    ("dev.kdrag0n.MacVirt", "OrbStack"),
];

/// Caches of command line tools, which have no app to match.
const TOOLS: &[(&str, &str)] = &[
    ("pip", "pip"),
    ("Homebrew", "Homebrew"),
    ("Yarn", "Yarn"),
    ("pnpm", "pnpm"),
    ("go-build", "Go"),
    ("org.swift.swiftpm", "SwiftPM"),
    ("claude-cli-nodejs", "Claude Code"),
    ("copilot", "Copilot CLI"),
    ("antigravity", "Antigravity"),
    ("ms-playwright", "Playwright"),
    ("CocoaPods", "CocoaPods"),
];

/// Part of macOS despite lacking the `com.apple.` prefix.
const MACOS: &[&str] = &[
    "AMSDataMigratorTool",
    "Animoji",
    "CloudKit",
    "FamilyCircle",
    "GameKit",
    "GameStoreKit",
    "GeoServices",
    "JetPackResourceBundles",
    "PassKit",
    "TemporaryItems",
    "askpermissiond",
    "familycircled",
    "mbuseragent",
    "softwareupdate",
    "ssu",
];

#[derive(Debug)]
enum Owner<'a> {
    MacOs,
    App(&'a App),
    Tool(&'static str),
    Brew,
    Unknown,
}

fn owner<'a>(name: &str, system: &'a System) -> Owner<'a> {
    if name.starts_with("com.apple.")
        || MACOS.contains(&name)
        || name.starts_with("PFSceneTaxonomyData")
    {
        return Owner::MacOs;
    }
    let alias = ALIASES.iter().find(|(n, _)| *n == name).map(|(_, a)| *a);
    let lower = name.to_lowercase();
    let app = system.apps.iter().find(|app| {
        let id = app.bundle_id.to_lowercase();
        lower == id
            || lower.starts_with(&format!("{id}."))
            || app.name.eq_ignore_ascii_case(name)
            || alias.is_some_and(|a| app.name.eq_ignore_ascii_case(a))
    });
    if let Some(app) = app {
        return Owner::App(app);
    }
    if let Some((_, tool)) = TOOLS.iter().find(|(n, _)| *n == name) {
        return Owner::Tool(tool);
    }
    if system.brew.contains(&lower) {
        return Owner::Brew;
    }
    Owner::Unknown
}

pub fn scan(guard: &Guard, system: &System, idle_days: u64, now: SystemTime) -> ScanResult {
    let mut out = ScanResult::default();
    let caches = guard.home.join("Library/Caches");
    let entries = match fs::read_dir(&caches) {
        Ok(e) => e,
        Err(e) => {
            out.skip(caches, format!("cannot be read: {e}"));
            return out;
        }
    };
    let mut listed = Vec::new();
    for entry in entries.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let owner = owner(&name, system);
        if matches!(owner, Owner::MacOs) {
            continue;
        }
        match guard.check(&entry.path()) {
            Ok(Some(_)) => listed.push((entry.path(), name, owner)),
            Ok(None) => {}
            Err(reason) => out.skip(entry.path(), reason),
        }
    }
    let idle = Duration::from_secs(idle_days * 86_400);
    out.candidates = listed
        .into_par_iter()
        .map(|(path, name, owner)| {
            let usage = measure(&path);
            let mut notes = Vec::new();
            let label = match &owner {
                Owner::App(app) => {
                    if system.app_is_running(app) {
                        notes.push(format!("{} is running", app.name));
                    }
                    format!("{} (installed)", app.name)
                }
                Owner::Tool(tool) => format!("{tool} (tool)"),
                Owner::Brew => format!("{name} (Homebrew)"),
                Owner::MacOs | Owner::Unknown => {
                    let support = guard.home.join("Library/Application Support").join(&name);
                    let latest = usage.newest.max(newest_shallow(&support));
                    if latest.is_some_and(|t| now.duration_since(t).map_or(true, |a| a < idle)) {
                        notes.push("no app found, but its data changed recently".into());
                        format!("{name} (unknown, in use)")
                    } else {
                        format!("{name} (possibly orphaned)")
                    }
                }
            };
            if usage.unreadable > 0 {
                notes.push(format!("{} items could not be read", usage.unreadable));
            }
            Candidate {
                category: Category::LibraryCache,
                label,
                path,
                selected: false,
                bytes: usage.bytes,
                last_used: usage.newest,
                cost: "recreated by its owner",
                notes,
                action: match owner {
                    Owner::MacOs | Owner::Unknown => Action::Trash,
                    _ => Action::Delete,
                },
                identity: None,
                in_use: false,
            }
        })
        .collect();
    out
}

/// Newest change to a folder or its direct children.
fn newest_shallow(dir: &Path) -> Option<SystemTime> {
    let own = fs::metadata(dir).ok()?.modified().ok();
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.metadata().ok()?.modified().ok())
        .max()
        .max(own)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn system() -> System {
        let app = |name: &str, id: &str| App {
            name: name.into(),
            bundle_id: id.into(),
            path: format!("/Applications/{name}.app").into(),
        };
        System {
            apps: vec![
                app("Brave Browser", "com.brave.Browser"),
                app("Raycast", "com.raycast.macos"),
                app("Firefox", "org.mozilla.firefox"),
            ],
            brew: ["calibre".to_string()].into(),
            processes: vec!["/Applications/Raycast.app/Contents/MacOS/Raycast".into()],
        }
    }

    #[test]
    fn recognises_owners() {
        let s = system();
        assert!(matches!(owner("com.apple.python", &s), Owner::MacOs));
        assert!(matches!(owner("GeoServices", &s), Owner::MacOs));
        for name in [
            "BraveSoftware",
            "com.raycast.macos",
            "com.raycast.macos.pasteboard",
            "Firefox",
            "Mozilla",
        ] {
            assert!(matches!(owner(name, &s), Owner::App(_)), "{name}");
        }
        assert!(matches!(owner("pip", &s), Owner::Tool("pip")));
        assert!(matches!(owner("calibre", &s), Owner::Brew));
        assert!(matches!(owner("com.raycast.macosx", &s), Owner::Unknown));
        assert!(matches!(owner("sometool", &s), Owner::Unknown));
    }

    #[test]
    fn nothing_is_ticked_and_recent_app_data_means_in_use() {
        let tmp = tempfile::tempdir().unwrap();
        let home = fs::canonicalize(tmp.path()).unwrap();
        for d in ["Caches/sometool", "Caches/gone", "Caches/com.raycast.macos"] {
            let d = home.join("Library").join(d);
            fs::create_dir_all(&d).unwrap();
            let old = SystemTime::now() - Duration::from_secs(60 * 86_400);
            fs::File::open(&d).unwrap().set_modified(old).unwrap();
        }
        fs::create_dir_all(home.join("Library/Application Support/sometool")).unwrap();
        let guard = Guard::new(&home, &[]).unwrap();
        let r = scan(&guard, &system(), 14, SystemTime::now());
        assert_eq!(r.candidates.len(), 3);
        assert!(r.candidates.iter().all(|c| !c.selected));
        let labels: Vec<_> = r.candidates.iter().map(|c| c.label.as_str()).collect();
        assert!(labels.contains(&"sometool (unknown, in use)"), "{labels:?}");
        assert!(labels.contains(&"gone (possibly orphaned)"), "{labels:?}");
        let raycast = r.candidates.iter().find(|c| c.label.starts_with("Raycast"));
        assert_eq!(raycast.unwrap().notes, ["Raycast is running"]);
    }
}
