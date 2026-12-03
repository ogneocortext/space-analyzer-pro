//! Data structures shared by the scanner engine.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

/// File information structure
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileInfo {
    pub path: String,
    pub name: String,
    pub size: u64,
    pub modified: Option<String>,
    pub file_type: String,
    pub extension: String,
}

/// Scan progress information
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanProgress {
    /// Current scan phase: `enumerating`, `scanning`, `processing`, or `complete`.
    pub phase: String,
    /// Entries discovered during the enumeration phase (distinct from processed files).
    pub entries_discovered: u64,
    pub files_scanned: u64,
    pub directories_scanned: u64,
    pub total_size: u64,
    pub current_file: String,
    pub percentage: f32,
    /// Seconds since the scan started.
    pub elapsed_secs: f64,
    pub live_files: Vec<FileInfo>,
    pub file_type_counts: HashMap<String, u64>,
    pub extension_sizes: HashMap<String, u64>,
    pub category_sizes: HashMap<String, u64>,
}

/// A junction or symbolic link encountered during traversal that was not
/// followed (`follow_symlinks: false`). Recording these matters: without them
/// a scan silently under-reports and the consumer cannot tell "nothing there"
/// from "deliberately skipped".
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkippedLink {
    pub path: String,
    /// Link target when it can be resolved (`std::fs::read_link`). `None` for
    /// broken links or targets that fail to resolve.
    pub target: Option<String>,
}

/// Scan result structure
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanResult {
    pub total_files: u64,
    pub total_directories: u64,
    pub total_size: u64,
    pub file_types: HashMap<String, u64>,
    pub extension_sizes: HashMap<String, u64>,
    pub largest_files: Vec<FileInfo>,
    pub empty_directories: Vec<String>,
    pub errors: Vec<String>,
    pub subdirectories: Vec<DirInfo>,
    pub scanned_files: HashMap<String, (u64, i64)>,
    pub category_sizes: HashMap<String, u64>,
    /// Reclaimable bytes by tier (`Safe`, `Caution`, `Keep`). `Safe` + `Caution`
    /// together equal the actionable space surfaced to the user.
    pub reclaim_tier_sizes: HashMap<String, u64>,
    /// Per-category reclaimable bytes (only non-zero for `Safe`/`Caution` files).
    /// Lets the UI show e.g. "of 24 GB Development, 18 GB is reclaimable deps".
    pub category_reclaimable: HashMap<String, u64>,
    /// Junctions/symlinks seen but not traversed (empty when
    /// `follow_symlinks` is enabled or none exist).
    #[serde(default)]
    pub skipped_links: Vec<SkippedLink>,
    /// Directories whose name starts with `~` — the convention pip, npm and
    /// other installers use for unpack-then-rename temp dirs. Interrupted
    /// installs leave these behind permanently; they are unreachable by the
    /// package's real import name and are safe to delete.
    #[serde(default)]
    pub orphan_temp_dirs: Vec<String>,
    /// Total bytes of files living under any `~`-prefixed directory.
    #[serde(default)]
    pub orphan_temp_bytes: u64,
}

/// True when any directory component of `path` starts with `~`.
///
/// Used to attribute file bytes to orphaned installer temp dirs. The file's
/// own name is never checked — `~$report.xlsx`-style lock files inside a
/// normal directory must not count.
pub(crate) fn has_tilde_ancestor(path: &str) -> bool {
    Path::new(path)
        .ancestors()
        .skip(1)
        .filter_map(|a| a.file_name())
        .any(|n| n.to_string_lossy().starts_with('~'))
}

/// Filters for a live filesystem search (`FileScanner::search_files_sync`).
#[derive(Debug, Clone, Default)]
pub struct SearchQuery {
    /// Match files whose extension equals this (case-insensitive; leading `.` optional).
    pub extension: Option<String>,
    /// Case-insensitive substring match against the full path.
    pub keyword: Option<String>,
    /// Minimum file size in bytes (inclusive).
    pub min_size: Option<u64>,
    /// Maximum file size in bytes (inclusive).
    pub max_size: Option<u64>,
    /// Only include files modified at least this many days ago.
    pub min_age_days: Option<u64>,
    /// Only include files modified no more than this many days ago.
    pub max_age_days: Option<u64>,
    /// Include hidden files and directories (default: exclude, mirroring a scan).
    pub include_hidden: bool,
    /// Maximum traversal depth (default: unlimited so the whole subtree is searched).
    pub max_depth: Option<usize>,
    /// Maximum number of matches to return.
    pub limit: usize,
}

/// Result of a live filesystem search.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchResult {
    /// Matching files actually returned (capped at `limit`).
    pub matches: Vec<FileInfo>,
    /// Number of matches returned (equals `matches.len()`; capped at `limit`).
    pub total_matches: usize,
    /// Number of files inspected while walking the tree.
    pub files_scanned: u64,
    /// True when more matches existed but were dropped because `limit` was reached.
    pub truncated: bool,
    /// Non-fatal traversal/metadata errors encountered while walking.
    pub errors: Vec<String>,
}

/// Per-directory aggregate information
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DirInfo {
    pub path: String,
    pub name: String,
    pub total_size: u64,
    pub file_count: u64,
    pub dir_count: u64,
    pub largest_file_size: u64,
}

/// Scan options
#[derive(Clone)]
pub struct ScanOptions {
    pub max_depth: Option<usize>,
    pub min_size: Option<u64>,
    pub max_size: Option<u64>,
    /// Only include files modified at least this many days ago.
    pub min_age_days: Option<u64>,
    /// Only include files modified no more than this many days ago.
    pub max_age_days: Option<u64>,
    pub include_hidden: bool,
    pub follow_symlinks: bool,
    pub gpu_acceleration: bool,
    pub num_threads: usize,
    pub top_n: usize,
    pub file_cache: Option<HashMap<String, (u64, i64)>>,
    /// Directory size cache: dir_path -> (total_size_bytes, file_count, mtime_unix).
    /// When present, directories whose mtime matches the cache entry are skipped
    /// during traversal, using the cached totals instead of re-walking.
    pub dir_cache: Option<HashMap<String, (u64, u64, i64)>>,
    /// Optional progress callback invoked periodically during the scan.
    pub progress_callback: Option<Arc<dyn Fn(ScanProgress) + Send + Sync>>,
}

impl Default for ScanOptions {
    fn default() -> Self {
        Self {
            max_depth: None,
            min_size: None,
            max_size: None,
            min_age_days: None,
            max_age_days: None,
            include_hidden: false,
            follow_symlinks: false,
            gpu_acceleration: true,
            num_threads: 0,
            top_n: 100,
            file_cache: None,
            dir_cache: None,
            progress_callback: None,
        }
    }
}

impl ScanOptions {
    /// Create options for shallow scan (depth 1)
    pub fn shallow() -> Self {
        Self {
            max_depth: Some(1),
            ..Default::default()
        }
    }

    /// Create options for medium scan (depth 5)
    pub fn medium() -> Self {
        Self {
            max_depth: Some(5),
            ..Default::default()
        }
    }

    /// Create options for deep scan (unlimited depth)
    pub fn deep() -> Self {
        Self {
            max_depth: None,
            ..Default::default()
        }
    }

    /// Filter for large files only (>10MB)
    pub fn large_files_only() -> Self {
        Self {
            min_size: Some(10 * 1024 * 1024),
            ..Default::default()
        }
    }

    /// Filter for small files only (<1MB)
    pub fn small_files_only() -> Self {
        Self {
            max_size: Some(1024 * 1024),
            ..Default::default()
        }
    }

    /// Enable or disable GPU acceleration
    pub fn with_gpu(mut self, enabled: bool) -> Self {
        self.gpu_acceleration = enabled;
        self
    }
}

/// System information
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemInfo {
    pub os: String,
    pub arch: String,
    pub total_memory: u64,
    pub available_memory: u64,
    pub cpu_cores: usize,
    pub drives: Vec<DriveInfo>,
}

/// Drive information
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DriveInfo {
    pub name: String,
    pub mount_point: String,
    pub file_system: String,
    pub total_space: u64,
    pub available_space: u64,
    pub is_removable: bool,
}
