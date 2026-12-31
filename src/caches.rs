//! Caches and toolchains at known locations.

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use rayon::prelude::*;
use serde::Deserialize;

use crate::guard::Guard;
use crate::model::{Action, Candidate, Category, ScanResult};
use crate::size::measure;
use crate::system::System;

struct Rule {
    category: Category,
    label: &'static str,
    /// Relative to home. Always the exact cache folder, because its parent
    /// often holds settings, credentials or installed programs.
    path: &'static str,
    ticked: bool,
    cost: &'static str,
    note: Option<&'static str>,
    action: Action,
}

fn cache(label: &'static str, path: &'static str) -> Rule {
    Rule {
        category: Category::PackageCache,
        label,
        path,
        ticked: true,
        cost: "re-download",
        note: None,
        action: Action::Delete,
    }
}

fn rules() -> Vec<Rule> {
    vec![
        cache("npm cache", ".npm/_cacache"),
        cache("npx packages", ".npm/_npx"),
        cache("pnpm store", "Library/pnpm/store"),
        cache("Gradle caches", ".gradle/caches"),
        Rule {
            action: Action::GoClean,
            ..cache("Go modules", "go/pkg/mod")
        },
        cache("NuGet packages", ".nuget/packages"),
        cache("uv cache", ".cache/uv"),
        cache("Cargo registry archives", ".cargo/registry/cache"),
        cache("Cargo registry sources", ".cargo/registry/src"),
        cache("Cargo registry index", ".cargo/registry/index"),
        cache("Cargo git repositories", ".cargo/git/db"),
        cache("Cargo git checkouts", ".cargo/git/checkouts"),
        Rule {
            ticked: false,
            note: Some(
                "also holds anything you published with `mvn install` or publishToMavenLocal",
            ),
            action: Action::Trash,
            ..cache("Maven repository", ".m2/repository")
        },
        Rule {
            ticked: false,
            ..cache("Gradle distributions", ".gradle/wrapper/dists")
        },
        Rule {
            category: Category::Xcode,
            cost: "rebuild",
            ..cache("Xcode DerivedData", "Library/Developer/Xcode/DerivedData")
        },
        Rule {
            category: Category::Xcode,
            ticked: false,
            cost: "cannot be recreated",
            note: Some("may hold the dSYMs of apps you shipped"),
            action: Action::Trash,
            ..cache("Xcode Archives", "Library/Developer/Xcode/Archives")
        },
        Rule {
            category: Category::Toolchain,
            ticked: false,
            ..cache("Gradle JDKs", ".gradle/jdks")
        },
    ]
}

pub fn scan(guard: &Guard, system: &System) -> ScanResult {
    let mut items: Vec<Candidate> = rules()
        .into_iter()
        .map(|r| Candidate {
            category: r.category,
            label: r.label.into(),
            path: guard.home.join(r.path),
            selected: r.ticked,
            bytes: 0,
            last_used: None,
            cost: r.cost,
            notes: r.note.iter().map(|n| n.to_string()).collect(),
            action: r.action,
            identity: None,
            in_use: false,
        })
        .collect();
    items.extend(device_support(guard));
    items.extend(versions(guard));

    let checked: Vec<_> = items
        .into_par_iter()
        .map(|mut c| {
            let state = guard.check(&c.path);
            if let Ok(Some(_)) = state {
                let usage = measure(&c.path);
                c.bytes = usage.bytes;
                c.last_used = usage.newest;
                if usage.unreadable > 0 {
                    c.selected = false;
                    c.notes
                        .push(format!("{} items could not be read", usage.unreadable));
                }
                c.notes.extend(running(&c, system));
            }
            (c, state)
        })
        .collect();
    let mut out = ScanResult::default();
    for (c, state) in checked {
        match state {
            Ok(Some(_)) => out.candidates.push(c),
            Ok(None) => {}
            Err(reason) => out.skip(c.path, reason),
        }
    }
    simulator_runtimes(&mut out);
    out
}

fn running(c: &Candidate, system: &System) -> Option<String> {
    let (needle, name) = if c.category == Category::Xcode {
        ("/Xcode.app/Contents/MacOS/Xcode", "Xcode")
    } else if c.label.starts_with("Gradle") {
        ("GradleDaemon", "a Gradle daemon")
    } else {
        return None;
    };
    system
        .is_running(needle)
        .then(|| format!("{name} is running"))
}

pub fn child_dirs(dir: &std::path::Path) -> Vec<(PathBuf, String)> {
    let mut dirs: Vec<_> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| Some((e.path(), e.file_name().into_string().ok()?)))
        .collect();
    dirs.sort();
    dirs
}

/// Splits `iPhone10,1 16.7.2 (20H115)` into model and version. Older Xcodes
/// leave the model out.
fn parse_device_support(name: &str) -> Option<(&str, Vec<u32>)> {
    let before_build = name.split(" (").next()?;
    let (model, version) = before_build.rsplit_once(' ').unwrap_or(("", before_build));
    let version: Result<Vec<u32>, _> = version.split('.').map(str::parse).collect();
    Some((model, version.ok()?))
}

fn device_support(guard: &Guard) -> Vec<Candidate> {
    let mut out = Vec::new();
    for platform in ["iOS", "watchOS", "tvOS", "visionOS"] {
        let dir = guard
            .home
            .join(format!("Library/Developer/Xcode/{platform} DeviceSupport"));
        let dirs = child_dirs(&dir);
        let mut newest: HashMap<&str, Vec<u32>> = HashMap::new();
        for (_, name) in &dirs {
            if let Some((model, version)) = parse_device_support(name) {
                let best = newest.entry(model).or_default();
                *best = version.max(std::mem::take(best));
            }
        }
        for (path, name) in &dirs {
            // Only a version that a newer one for the same device replaces is ticked.
            let old = parse_device_support(name).is_some_and(|(m, v)| v < newest[m]);
            out.push(Candidate {
                category: Category::Xcode,
                label: format!("{platform} DeviceSupport"),
                path: path.clone(),
                selected: old,
                bytes: 0,
                last_used: None,
                cost: "recreated when such a device connects",
                notes: if old {
                    vec![]
                } else {
                    vec!["newest for this device".into()]
                },
                action: Action::Delete,
                identity: None,
                in_use: false,
            });
        }
    }
    out
}

/// Installed versions of SDKs and runtimes. Which ones projects need is
/// unknown, so none are ticked.
fn versions(guard: &Guard) -> Vec<Candidate> {
    let fnm = guard.home.join(".local/share/fnm");
    let default = fs::canonicalize(fnm.join("aliases/default")).ok();
    [
        ("Android NDK", guard.home.join("Library/Android/sdk/ndk")),
        ("Node (fnm)", fnm.join("node-versions")),
    ]
    .into_iter()
    .flat_map(|(label, dir)| child_dirs(&dir).into_iter().map(move |(p, _)| (label, p)))
    .map(|(label, path)| Candidate {
        category: Category::Toolchain,
        label: label.into(),
        selected: false,
        bytes: 0,
        last_used: None,
        cost: "re-download",
        notes: default
            .iter()
            .filter(|d| d.starts_with(&path))
            .map(|_| "your default version".into())
            .collect(),
        action: Action::Delete,
        identity: None,
        in_use: false,
        path,
    })
    .collect()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Runtime {
    path: PathBuf,
    platform_identifier: String,
    version: String,
    #[serde(default)]
    size_bytes: u64,
    #[serde(default)]
    deletable: bool,
    last_used_at: Option<String>,
}

fn parse_runtimes(json: &[u8]) -> serde_json::Result<Vec<Candidate>> {
    let runtimes: HashMap<String, Runtime> = serde_json::from_slice(json)?;
    Ok(runtimes
        .into_iter()
        .filter(|(_, r)| r.deletable)
        .map(|(id, r)| {
            let platform = match r.platform_identifier.as_str() {
                "com.apple.platform.iphonesimulator" => "iOS",
                "com.apple.platform.watchsimulator" => "watchOS",
                "com.apple.platform.appletvsimulator" => "tvOS",
                "com.apple.platform.xrsimulator" => "visionOS",
                other => other,
            };
            Candidate {
                category: Category::Xcode,
                label: format!("{platform} {} simulator", r.version),
                path: r.path,
                selected: false,
                bytes: r.size_bytes,
                last_used: None,
                cost: "re-download",
                notes: r
                    .last_used_at
                    .iter()
                    .map(|t| format!("last used {}", t.split('T').next().unwrap_or(t)))
                    .collect(),
                action: Action::SimulatorRuntime(id),
                identity: None,
                in_use: false,
            }
        })
        .collect())
}

fn simulator_runtimes(out: &mut ScanResult) {
    // Without this check, xcrun can pop up an installer dialog.
    let has_tools = Command::new("/usr/bin/xcode-select")
        .arg("-p")
        .output()
        .is_ok_and(|o| o.status.success());
    if !has_tools {
        return;
    }
    let result = Command::new("/usr/bin/xcrun")
        .args(["simctl", "runtime", "list", "-j"])
        .output();
    let problem = match result {
        Ok(o) if o.status.success() => match parse_runtimes(&o.stdout) {
            Ok(found) => return out.candidates.extend(found),
            Err(e) => format!("unexpected simctl output: {e}"),
        },
        Ok(_) => "simctl failed".into(),
        Err(e) => format!("simctl could not be run: {e}"),
    };
    out.skip("simulator runtimes", problem);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_device_support_names() {
        assert_eq!(
            parse_device_support("iPhone10,1 16.7.2 (20H115)"),
            Some(("iPhone10,1", vec![16, 7, 2]))
        );
        assert_eq!(
            parse_device_support("16.4 (20E247)"),
            Some(("", vec![16, 4]))
        );
        assert_eq!(parse_device_support("Something else"), None);
    }

    #[test]
    fn ticks_only_superseded_device_support() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("Library/Developer/Xcode/iOS DeviceSupport");
        for name in [
            "iPhone10,1 16.10 (B)",
            "iPhone10,1 16.9 (A)",
            "iPad1,1 17.0 (C)",
            "odd",
        ] {
            fs::create_dir_all(dir.join(name)).unwrap();
        }
        let guard = Guard::new(tmp.path(), &[]).unwrap();
        let ticked: Vec<_> = device_support(&guard)
            .into_iter()
            .filter(|c| c.selected)
            .map(|c| c.path.file_name().unwrap().to_owned())
            .collect();
        assert_eq!(ticked, ["iPhone10,1 16.9 (A)"]);
    }

    #[test]
    fn library_caches_have_no_fixed_rule() {
        assert!(
            rules()
                .iter()
                .all(|r| !r.path.starts_with("Library/Caches"))
        );
    }

    #[test]
    fn credentials_and_settings_next_to_caches_are_not_covered() {
        for keep in [
            ".gradle/gradle.properties",
            ".cargo/credentials.toml",
            ".cargo/bin",
            ".m2/settings.xml",
            ".local/share/uv/tools",
        ] {
            let keep = std::path::Path::new(keep);
            assert!(
                rules().iter().all(|r| !keep.starts_with(r.path)),
                "{}",
                keep.display()
            );
        }
    }

    #[test]
    fn parses_simulator_runtimes() {
        let json = br#"{"X": {"path": "/a.dmg", "version": "18.2", "sizeBytes": 5,
            "platformIdentifier": "com.apple.platform.iphonesimulator", "deletable": true,
            "lastUsedAt": "2025-01-02T03:04:05Z"},
            "Y": {"path": "/b.dmg", "version": "1", "platformIdentifier": "p"}}"#;
        let found = parse_runtimes(json).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].label, "iOS 18.2 simulator");
        assert_eq!(found[0].notes, ["last used 2025-01-02"]);
        assert!(!found[0].selected);
    }
}
