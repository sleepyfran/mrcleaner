# mrcleaner

Cleanup the leftover trash and other unused files that are taking space
on your computer.

    cargo install --path .
    mrcleaner                      # checklist to go over and select/deselect
    mrcleaner --dry-run            # report only
    mrcleaner --dry-run --verbose  # includes what was skipped and why

## What's included

- **Project artifacts** (`target`, `build`, `node_modules`...), if the matching
  project file is beside them, git ignores them and tracks nothing if
  the repository has been idle for 14 days.
- **Package caches** at their default locations. Custom locations, such as a
  different `CARGO_HOME`, are not detected.
- **Xcode** DerivedData, and DeviceSupport replaced by a newer version for the
  same device.
- **AI agents**: logs of Claude Code, Codex, Copilot CLI, Antigravity CLI, Cursor and
  opencode while they are not running, and Claude Code scratchpads in
  `/private/tmp`.

Listed but defaults unticked: everything in `~/Library/Caches`, toolchains, simulator
runtimes, Xcode Archives, the local Maven repository and the session history of AI
agents (which goes to the Trash). Folders used by a
running program are unticked too.

Cloud folders, other volumes and symlinks are never entered. Every removal is logged to `~/Library/Logs/mrcleaner.log`.

## Config

If you need to configure it, add a `~/.config/mrcleaner/config.toml` file. These are the defaults:

```toml
project_roots = ["~/Developer"]
exclude = []       # never list anything at, inside or containing these
idle_days = 14
min_size_mb = 1
```
