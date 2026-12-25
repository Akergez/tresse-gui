//! Reverting one or more versions, across the whole repository or for chosen
//! paths only. Creates a new CRDT version canceling the selected contributions
//! and restores the affected paths in the working directory.

use std::collections::HashSet;

use rdx_rs::Stamp;
use rdx_sync::{ChunkClass, ObjectStore};
use tresse_lib::VersionLabel;
use tresse_lib::operation::{OperationKind, Step, StepKind};
use tresse_lib::revert::{RevertOutcome, revert};

use crate::Repo;
use crate::cas::{DEFAULT_MAX_OBJECT_SIZE, load_merged_meta, open_local_store};
use crate::commands::history::{pull_missing_content, resolve_stamps};
use crate::config::TresseConfig;

type Failure = Box<dyn std::error::Error>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevertResult {
    pub version_label: Option<String>,
    pub version_source: Option<u64>,
    pub reverted_versions: usize,
    pub restored: usize,
    pub removed: usize,
    pub skipped: Vec<String>,
}

pub fn run(
    repo: &Repo,
    version_sources: &[u64],
    paths: Option<&[String]>,
) -> Result<RevertResult, Failure> {
    match repo.vault().metadata(".tresse")? {
        Some(meta) if meta.is_dir => {}
        _ => return Err("not a tresse repository; run `tresse init` first".into()),
    }
    if version_sources.is_empty() || paths.is_some_and(<[String]>::is_empty) {
        return Ok(RevertResult {
            version_label: None,
            version_source: None,
            reverted_versions: 0,
            restored: 0,
            removed: 0,
            skipped: Vec::new(),
        });
    }

    let config = TresseConfig::load(repo.vault().as_ref())?;
    let mut operation = crate::operation::begin(
        repo,
        OperationKind::Revert,
        [Step::new(StepKind::Revert), Step::new(StepKind::Restore)],
    )?;
    let mut local = open_local_store(repo)?;
    let meta = load_merged_meta(&local)?;
    let stamps = resolve_stamps(&meta.versions, version_sources)?;
    pull_required_content(&config, &mut local, &meta, &stamps, paths)?;

    let known = local.list_objects(ChunkClass::Meta)?;
    operation.start(StepKind::Revert)?;
    let outcome = match revert(&meta, &mut local, &stamps, paths, DEFAULT_MAX_OBJECT_SIZE) {
        Ok(outcome) => outcome,
        Err(error) => {
            if local.list_objects(ChunkClass::Meta)? == known {
                operation.complete()?;
            }
            return Err(error.into());
        }
    };
    let RevertOutcome::Reverted {
        version,
        paths: reverted,
        ..
    } = outcome
    else {
        operation.complete()?;
        return Ok(RevertResult {
            version_label: None,
            version_source: None,
            reverted_versions: 0,
            restored: 0,
            removed: 0,
            skipped: Vec::new(),
        });
    };

    let restore_set: HashSet<String> = reverted.iter().cloned().collect();
    operation.finish_with_restore_paths(StepKind::Revert, reverted)?;
    operation.start(StepKind::Restore)?;
    let report = crate::worktree::restore_latest(repo, &config, &mut local, Some(&restore_set))?;
    operation.finish(StepKind::Restore)?;
    operation.complete()?;

    Ok(RevertResult {
        version_label: Some(VersionLabel::from_source(version.source).format()),
        version_source: Some(version.source),
        reverted_versions: stamps.len(),
        restored: report.restored,
        removed: report.removed,
        skipped: report.skipped,
    })
}

fn pull_required_content(
    config: &TresseConfig,
    local: &mut crate::cas::VaultObjectStore,
    meta: &tresse_lib::commit::MergedMeta,
    stamps: &[Stamp],
    paths: Option<&[String]>,
) -> Result<(), Failure> {
    let Some(built) = tresse_lib::revert_plan::revert(meta, stamps, paths)? else {
        return Ok(());
    };
    let needed: Vec<String> = tresse_lib::revert_plan::required_content(meta, &built)
        .into_iter()
        .flat_map(|need| need.ids)
        .collect();
    pull_missing_content(config, local, &needed)
}
