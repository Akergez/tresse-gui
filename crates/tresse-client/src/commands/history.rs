//! Reading a repository's version history, diffs, tracked files, and revert
//! previews through `tresse_lib::history` over the repository's [`Vault`].

use std::collections::HashSet;

use rdx_rs::Stamp;
use rdx_sync::{ChunkClass, ObjectStore};
use tresse_lib::VersionLabel;
use tresse_lib::entry::TreeEntryKind;
use tresse_lib::history::{self, FileView, PathChange, PathStatus};
use tresse_lib::operation::PATH as OPERATION_PATH;
use tresse_lib::partial_sync::pull_remote_content;

use crate::Repo;
use crate::cas::{
    ConfiguredRemote, EmptyRemote, VaultObjectStore, load_merged_meta, load_meta_entries,
    open_local_store,
};
use crate::config::TresseConfig;

type Failure = Box<dyn std::error::Error>;

/// One version in the repository's canonical history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionEntry {
    /// 1-based canonical position (1 = oldest, N = latest).
    pub number: usize,
    pub source: u64,
    pub time: u64,
    pub label: String,
    pub previous_source: Option<u64>,
    pub added: usize,
    pub modified: usize,
    pub deleted: usize,
    pub changes: Vec<PathChange>,
}

/// A file path tracked by Tresse (alive or deleted).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackedFile {
    pub path: String,
    pub kind: TreeEntryKind,
    pub deleted: bool,
}

/// One version that touched a particular file path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathHistoryItem {
    pub version_number: usize,
    pub source: u64,
    pub label: String,
    pub status: PathStatus,
}

/// High-level summary of a Tresse repository's state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RepoOverview {
    pub version_count: usize,
    pub active_files: usize,
    pub deleted_files: usize,
    pub meta_objects: usize,
    pub content_objects: usize,
    pub languages: Vec<String>,
    pub ignore_patterns: usize,
    pub has_pending_operation: bool,
    pub latest_version: Option<String>,
}

fn ensure_repo(repo: &Repo) -> Result<(), Failure> {
    match repo.vault().metadata(".tresse")? {
        Some(meta) if meta.is_dir => Ok(()),
        _ => Err("not a tresse repository; run `tresse init` first".into()),
    }
}

pub fn overview(repo: &Repo) -> Result<RepoOverview, Failure> {
    ensure_repo(repo)?;
    let config = TresseConfig::load(repo.vault().as_ref())?;
    let local = open_local_store(repo)?;
    let meta = load_merged_meta(&local)?;
    let meta_objects = local.list_objects(ChunkClass::Meta)?.len();
    let content_objects = local.list_objects(ChunkClass::Content)?.len();

    let mut active_files = 0usize;
    let mut deleted_files = 0usize;
    for entry in meta.tree.values() {
        let Some(kind) = entry.last_kind() else {
            continue;
        };
        if kind == TreeEntryKind::Dir {
            continue;
        }
        if entry.is_deleted() {
            deleted_files += 1;
        } else {
            active_files += 1;
        }
    }

    let languages: Vec<String> = config.languages.entries().keys().cloned().collect();
    let has_pending_operation = repo.vault().metadata(OPERATION_PATH)?.is_some();
    let latest_version = meta
        .versions
        .last()
        .map(|stamp| VersionLabel::from_source(stamp.source).format());

    Ok(RepoOverview {
        version_count: meta.versions.len(),
        active_files,
        deleted_files,
        meta_objects,
        content_objects,
        languages,
        ignore_patterns: config.ignore.patterns.len(),
        has_pending_operation,
        latest_version,
    })
}

/// All versions in the repository, newest first, with each version's changed paths.
pub fn list_versions(repo: &Repo) -> Result<Vec<VersionEntry>, Failure> {
    ensure_repo(repo)?;
    let local = open_local_store(repo)?;
    let entries = load_meta_entries(&local)?;
    let meta = load_merged_meta(&local)?;

    let mut out = Vec::with_capacity(meta.versions.len());
    for (idx, stamp) in meta.versions.iter().enumerate().rev() {
        let view = history::version_view(&entries, stamp.source)?;
        let mut added = 0;
        let mut modified = 0;
        let mut deleted = 0;
        for change in &view.changes {
            match change.status {
                PathStatus::Added => added += 1,
                PathStatus::Modified => modified += 1,
                PathStatus::Deleted => deleted += 1,
            }
        }
        out.push(VersionEntry {
            number: idx + 1,
            source: stamp.source,
            time: stamp.time,
            label: VersionLabel::from_source(stamp.source).format(),
            previous_source: view.previous.map(|prev| prev.source),
            added,
            modified,
            deleted,
            changes: view.changes,
        });
    }
    Ok(out)
}

/// Painted diff of a single path at a single version (against its canonical predecessor).
pub fn version_diff_file(
    repo: &Repo,
    version_source: u64,
    path: &str,
) -> Result<FileView, Failure> {
    ensure_repo(repo)?;
    let config = TresseConfig::load(repo.vault().as_ref())?;
    let mut local = open_local_store(repo)?;
    let entries = load_meta_entries(&local)?;
    let needed = history::version_file_objects(&entries, version_source, path)?;
    pull_missing_content(&config, &mut local, &needed)?;
    Ok(history::version_file_view(
        &entries,
        version_source,
        path,
        &mut local,
        &EmptyRemote,
    )?)
}

/// All changed paths between two versions (`base_source` → `target_source`).
pub fn compare_versions(
    repo: &Repo,
    base_source: Option<u64>,
    target_source: u64,
) -> Result<Vec<PathChange>, Failure> {
    ensure_repo(repo)?;
    let local = open_local_store(repo)?;
    let entries = load_meta_entries(&local)?;
    Ok(history::summary_between(
        &entries,
        base_source,
        target_source,
    )?)
}

/// Painted diff of a single path between two versions.
pub fn compare_file(
    repo: &Repo,
    base_source: Option<u64>,
    target_source: u64,
    path: &str,
) -> Result<FileView, Failure> {
    ensure_repo(repo)?;
    let config = TresseConfig::load(repo.vault().as_ref())?;
    let mut local = open_local_store(repo)?;
    let entries = load_meta_entries(&local)?;
    let needed = history::file_objects_between(&entries, base_source, target_source, path)?;
    pull_missing_content(&config, &mut local, &needed)?;
    Ok(history::file_view_between(
        &entries,
        base_source,
        target_source,
        path,
        &mut local,
        &EmptyRemote,
    )?)
}

/// All files tracked in the repository tree (both live and deleted), sorted by path.
pub fn list_files(repo: &Repo) -> Result<Vec<TrackedFile>, Failure> {
    ensure_repo(repo)?;
    let local = open_local_store(repo)?;
    let meta = load_merged_meta(&local)?;
    let mut files: Vec<TrackedFile> = meta
        .tree
        .values()
        .filter_map(|entry| {
            let kind = entry.last_kind()?;
            if kind == TreeEntryKind::Dir {
                return None;
            }
            Some(TrackedFile {
                path: entry.path.clone(),
                kind,
                deleted: entry.is_deleted(),
            })
        })
        .collect();
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(files)
}

/// Versions that touched `path`, newest first.
pub fn file_history(repo: &Repo, path: &str) -> Result<Vec<PathHistoryItem>, Failure> {
    ensure_repo(repo)?;
    let local = open_local_store(repo)?;
    let entries = load_meta_entries(&local)?;
    let meta = load_merged_meta(&local)?;
    let history = history::path_history(&entries, path)?;
    let mut items = Vec::with_capacity(history.len());
    for item in history.into_iter().rev() {
        let number = meta
            .versions
            .iter()
            .position(|stamp| stamp.source == item.version.source)
            .map_or(0, |index| index + 1);
        items.push(PathHistoryItem {
            version_number: number,
            source: item.version.source,
            label: VersionLabel::from_source(item.version.source).format(),
            status: item.status,
        });
    }
    Ok(items)
}

/// Sources of all versions strictly after `target_source` in canonical order.
pub fn versions_after(repo: &Repo, target_source: u64) -> Result<Vec<u64>, Failure> {
    ensure_repo(repo)?;
    let local = open_local_store(repo)?;
    let meta = load_merged_meta(&local)?;
    let target = find_stamp(&meta.versions, target_source)?;
    Ok(tresse_lib::versioning::versions_after(&meta.versions, target)
        .into_iter()
        .map(|stamp| stamp.source)
        .collect())
}

/// Preview what reverting `version_sources` (optionally limited to `paths`) will change.
pub fn preview_revert(
    repo: &Repo,
    version_sources: &[u64],
    paths: Option<&[String]>,
) -> Result<Vec<PathChange>, Failure> {
    ensure_repo(repo)?;
    let local = open_local_store(repo)?;
    let meta = load_merged_meta(&local)?;
    let entries = load_meta_entries(&local)?;
    let stamps = resolve_stamps(&meta.versions, version_sources)?;
    Ok(history::revert_preview(&entries, &stamps, paths)?)
}

/// Preview the diff of a single file if `version_sources` are reverted.
pub fn preview_revert_file(
    repo: &Repo,
    version_sources: &[u64],
    path: &str,
) -> Result<FileView, Failure> {
    ensure_repo(repo)?;
    let config = TresseConfig::load(repo.vault().as_ref())?;
    let mut local = open_local_store(repo)?;
    let meta = load_merged_meta(&local)?;
    let entries = load_meta_entries(&local)?;
    let stamps = resolve_stamps(&meta.versions, version_sources)?;
    let needed = history::revert_file_objects(&entries, &stamps, path)?;
    pull_missing_content(&config, &mut local, &needed)?;
    Ok(history::revert_file_view(
        &entries,
        &stamps,
        path,
        &mut local,
        &EmptyRemote,
    )?)
}

pub(crate) fn find_stamp(versions: &[Stamp], source: u64) -> Result<Stamp, Failure> {
    tresse_lib::versioning::find_version(versions, source).ok_or_else(|| {
        format!(
            "version {} not found",
            VersionLabel::from_source(source).format()
        )
        .into()
    })
}

pub(crate) fn resolve_stamps(versions: &[Stamp], sources: &[u64]) -> Result<Vec<Stamp>, Failure> {
    sources
        .iter()
        .map(|&source| find_stamp(versions, source))
        .collect()
}

pub(crate) fn pull_missing_content(
    config: &TresseConfig,
    local: &mut VaultObjectStore,
    needed: &[String],
) -> Result<(), Failure> {
    let present: HashSet<String> = local.list_objects(ChunkClass::Content)?.into_iter().collect();
    let missing: Vec<String> = needed
        .iter()
        .filter(|id| !present.contains(*id))
        .cloned()
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    let remote_config = config
        .origin()
        .ok_or("history needs content that is missing locally, and no remote is configured")?;
    let repo_key = tresse_lib::crypto::decode_key_b64(&remote_config.encryption_key)?;
    let remote = ConfiguredRemote::open(remote_config)?;
    pull_remote_content(local, &remote, &repo_key, &missing)?;
    Ok(())
}
