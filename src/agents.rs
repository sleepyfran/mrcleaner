//! Logs, session history and temporary files of AI coding agents.

use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use rayon::prelude::*;

use crate::caches::child_dirs;
use crate::guard::Guard;
use crate::model::{Action, Candidate, Category, ScanResult};
use crate::size::measure;
use crate::system::System;

struct Agent {
    name: &'static str,
    /// Name of its command line program.
    command: &'static str,
    /// File name of its desktop app, when that shares the same folders.
    app: Option<&'static str>,
    rules: &'static [Rule],
}

struct Rule {
    what: &'static str,
    /// Relative to home. Always the exact folder, because its parent holds
    /// settings and credentials.
    path: &'static str,
    /// What is lost. `None` for logs and leftovers, the only ones ticked.
    loses: Option<&'static str>,
}

const fn logs(what: &'static str, path: &'static str) -> Rule {
    Rule {
        what,
        path,
        loses: None,
    }
}

const fn history(what: &'static str, path: &'static str, loses: &'static str) -> Rule {
    Rule {
        what,
        path,
        loses: Some(loses),
    }
}

const AGENTS: &[Agent] = &[
    Agent {
        name: "Claude Code",
        command: "claude",
        app: None,
        rules: &[
            logs("debug logs", ".claude/debug"),
            logs("shell snapshots", ".claude/shell-snapshots"),
            history(
                "sessions",
                ".claude/projects",
                "past sessions cannot be resumed, and what Claude remembers about your projects is lost",
            ),
            history(
                "file history",
                ".claude/file-history",
                "past sessions cannot be rewound",
            ),
            history(
                "pasted text",
                ".claude/paste-cache",
                "recalled prompts lose their pasted text",
            ),
        ],
    },
    Agent {
        name: "Codex",
        command: "codex",
        app: Some("Codex.app"),
        rules: &[
            logs("logs", ".codex/log"),
            history(
                "sessions",
                ".codex/sessions",
                "past sessions cannot be resumed",
            ),
            history(
                "archived sessions",
                ".codex/archived_sessions",
                "archived sessions cannot be restored",
            ),
        ],
    },
    Agent {
        name: "Copilot CLI",
        command: "copilot",
        app: None,
        rules: &[
            logs("logs", ".copilot/logs"),
            history(
                "sessions",
                ".copilot/session-state",
                "past sessions cannot be resumed",
            ),
        ],
    },
    Agent {
        name: "Antigravity CLI",
        command: "agy",
        app: None,
        rules: &[
            logs("logs", ".gemini/antigravity-cli/log"),
            logs("crash logs", ".gemini/antigravity-cli/crashes"),
            history(
                "artifacts",
                ".gemini/antigravity-cli/brain",
                "past conversations lose their plans and files",
            ),
            history(
                "conversations",
                ".gemini/antigravity-cli/conversations",
                "past conversations are lost",
            ),
        ],
    },
    Agent {
        name: "Antigravity",
        command: "antigravity",
        app: Some("Antigravity.app"),
        rules: &[
            history(
                "browser recordings",
                ".gemini/antigravity/browser_recordings",
                "browser recordings cannot be replayed",
            ),
            history(
                "artifacts",
                ".gemini/antigravity/brain",
                "past conversations lose their plans and files",
            ),
            history(
                "conversations",
                ".gemini/antigravity/conversations",
                "past conversations are lost",
            ),
        ],
    },
    Agent {
        name: "Antigravity IDE",
        command: "antigravity-ide",
        app: Some("Antigravity IDE.app"),
        rules: &[
            history(
                "browser recordings",
                ".gemini/antigravity-ide/browser_recordings",
                "browser recordings cannot be replayed",
            ),
            history(
                "artifacts",
                ".gemini/antigravity-ide/brain",
                "past conversations lose their plans and files",
            ),
            history(
                "conversations",
                ".gemini/antigravity-ide/conversations",
                "past conversations are lost",
            ),
        ],
    },
    Agent {
        name: "Gemini CLI",
        command: "gemini",
        app: None,
        rules: &[history(
            "sessions",
            ".gemini/tmp",
            "past sessions and shell history are lost",
        )],
    },
    Agent {
        name: "Cursor",
        command: "cursor",
        app: Some("Cursor.app"),
        rules: &[
            logs("logs", "Library/Application Support/Cursor/logs"),
            history(
                "snapshots",
                "Library/Application Support/Cursor/snapshots",
                "saved checkpoints are lost",
            ),
        ],
    },
    Agent {
        name: "opencode",
        command: "opencode",
        app: None,
        rules: &[
            logs("logs", ".local/share/opencode/log"),
            history(
                "snapshots",
                ".local/share/opencode/snapshot",
                "changes made in past sessions cannot be undone",
            ),
            history(
                "sessions",
                ".local/share/opencode/storage",
                "past sessions are lost",
            ),
            history(
                "tool output",
                ".local/share/opencode/tool-output",
                "past sessions lose their full tool output",
            ),
        ],
    },
];

pub fn scan(guard: &Guard, system: &System, idle_days: u64, now: SystemTime) -> ScanResult {
    let mut out = ScanResult::default();
    let mut found = Vec::new();
    for agent in AGENTS {
        let running = system.command_is_running(agent.command)
            || agent
                .app
                .is_some_and(|app| system.is_running(&format!("/{app}/Contents/")));
        for rule in agent.rules {
            let path = guard.home.join(rule.path);
            match guard.check(&path) {
                Ok(Some(_)) => found.push(candidate(agent, rule, path, running)),
                Ok(None) => {}
                Err(reason) => out.skip(path, reason),
            }
        }
    }
    let scratchpads = scratchpads(guard, &mut out);

    let idle = Duration::from_secs(idle_days * 86_400);
    out.candidates = found
        .into_par_iter()
        .map(|c| (c, false))
        .chain(scratchpads.into_par_iter().map(|c| (c, true)))
        .map(|(mut c, needs_idle)| {
            let usage = measure(&c.path);
            c.bytes = usage.bytes;
            c.last_used = usage.newest;
            if usage.unreadable > 0 {
                c.selected = false;
                c.notes
                    .push(format!("{} items could not be read", usage.unreadable));
            }
            // A date in the future counts as recent.
            let is_idle = usage
                .newest
                .and_then(|t| now.duration_since(t).ok())
                .is_some_and(|age| age >= idle);
            if needs_idle && !is_idle {
                c.selected = false;
                c.notes
                    .push("changed recently, a session may still need it".into());
            }
            c
        })
        .collect();
    out
}

fn candidate(agent: &Agent, rule: &Rule, path: PathBuf, running: bool) -> Candidate {
    Candidate {
        category: Category::Agent,
        label: format!("{} {}", agent.name, rule.what),
        path,
        selected: rule.loses.is_none() && !running,
        bytes: 0,
        last_used: None,
        cost: if rule.loses.is_none() {
            "not needed again"
        } else {
            "cannot be recreated"
        },
        notes: rule
            .loses
            .map(str::to_owned)
            .into_iter()
            .chain(running.then(|| format!("{} is running", agent.name)))
            .collect(),
        action: if rule.loses.is_none() {
            Action::Delete
        } else {
            Action::Trash
        },
        identity: None,
        in_use: false,
    }
}

/// Temporary folders of single Claude Code sessions: `s/<id>`, or
/// `<project path with dashes>/<session>`.
fn scratchpads(guard: &Guard, out: &mut ScanResult) -> Vec<Candidate> {
    let root = &guard.claude_tmp;
    match guard.check(root) {
        // Anyone can create folders in /tmp.
        Ok(Some(meta)) if meta.uid() != guard.uid => {
            out.skip(root, "belongs to another user");
            return Vec::new();
        }
        Ok(Some(_)) => {}
        Ok(None) => return Vec::new(),
        Err(reason) => {
            out.skip(root, reason);
            return Vec::new();
        }
    }
    let mut found = Vec::new();
    for (group, name) in child_dirs(root) {
        if name != "s" && !name.starts_with('-') {
            continue;
        }
        for (path, _) in child_dirs(&group) {
            match guard.check(&path) {
                Ok(Some(_)) => found.push(Candidate {
                    category: Category::Agent,
                    label: "Claude Code scratchpad".into(),
                    path,
                    selected: true,
                    bytes: 0,
                    last_used: None,
                    cost: "cannot be recreated",
                    notes: vec![],
                    action: Action::Trash,
                    identity: None,
                    in_use: false,
                }),
                Ok(None) => {}
                Err(reason) => out.skip(path, reason),
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::Path;

    fn fixture() -> (tempfile::TempDir, Guard) {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        fs::create_dir(&home).unwrap();
        let mut guard = Guard::new(&home, &[]).unwrap();
        guard.claude_tmp = fs::canonicalize(tmp.path()).unwrap().join("claude");
        (tmp, guard)
    }

    fn make(dir: &Path, days_old: u64) {
        fs::create_dir_all(dir).unwrap();
        let time = SystemTime::now() - Duration::from_secs(days_old * 86_400);
        fs::File::open(dir).unwrap().set_modified(time).unwrap();
    }

    fn system(processes: &[&str]) -> System {
        System {
            processes: processes.iter().map(|p| p.to_string()).collect(),
            ..System::default()
        }
    }

    #[test]
    fn ticks_logs_but_never_history() {
        let (_tmp, guard) = fixture();
        for agent in AGENTS {
            for rule in agent.rules {
                make(&guard.home.join(rule.path), 60);
            }
        }
        let r = scan(&guard, &system(&[]), 14, SystemTime::now());
        assert_eq!(
            r.candidates.len(),
            AGENTS.iter().map(|a| a.rules.len()).sum::<usize>()
        );
        for c in &r.candidates {
            assert_eq!(c.selected, c.action == Action::Delete, "{}", c.label);
            assert_eq!(c.selected, c.notes.is_empty(), "{}", c.label);
        }
    }

    #[test]
    fn unticks_logs_of_a_running_agent() {
        let (_tmp, guard) = fixture();
        make(&guard.home.join(".claude/debug"), 60);
        make(&guard.home.join(".copilot/logs"), 60);
        let r = scan(
            &guard,
            &system(&["/opt/bin/claude --resume"]),
            14,
            SystemTime::now(),
        );
        let ticked: Vec<_> = r.candidates.iter().filter(|c| c.selected).collect();
        assert_eq!(ticked.len(), 1);
        assert_eq!(ticked[0].label, "Copilot CLI logs");
    }

    #[test]
    fn ticks_only_idle_scratchpads() {
        let (_tmp, guard) = fixture();
        let root = &guard.claude_tmp;
        make(&root.join("s/old"), 20);
        make(&root.join("s/new"), 3);
        // Old outside, but with recent work inside.
        make(&root.join("s/busy/scratchpad"), 1);
        make(&root.join("s/busy"), 20);
        make(&root.join("-Users-me-app/session"), 20);
        make(&root.join("bash-edit-diff/x"), 20);
        let r = scan(&guard, &system(&[]), 14, SystemTime::now());
        let listed = |ticked: bool| {
            let mut v: Vec<_> = r
                .candidates
                .iter()
                .filter(|c| c.selected == ticked)
                .map(|c| c.path.strip_prefix(root).unwrap().to_str().unwrap())
                .collect();
            v.sort();
            v
        };
        assert_eq!(listed(true), ["-Users-me-app/session", "s/old"]);
        assert_eq!(listed(false), ["s/busy", "s/new"]);
    }

    #[test]
    fn ignores_a_temp_folder_of_someone_else_or_behind_a_symlink() {
        let (tmp, mut guard) = fixture();
        make(&guard.claude_tmp.join("s/old"), 20);
        let uid = guard.uid;
        guard.uid = uid + 1;
        let r = scan(&guard, &system(&[]), 14, SystemTime::now());
        assert!(r.candidates.is_empty());
        assert_eq!(r.skipped[0].reason, "belongs to another user");

        guard.uid = uid;
        let link = fs::canonicalize(tmp.path()).unwrap().join("link");
        std::os::unix::fs::symlink(&guard.claude_tmp, &link).unwrap();
        guard.claude_tmp = link;
        let r = scan(&guard, &system(&[]), 14, SystemTime::now());
        assert!(r.candidates.is_empty());
    }

    #[test]
    fn settings_and_credentials_are_not_covered() {
        for keep in [
            ".claude/settings.json",
            ".claude/.credentials.json",
            ".claude/plugins",
            ".claude/skills",
            ".claude/jobs",
            ".codex/auth.json",
            ".codex/config.toml",
            ".copilot/config.json",
            ".copilot/mcp-config.json",
            ".gemini/settings.json",
            ".gemini/antigravity-browser-profile",
            ".gemini/antigravity-cli/settings.json",
            "Library/Application Support/Cursor/User",
            ".local/share/opencode/auth.json",
        ] {
            let covered = AGENTS
                .iter()
                .flat_map(|a| a.rules)
                .any(|r| Path::new(keep).starts_with(r.path));
            assert!(!covered, "{keep}");
        }
    }
}
