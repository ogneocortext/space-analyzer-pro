use serde::Serialize;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// A single related file entry
#[derive(Debug, Clone, Serialize)]
pub struct RelatedFile {
    pub path: String,
    pub relation: String,
    pub size: u64,
    pub modified: String,
}

/// Full dependency report for a target file
#[derive(Debug, Clone, Serialize)]
pub struct DependencyReport {
    pub target_path: String,
    pub target_exists: bool,
    pub target_is_dir: bool,
    pub target_size: u64,
    pub target_modified: String,
    pub is_symlink: bool,
    pub symlink_target: Option<String>,
    /// Siblings matching the target's size AND modified timestamp —
    /// *candidates* for duplicates or hardlinks. This is a heuristic, not a
    /// verified NTFS link count (`GetFileInformationByHandle` is not exposed
    /// by std), so consumers must treat it as "possible", never "confirmed".
    pub potential_duplicate_count: u64,
    pub same_stem_files: Vec<RelatedFile>,
    /// Plain directory neighbors, listed for context only. Deleting the
    /// target never affects them, so they are excluded from `total_related`
    /// and the impact rating.
    pub sibling_files: Vec<RelatedFile>,
    pub symlink_sources: Vec<RelatedFile>,
    /// Files whose relationship to the target is severed or orphaned by
    /// deletion: same-stem pairs, symlinks pointing here, and potential
    /// duplicates. Plain siblings are not counted.
    pub total_related: usize,
    pub summary: String,
}

fn format_modified(meta: &fs::Metadata) -> String {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .and_then(|d| chrono::DateTime::from_timestamp(d.as_secs() as i64, 0))
        .map(|dt| dt.format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_default()
}

/// Analyze file dependencies for a given path
pub fn analyze_file_dependencies(path: &str) -> DependencyReport {
    let target_path = PathBuf::from(path);
    // symlink_metadata (not exists()) so a dangling symlink still reports as
    // existing — the link itself is real even when its target is gone.
    let symlink_meta = fs::symlink_metadata(&target_path).ok();
    let target_exists = symlink_meta.is_some();

    let mut report = DependencyReport {
        target_path: path.to_string(),
        target_exists,
        target_is_dir: target_exists && target_path.is_dir(),
        target_size: 0,
        target_modified: String::new(),
        is_symlink: false,
        symlink_target: None,
        potential_duplicate_count: 0,
        same_stem_files: Vec::new(),
        sibling_files: Vec::new(),
        symlink_sources: Vec::new(),
        total_related: 0,
        summary: String::new(),
    };

    if !target_exists {
        report.summary = format!("File does not exist: {}", path);
        return report;
    }

    if report.target_is_dir {
        report.summary = format!("Target is a directory, not a file: {}", path);
        return report;
    }

    report.is_symlink = symlink_meta.is_some_and(|m| m.file_type().is_symlink());
    if report.is_symlink {
        if let Ok(target) = fs::read_link(&target_path) {
            report.symlink_target = Some(target.to_string_lossy().to_string());
        }
    }

    // fs::metadata follows links, so for a symlink this yields the TARGET's
    // size/mtime — the right values for duplicate detection.
    let metadata = match fs::metadata(&target_path) {
        Ok(m) => m,
        Err(e) => {
            report.summary = if report.is_symlink {
                format!(
                    "This is a symlink whose target cannot be read (dangling or inaccessible): {}",
                    e
                )
            } else {
                format!("Cannot read file metadata: {}", e)
            };
            return report;
        }
    };

    report.target_size = metadata.len();
    report.target_modified = format_modified(&metadata);

    let Some(parent) = target_path.parent() else {
        return report;
    };

    // Single pass: read directory once and collect entry data
    let mut dir_entries: Vec<(PathBuf, fs::Metadata)> = Vec::new();
    if let Ok(entries) = fs::read_dir(parent) {
        for entry in entries.flatten() {
            let entry_path = entry.path();
            if entry_path == target_path {
                continue;
            }
            if entry_path.is_dir() {
                continue;
            }
            if let Ok(meta) = fs::metadata(&entry_path) {
                dir_entries.push((entry_path, meta));
            }
        }
    }

    let target_name = target_path
        .file_stem()
        .and_then(|s| s.to_str())
        .map(|s| s.to_lowercase())
        .unwrap_or_default();
    // Track paths already added to avoid duplicates
    let mut added_paths: HashSet<String> = HashSet::new();

    for (entry_path, e_meta) in &dir_entries {
        let entry_path_str = entry_path.to_string_lossy().to_string();
        if !added_paths.insert(entry_path_str.clone()) {
            continue;
        }

        // --- Potential duplicate (same size + same modified time) ---
        if report.target_size >= 1024
            && e_meta.len() == report.target_size
            && e_meta
                .modified()
                .ok()
                .zip(metadata.modified().ok())
                .is_some_and(|(a, b)| a == b)
        {
            report.potential_duplicate_count += 1;
            report.sibling_files.push(RelatedFile {
                path: entry_path_str.clone(),
                relation: "Potential duplicate (same size + modified time)".to_string(),
                size: e_meta.len(),
                modified: format_modified(e_meta),
            });
            continue; // Duplicate trumps other relation types to avoid noise
        }

        let name_stem = entry_path
            .file_stem()
            .and_then(|s| s.to_str())
            .map(|s| s.to_lowercase())
            .unwrap_or_default();
        let ext = entry_path
            .extension()
            .and_then(|s| s.to_str())
            .map(|s| s.to_lowercase())
            .unwrap_or_default();

        // --- Same-name-stem files ---
        if name_stem == target_name && !ext.is_empty() {
            report.same_stem_files.push(RelatedFile {
                path: entry_path_str.clone(),
                relation: format!("Same name with different extension: .{}", ext),
                size: e_meta.len(),
                modified: format_modified(e_meta),
            });
            continue;
        }

        // --- Symlink source check (only if entry itself is a symlink) ---
        if let Ok(sym_meta) = fs::symlink_metadata(entry_path) {
            if sym_meta.file_type().is_symlink() {
                if let Ok(link_target) = fs::read_link(entry_path) {
                    let abs_target = if link_target.is_absolute() {
                        link_target.clone()
                    } else {
                        entry_path
                            .parent()
                            .unwrap_or(Path::new("."))
                            .join(&link_target)
                    };
                    if abs_target
                        .canonicalize()
                        .ok()
                        .zip(target_path.canonicalize().ok())
                        .is_some_and(|(a, b)| a == b)
                    {
                        report.symlink_sources.push(RelatedFile {
                            path: entry_path_str.clone(),
                            relation: "Symlink pointing to this file".to_string(),
                            size: e_meta.len(),
                            modified: format_modified(e_meta),
                        });
                        continue;
                    }
                }
            }
        }

        // --- Default: sibling file (same directory) ---
        report.sibling_files.push(RelatedFile {
            path: entry_path_str,
            relation: "Same directory (sibling)".to_string(),
            size: e_meta.len(),
            modified: format_modified(e_meta),
        });
    }

    // Deduplicate sibling files (should already be unique via added_paths, but guard anyway)
    {
        let mut seen = HashSet::new();
        report.sibling_files.retain(|f| seen.insert(f.path.clone()));
    }

    // Impact-relevant relations only: same-stem pairs, symlinks pointing
    // here, and potential duplicates. Plain siblings are context, not
    // relations — deleting a file never affects them.
    report.total_related = report.same_stem_files.len()
        + report.symlink_sources.len()
        + report.potential_duplicate_count as usize;

    // Build summary
    let mut summary_parts = Vec::new();

    if report.is_symlink {
        summary_parts.push(format!(
            "🔗 This file is a symlink → {}. Deleting it removes the link only; the target file is untouched.",
            report.symlink_target.as_deref().unwrap_or("unknown")
        ));
    }
    if report.potential_duplicate_count > 0 {
        summary_parts.push(format!(
            "📄 {} potential duplicate(s) found (same size + modified time) — possibly hardlinks or copies",
            report.potential_duplicate_count
        ));
    }
    if !report.same_stem_files.is_empty() {
        summary_parts.push(format!(
            "📎 Found {} file(s) sharing the same name stem (different extension) — may be orphaned",
            report.same_stem_files.len()
        ));
    }
    if !report.symlink_sources.is_empty() {
        summary_parts.push(format!(
            "⚠ {} symlink(s) point to this file — they will break if it is deleted",
            report.symlink_sources.len()
        ));
    }
    if !report.sibling_files.is_empty() {
        summary_parts.push(format!(
            "📁 {} sibling file(s) in the same directory (context only — not affected by deletion)",
            report.sibling_files.len()
        ));
    }
    if report.total_related == 0 {
        summary_parts
            .push("✅ No related files — deleting this file affects nothing else.".to_string());
    } else {
        let impact = if report.total_related > 10 {
            "HIGH"
        } else if report.total_related > 3 {
            "MEDIUM"
        } else {
            "LOW"
        };
        summary_parts.push(format!(
            "⚠  Impact assessment: {} — {} related file(s) found (see breakdown above)",
            impact, report.total_related
        ));
    }

    report.summary = summary_parts.join("\n");
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_nonexistent_file() {
        let report = analyze_file_dependencies("C:\\nonexistent_file_xyz.test");
        assert!(!report.target_exists);
        assert_eq!(report.total_related, 0);
    }

    #[test]
    fn test_analyze_self() {
        let report = analyze_file_dependencies("src/file_relations.rs");
        assert!(report.target_exists);
        assert!(report.target_size > 0);
    }

    #[test]
    fn test_directory_returns_early() {
        let report = analyze_file_dependencies("src");
        assert!(report.target_exists);
        assert!(report.target_is_dir);
        assert_eq!(report.total_related, 0);
    }

    #[test]
    fn test_plain_siblings_do_not_count_toward_impact() {
        // Regression: every file in the same directory used to inflate
        // total_related, so any file in a crowded folder reported HIGH impact.
        let dir =
            std::env::temp_dir().join(format!("sa-file-relations-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let target = dir.join("target.bin");
        fs::write(&target, vec![7u8; 2048]).unwrap();
        // 15 unrelated siblings — none share size+mtime or stem.
        for i in 0..15 {
            fs::write(dir.join(format!("noise_{i}.txt")), format!("noise {i}")).unwrap();
        }
        // One same-stem file — the only impact-relevant relation.
        fs::write(dir.join("target.srt"), "subs").unwrap();

        let report = analyze_file_dependencies(target.to_str().unwrap());
        assert_eq!(report.same_stem_files.len(), 1);
        assert_eq!(report.potential_duplicate_count, 0);
        assert_eq!(report.total_related, 1, "siblings must not inflate impact");
        assert!(report.sibling_files.len() >= 15);
        assert!(report.summary.contains("context only"));

        let _ = fs::remove_dir_all(&dir);
    }
}
