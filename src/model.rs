use std::path::PathBuf;
use std::time::SystemTime;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Category {
    Project,
    PackageCache,
    Xcode,
    Toolchain,
    Agent,
    LibraryCache,
}

impl Category {
    pub const ALL: [Category; 6] = [
        Category::Project,
        Category::PackageCache,
        Category::Xcode,
        Category::Toolchain,
        Category::Agent,
        Category::LibraryCache,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Category::Project => "Project artifacts",
            Category::PackageCache => "Package caches",
            Category::Xcode => "Xcode and simulators",
            Category::Toolchain => "Toolchains and SDKs",
            Category::Agent => "AI agents",
            Category::LibraryCache => "~/Library/Caches",
        }
    }
}

/// How a candidate is removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Delete the folder permanently.
    Delete,
    /// Move to the Trash, for things that may not be recreatable.
    Trash,
    /// `go clean -modcache`, because Go makes its module folders read-only.
    GoClean,
    /// `simctl runtime delete` with this identifier.
    SimulatorRuntime(String),
}

/// Something the scan believes could be removed.
#[derive(Debug, Clone)]
pub struct Candidate {
    pub category: Category,
    pub label: String,
    pub path: PathBuf,
    /// Whether it would be ticked by default in the checklist.
    pub selected: bool,
    pub bytes: u64,
    pub last_used: Option<SystemTime>,
    /// What getting it back costs.
    pub cost: &'static str,
    pub notes: Vec<String>,
    pub action: Action,
    /// Device and inode at scan time, to notice a folder that was swapped since.
    pub identity: Option<(u64, u64)>,
    /// A running program named this folder at scan time.
    pub in_use: bool,
}

/// Something that looked like a candidate and was rejected, with the reason.
#[derive(Debug, Clone)]
pub struct Skipped {
    pub path: PathBuf,
    pub reason: String,
}

#[derive(Debug, Default)]
pub struct ScanResult {
    pub candidates: Vec<Candidate>,
    pub skipped: Vec<Skipped>,
}

impl ScanResult {
    pub fn skip(&mut self, path: impl Into<PathBuf>, reason: impl Into<String>) {
        self.skipped.push(Skipped {
            path: path.into(),
            reason: reason.into(),
        });
    }

    pub fn merge(&mut self, other: ScanResult) {
        self.candidates.extend(other.candidates);
        self.skipped.extend(other.skipped);
    }
}
