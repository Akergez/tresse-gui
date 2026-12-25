use tresse_lib::VersionLabel;
use tresse_lib::operation::{OperationKind, Step, StepKind};

use crate::Repo;
use crate::cas::{load_merged_meta, open_local_store, resolve_version};
use crate::config::TresseConfig;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreResult {
    pub version_label: Option<String>,
    pub restored: usize,
    pub removed: usize,
    pub skipped: Vec<String>,
}

/// `tresse restore` — привести рабочую директорию в согласие с Tresse.
///
/// Без версии — перелить то, что рабочей директории задолжали прежние операции
/// (обычно пути, скачанные `tresse sync`), не трогая изменённое пользователем.
/// С версией — привести директорию к ней целиком; там перезапись и есть просьба.
pub fn run(repo: &Repo, version_spec: Option<&str>) -> Result<(), Box<dyn std::error::Error>> {
    run_with_report(repo, version_spec)?;
    Ok(())
}

pub fn run_with_report(
    repo: &Repo,
    version_spec: Option<&str>,
) -> Result<RestoreResult, Box<dyn std::error::Error>> {
    match repo.vault().metadata(".tresse")? {
        Some(meta) if meta.is_dir => {}
        _ => return Err("not a tresse repository; run `tresse init` first".into()),
    }
    let Some(version_spec) = version_spec else {
        return restore_pending(repo);
    };

    let config = TresseConfig::load(repo.vault().as_ref())?;
    // Версия проверяется до того, как попадёт в запись: запись с версией,
    // которой нет, не довести никогда, и она заперла бы репозиторий.
    let version = {
        let local = open_local_store(repo)?;
        let target = resolve_version(&load_merged_meta(&local)?, version_spec)?;
        VersionLabel::from_source(target.source).format()
    };
    // Версия записана в шаге: оборванный restore доводится к ней же.
    let mut operation = crate::operation::begin(
        repo,
        OperationKind::Restore,
        [Step::restore_version(version.as_str())],
    )?;
    let mut local = open_local_store(repo)?;

    operation.start(StepKind::Restore)?;
    let outcome = crate::worktree::restore_version(repo, &config, &mut local, &version, false)?;
    operation.finish(StepKind::Restore)?;
    operation.complete()?;

    println!("restored version {version}");
    Ok(RestoreResult {
        version_label: Some(version),
        restored: outcome.restored,
        removed: outcome.removed,
        skipped: outcome.skipped,
    })
}

/// Перелить то, что осталось за прежней записью. Вся работа — в `begin`: он
/// делает это перед любой операцией, работающей с файлами.
fn restore_pending(repo: &Repo) -> Result<RestoreResult, Box<dyn std::error::Error>> {
    let operation =
        crate::operation::begin(repo, OperationKind::Restore, [Step::new(StepKind::Restore)])?;
    let result = match &operation.settled {
        Some(outcome) => {
            println!("restored {}, removed {}", outcome.restored, outcome.removed);
            RestoreResult {
                version_label: None,
                restored: outcome.restored,
                removed: outcome.removed,
                skipped: outcome.skipped.clone(),
            }
        }
        None => {
            println!("the working tree is up to date");
            RestoreResult {
                version_label: None,
                restored: 0,
                removed: 0,
                skipped: Vec::new(),
            }
        }
    };
    operation.complete()?;
    Ok(result)
}
