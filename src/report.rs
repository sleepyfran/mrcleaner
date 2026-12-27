use std::io::{self, Write};
use std::path::Path;
use std::time::SystemTime;

use crate::model::{Candidate, Category, ScanResult};

pub fn size(bytes: u64) -> String {
    const MB: f64 = 1e6;
    let b = bytes as f64;
    if b >= 1e9 {
        format!("{:.1} GB", b / 1e9)
    } else {
        format!("{:.0} MB", b / MB)
    }
}

pub fn age(t: Option<SystemTime>, now: SystemTime) -> String {
    match t.map(|t| now.duration_since(t)) {
        None => "-".into(),
        Some(Err(_)) => "today".into(),
        Some(Ok(d)) => match d.as_secs() / 86_400 {
            0 => "today".into(),
            n => format!("{n}d"),
        },
    }
}

pub fn short(path: &Path, home: &Path) -> String {
    let text = match path.strip_prefix(home) {
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => path.display().to_string(),
    };
    // Keep control characters in file names away from the terminal.
    text.chars()
        .map(|c| if c.is_control() { '?' } else { c })
        .collect()
}

pub fn total<'a>(items: impl Iterator<Item = &'a Candidate>) -> u64 {
    items.map(|c| c.bytes).sum()
}

pub fn print(
    out: &mut impl Write,
    result: &ScanResult,
    home: &Path,
    min_bytes: u64,
    verbose: bool,
    now: SystemTime,
) -> io::Result<()> {
    let (shown, small): (Vec<_>, Vec<_>) =
        result.candidates.iter().partition(|c| c.bytes >= min_bytes);
    for category in Category::ALL {
        let mut items: Vec<_> = shown.iter().filter(|c| c.category == category).collect();
        if items.is_empty() {
            continue;
        }
        items.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.path.cmp(&b.path)));
        writeln!(
            out,
            "\n{} - {} ticked of {}",
            category.title(),
            size(total(items.iter().copied().copied().filter(|c| c.selected))),
            size(total(items.iter().copied().copied()))
        )?;
        for c in items {
            writeln!(
                out,
                "  [{}] {:>8}  {:>5}  {}  {}  ({})",
                if c.selected { 'x' } else { ' ' },
                size(c.bytes),
                age(c.last_used, now),
                c.label,
                short(&c.path, home),
                c.cost
            )?;
            for note in &c.notes {
                writeln!(out, "                         ! {note}")?;
            }
        }
    }
    writeln!(
        out,
        "\nTicked: {} of {} found. Sizes are upper estimates.",
        size(total(shown.iter().copied().filter(|c| c.selected))),
        size(total(shown.iter().copied()))
    )?;
    if !small.is_empty() {
        writeln!(
            out,
            "{} items under {} left out.",
            small.len(),
            size(min_bytes)
        )?;
    }
    if verbose {
        for s in &result.skipped {
            writeln!(out, "Skipped {}: {}", short(&s.path, home), s.reason)?;
        }
    } else if !result.skipped.is_empty() {
        writeln!(
            out,
            "{} possible matches skipped as unproven or unreadable; --verbose lists them.",
            result.skipped.len()
        )?;
    }
    writeln!(out, "Dry run: nothing was deleted.")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn totals_count_only_ticked_items() {
        let item = |selected, bytes| Candidate {
            category: Category::Project,
            label: "Cargo target".into(),
            path: "/Users/me/a\nb/target".into(),
            selected,
            bytes,
            last_used: None,
            cost: "rebuild",
            notes: vec![],
            action: crate::model::Action::Delete,
            identity: None,
            in_use: false,
        };
        let result = ScanResult {
            candidates: vec![
                item(true, 2_000_000_000),
                item(false, 1_000_000_000),
                item(true, 5),
            ],
            skipped: vec![],
        };
        let mut buf = Vec::new();
        print(
            &mut buf,
            &result,
            Path::new("/Users/me"),
            1_000_000,
            false,
            SystemTime::now(),
        )
        .unwrap();
        let text = String::from_utf8(buf).unwrap();
        assert!(text.contains("Ticked: 2.0 GB of 3.0 GB"), "{text}");
        assert!(text.contains("~/a?b/target"), "{text}");
        assert!(text.contains("1 items under"), "{text}");
    }
}
