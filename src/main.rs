mod agents;
mod caches;
mod clean;
mod config;
mod guard;
mod library;
mod model;
mod picker;
mod projects;
mod report;
mod size;
mod system;

use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::SystemTime;

use anyhow::{Context, Result, ensure};
use clap::Parser;

use guard::Guard;
use model::{Action, Candidate};
use report::{short, size, total};

/// Finds developer caches and build artifacts, and removes the ones you confirm.
#[derive(Parser)]
#[command(version)]
struct Cli {
    /// Only report what would be ticked.
    #[arg(long)]
    dry_run: bool,
    /// With --dry-run, also list what was skipped, and why.
    #[arg(short, long, requires = "dry_run")]
    verbose: bool,
    /// Config file [default: ~/.config/mrcleaner/config.toml]
    #[arg(long)]
    config: Option<PathBuf>,
}

fn main() -> Result<ExitCode> {
    let cli = Cli::parse();
    ensure!(
        cli.dry_run || (io::stdin().is_terminal() && io::stdout().is_terminal()),
        "the checklist needs a terminal; use --dry-run for a plain report"
    );
    let home = std::env::home_dir().context("cannot find the home directory")?;
    let config = config::Config::load(cli.config.as_deref(), &home)?;
    let guard = Guard::new(&home, &config.exclude)?;
    let now = SystemTime::now();

    eprintln!("Scanning...");
    let system = system::System::detect(&guard.home);
    let mut result = projects::scan(&config, &guard, now);
    result.merge(caches::scan(&guard, &system));
    result.merge(agents::scan(&guard, &system, config.idle_days, now));
    result.merge(library::scan(&guard, &system, config.idle_days, now));
    system.untick_in_use(&mut result.candidates);
    let min_bytes = config.min_size_mb * 1_000_000;

    if !cli.dry_run {
        for c in &mut result.candidates {
            c.identity = clean::identity(&c.path);
        }
        // Items too small to be shown can never be removed.
        result.candidates.retain(|c| c.bytes >= min_bytes);
        return interactive(result.candidates, &guard, now);
    }

    let printed = report::print(
        &mut io::stdout().lock(),
        &result,
        &guard.home,
        min_bytes,
        cli.verbose,
        now,
    );
    match printed {
        // Piping into `head` is not an error.
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(ExitCode::SUCCESS),
        other => {
            other?;
            Ok(ExitCode::SUCCESS)
        }
    }
}

fn interactive(mut items: Vec<Candidate>, guard: &Guard, now: SystemTime) -> Result<ExitCode> {
    if items.is_empty() {
        println!("Nothing to clean up.");
        return Ok(ExitCode::SUCCESS);
    }
    let accepted = picker::pick(&mut items, &guard.home, now)?;
    items.retain(|c| c.selected);
    if !accepted || items.is_empty() || !confirm(&items, guard)? {
        println!("Nothing was deleted.");
        return Ok(ExitCode::SUCCESS);
    }

    let mut log = clean::Log::open(&guard.home)?;
    let (mut deleted, mut trashed, mut problems) = (0, 0, 0);
    for c in &items {
        let path = short(&c.path, &guard.home);
        print!("{path} ... ");
        io::stdout().flush()?;
        match clean::remove(c, guard, &mut log)? {
            clean::Outcome::Removed if c.action == Action::Trash => {
                trashed += c.bytes;
                println!("moved to the Trash");
            }
            clean::Outcome::Removed => {
                deleted += c.bytes;
                println!("deleted");
            }
            clean::Outcome::Refused(reason) => {
                problems += 1;
                println!("left alone: {reason}");
            }
            clean::Outcome::Failed(reason) => {
                problems += 1;
                println!("FAILED, may be partly deleted: {reason}");
            }
        }
    }
    println!("\nDeleted up to {}.", size(deleted));
    if trashed > 0 {
        println!(
            "Moved {} to the Trash; empty it to free that space.",
            size(trashed)
        );
    }
    if problems > 0 {
        println!("{problems} items were not fully removed.");
    }
    println!("Log: {}", short(&log.path, &guard.home));
    Ok(if problems == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

fn confirm(items: &[Candidate], guard: &Guard) -> io::Result<bool> {
    let (trash, delete): (Vec<_>, Vec<_>) = items.iter().partition(|c| c.action == Action::Trash);
    for (title, group) in [("Delete permanently", delete), ("Move to the Trash", trash)] {
        if group.is_empty() {
            continue;
        }
        println!("\n{title} ({}):", size(total(group.iter().copied())));
        for c in group {
            println!("  {:>8}  {}", size(c.bytes), short(&c.path, &guard.home));
            for note in &c.notes {
                println!("            ! {note}");
            }
        }
    }
    print!(
        "\nRemove these {} items? Type yes to continue: ",
        items.len()
    );
    io::stdout().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    Ok(answer.trim().eq_ignore_ascii_case("yes"))
}
