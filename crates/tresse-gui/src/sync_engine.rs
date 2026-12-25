//! Running a folder's sync, local snapshots, reverts, restores and GC in the
//! background, and telling every open screen which step is under way.
//!
//! All `tresse-client` operations block on disk or network I/O, so every step
//! runs on GPUI's background executor. One mutating operation per folder runs
//! at a time; a second request while busy is ignored so the user sees the
//! active phase. Whenever an operation finishes and may have changed a
//! folder's history or files, [`SyncEngine::revision`] increments so views
//! reload automatically.

use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

use gpui_kit::{App, AppContext as _, AsyncApp, Context, Entity, Global, SharedString};
use tresse_client::{CommitResult, Repo};

use crate::settings::{RepoRecord, Settings};

/// Which step of an operation a folder is in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Idle,
    /// Reading the folder into a version.
    Committing,
    /// Exchanging objects with the storage.
    Exchanging,
    /// Writing what arrived back into the folder.
    Applying,
    /// Reverting versions and updating affected files.
    Reverting,
    /// Restoring the working tree to a historical version.
    Restoring,
    /// Cleaning unreachable local storage objects.
    Cleaning,
    Done,
    Failed,
}

impl Phase {
    pub fn is_running(self) -> bool {
        matches!(
            self,
            Phase::Committing
                | Phase::Exchanging
                | Phase::Applying
                | Phase::Reverting
                | Phase::Restoring
                | Phase::Cleaning
        )
    }

    pub fn label(self) -> &'static str {
        match self {
            Phase::Idle => "Ready",
            Phase::Committing => "Reading folder…",
            Phase::Exchanging => "Exchanging with storage…",
            Phase::Applying => "Applying changes…",
            Phase::Reverting => "Reverting versions…",
            Phase::Restoring => "Restoring working tree…",
            Phase::Cleaning => "Cleaning storage…",
            Phase::Done => "Up to date",
            Phase::Failed => "Operation failed",
        }
    }

    /// Coarse progress fraction for linear progress bars during multi-step sync.
    pub fn fraction(self) -> Option<f32> {
        match self {
            Phase::Committing => Some(0.28),
            Phase::Exchanging => Some(0.62),
            Phase::Applying => Some(0.88),
            _ => None,
        }
    }
}

/// What a folder's last operation did, or what it is doing now.
#[derive(Clone, Default)]
pub struct Status {
    pub phase: Phase,
    pub pulled: usize,
    pub pushed: usize,
    /// Human-readable outcome of the last operation (sync, commit, revert, restore, GC).
    pub detail: Option<SharedString>,
    pub error: Option<SharedString>,
    /// When the last attempt finished, either way (unix milliseconds).
    pub finished_at: Option<u64>,
}

impl Status {
    pub fn summary(&self) -> Option<SharedString> {
        match self.phase {
            Phase::Done => {
                if let Some(detail) = &self.detail {
                    Some(detail.clone())
                } else {
                    Some(format!("{} received, {} sent", self.pulled, self.pushed).into())
                }
            }
            _ => None,
        }
    }
}

/// The states of every folder in this session.
pub struct SyncEngine {
    states: HashMap<String, Status>,
    revisions: HashMap<String, u64>,
}

impl SyncEngine {
    pub fn install(cx: &mut App) -> Entity<Self> {
        let engine = cx.new(|_| SyncEngine {
            states: HashMap::new(),
            revisions: HashMap::new(),
        });
        cx.set_global(Engine(engine.clone()));
        engine
    }

    pub fn global(cx: &App) -> Entity<Self> {
        cx.global::<Engine>().0.clone()
    }

    pub fn status(&self, path: &str) -> Status {
        self.states.get(path).cloned().unwrap_or_default()
    }

    /// Monotonic counter incremented whenever a folder's history or files may
    /// have changed (after sync, commit, revert, restore, GC, or config edit).
    pub fn revision(&self, path: &str) -> u64 {
        self.revisions.get(path).copied().unwrap_or(0)
    }

    /// Signals observers that `path` changed on disk.
    pub fn bump(&mut self, path: &str) {
        let entry = self.revisions.entry(path.to_string()).or_insert(0);
        *entry += 1;
    }

    /// Count of folders currently running an operation.
    pub fn active_count(&self) -> usize {
        self.states
            .values()
            .filter(|status| status.phase.is_running())
            .count()
    }

    fn begin(&mut self, path: &str, phase: Phase) {
        self.states.insert(
            path.to_string(),
            Status {
                phase,
                ..Default::default()
            },
        );
    }

    fn phase(&mut self, path: &str, phase: Phase) {
        self.states.entry(path.to_string()).or_default().phase = phase;
    }

    fn done_sync(&mut self, path: &str, pulled: usize, pushed: usize, at: u64) {
        let status = self.states.entry(path.to_string()).or_default();
        status.phase = Phase::Done;
        status.pulled = pulled;
        status.pushed = pushed;
        status.detail = Some(format!("{pulled} received, {pushed} sent").into());
        status.error = None;
        status.finished_at = Some(at);
        self.bump(path);
    }

    fn done_detail(&mut self, path: &str, detail: impl Into<SharedString>, at: u64) {
        let status = self.states.entry(path.to_string()).or_default();
        status.phase = Phase::Done;
        status.pulled = 0;
        status.pushed = 0;
        status.detail = Some(detail.into());
        status.error = None;
        status.finished_at = Some(at);
        self.bump(path);
    }

    fn failed(&mut self, path: &str, error: String, at: u64) {
        let status = self.states.entry(path.to_string()).or_default();
        status.phase = Phase::Failed;
        status.error = Some(error.into());
        status.finished_at = Some(at);
    }
}

impl Global for Engine {}

struct Engine(Entity<SyncEngine>);

/// Sync the folder `record` names: read it, exchange with the storage, apply
/// what arrived. Does nothing while an operation on the same folder runs.
pub fn sync<T: 'static>(engine: &Entity<SyncEngine>, record: RepoRecord, cx: &mut Context<T>) {
    start_step(engine, record, Step::Sync, cx);
}

/// Apply what earlier syncs downloaded, without sending anything new.
pub fn apply<T: 'static>(engine: &Entity<SyncEngine>, record: RepoRecord, cx: &mut Context<T>) {
    start_step(engine, record, Step::Apply, cx);
}

/// Snapshot local changes into a new version without touching any remote.
pub fn commit<T: 'static>(engine: &Entity<SyncEngine>, record: RepoRecord, cx: &mut Context<T>) {
    start_step(engine, record, Step::Commit, cx);
}

/// Remove unreachable local CAS objects under lock.
pub fn gc<T: 'static>(engine: &Entity<SyncEngine>, record: RepoRecord, cx: &mut Context<T>) {
    start_step(engine, record, Step::Gc, cx);
}

/// Restore the working directory to an exact historical version snapshot.
pub fn restore_version(
    engine: &Entity<SyncEngine>,
    record: RepoRecord,
    version_label: String,
    cx: &mut App,
) {
    let key = record.path.clone();
    if engine.read(cx).status(&key).phase.is_running() {
        return;
    }
    engine.update(cx, |engine, cx| {
        engine.begin(&key, Phase::Restoring);
        cx.notify();
    });
    let engine = engine.clone();
    cx.spawn(async move |cx| {
        let repo = match open(record, cx).await {
            Ok(repo) => repo,
            Err(error) => return fail(&engine, &key, error, cx),
        };
        let result = cx
            .background_spawn({
                let version_label = version_label.clone();
                async move { tresse_client::restore_version(&repo, &version_label) }
            })
            .await;
        match result {
            Ok(report) => {
                let label = report.version_label.unwrap_or(version_label);
                let msg = format!(
                    "Restored {label} ({} written, {} removed)",
                    report.restored, report.removed
                );
                finish_detail(&engine, &key, msg, cx);
            }
            Err(error) => fail(&engine, &key, error, cx),
        }
    })
    .detach();
}

/// Revert selected versions (optionally limited to specific paths) and update
/// the working tree, invoking `on_done` on the main thread when complete.
pub fn revert_versions(
    engine: &Entity<SyncEngine>,
    record: RepoRecord,
    version_sources: Vec<u64>,
    paths: Option<Vec<String>>,
    on_done: impl FnOnce(Result<tresse_client::RevertResult, String>, &mut App) + 'static,
    cx: &mut App,
) {
    let key = record.path.clone();
    if engine.read(cx).status(&key).phase.is_running() {
        on_done(
            Err("Another operation is currently running on this folder.".to_string()),
            cx,
        );
        return;
    }
    engine.update(cx, |engine, cx| {
        engine.begin(&key, Phase::Reverting);
        cx.notify();
    });
    let engine = engine.clone();
    cx.spawn(async move |cx| {
        let repo = match open(record, cx).await {
            Ok(repo) => repo,
            Err(error) => {
                fail(&engine, &key, error.clone(), cx);
                cx.update(|cx| on_done(Err(error), cx));
                return;
            }
        };
        let result = cx
            .background_spawn(async move {
                tresse_client::revert_versions(&repo, &version_sources, paths.as_deref())
            })
            .await;
        match &result {
            Ok(report) => {
                let msg = match &report.version_label {
                    Some(label) => format!(
                        "Reverted as {label} ({} restored, {} removed)",
                        report.restored, report.removed
                    ),
                    None => "No changes needed for revert".to_string(),
                };
                finish_detail(&engine, &key, msg, cx);
            }
            Err(error) => fail(&engine, &key, error.clone(), cx),
        }
        cx.update(|cx| on_done(result, cx));
    })
    .detach();
}

/// Convenience wrapper to trigger sync from `&mut App` (e.g. a `Command` closure).
pub fn sync_app(engine: &Entity<SyncEngine>, record: RepoRecord, cx: &mut App) {
    start_step_app(engine, record, Step::Sync, cx);
}

pub fn apply_app(engine: &Entity<SyncEngine>, record: RepoRecord, cx: &mut App) {
    start_step_app(engine, record, Step::Apply, cx);
}

pub fn commit_app(engine: &Entity<SyncEngine>, record: RepoRecord, cx: &mut App) {
    start_step_app(engine, record, Step::Commit, cx);
}

pub fn gc_app(engine: &Entity<SyncEngine>, record: RepoRecord, cx: &mut App) {
    start_step_app(engine, record, Step::Gc, cx);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Step {
    Sync,
    Apply,
    Commit,
    Gc,
}

fn start_step<T: 'static>(
    engine: &Entity<SyncEngine>,
    record: RepoRecord,
    step: Step,
    cx: &mut Context<T>,
) {
    let initial_phase = match step {
        Step::Sync | Step::Commit => Phase::Committing,
        Step::Apply => Phase::Applying,
        Step::Gc => Phase::Cleaning,
    };
    let key = record.path.clone();
    if engine.read(cx).status(&key).phase.is_running() {
        return;
    }
    engine.update(cx, |engine, cx| {
        engine.begin(&key, initial_phase);
        cx.notify();
    });
    let engine = engine.clone();
    cx.spawn(async move |_, cx| run_step(engine, record, step, cx).await)
        .detach();
}

fn start_step_app(engine: &Entity<SyncEngine>, record: RepoRecord, step: Step, cx: &mut App) {
    let initial_phase = match step {
        Step::Sync | Step::Commit => Phase::Committing,
        Step::Apply => Phase::Applying,
        Step::Gc => Phase::Cleaning,
    };
    let key = record.path.clone();
    if engine.read(cx).status(&key).phase.is_running() {
        return;
    }
    engine.update(cx, |engine, cx| {
        engine.begin(&key, initial_phase);
        cx.notify();
    });
    let engine = engine.clone();
    cx.spawn(async move |cx| run_step(engine, record, step, cx).await)
        .detach();
}

async fn run_step(engine: Entity<SyncEngine>, record: RepoRecord, step: Step, cx: &mut AsyncApp) {
    match step {
        Step::Sync => run_sync(engine, record, cx).await,
        Step::Apply => run_apply(engine, record, cx).await,
        Step::Commit => run_commit(engine, record, cx).await,
        Step::Gc => run_gc(engine, record, cx).await,
    }
}

async fn open(record: RepoRecord, cx: &mut AsyncApp) -> Result<Repo, String> {
    cx.background_spawn({
        let record = record.clone();
        async move { crate::folders::open(&record) }
    })
    .await
}

async fn run_sync(engine: Entity<SyncEngine>, record: RepoRecord, cx: &mut AsyncApp) {
    let key = record.path.clone();
    let repo = match open(record, cx).await {
        Ok(repo) => repo,
        Err(error) => return fail(&engine, &key, error, cx),
    };

    tracing::info!(folder = %key, "reading the folder");
    let committed = cx
        .background_spawn({
            let repo = repo.clone();
            async move { tresse_client::commit(&repo) }
        })
        .await;
    if let Err(error) = committed {
        return fail(&engine, &key, error, cx);
    }
    tracing::info!(folder = %key, "the folder is read");

    engine.update(cx, |engine, cx| {
        engine.phase(&key, Phase::Exchanging);
        cx.notify();
    });
    tracing::info!(folder = %key, "exchanging with the storage");
    let exchanged = cx
        .background_spawn({
            let repo = repo.clone();
            async move { tresse_client::exchange(&repo) }
        })
        .await;
    let (pulled, pushed) = match exchanged {
        Ok(counts) => counts,
        Err(error) => return fail(&engine, &key, error, cx),
    };
    tracing::info!(folder = %key, pulled, pushed, "exchanged");

    engine.update(cx, |engine, cx| {
        engine.phase(&key, Phase::Applying);
        cx.notify();
    });
    tracing::info!(folder = %key, "applying what arrived");
    let settled = cx
        .background_spawn({
            let repo = repo.clone();
            async move { tresse_client::settle(&repo) }
        })
        .await;
    match settled {
        Ok(()) => finish_sync(&engine, &key, pulled, pushed, cx),
        Err(error) => fail(&engine, &key, error, cx),
    }
}

async fn run_apply(engine: Entity<SyncEngine>, record: RepoRecord, cx: &mut AsyncApp) {
    let key = record.path.clone();
    let repo = match open(record, cx).await {
        Ok(repo) => repo,
        Err(error) => return fail(&engine, &key, error, cx),
    };
    engine.update(cx, |engine, cx| {
        engine.phase(&key, Phase::Applying);
        cx.notify();
    });
    let settled = cx
        .background_spawn({
            let repo = repo.clone();
            async move { tresse_client::settle(&repo) }
        })
        .await;
    match settled {
        Ok(()) => finish_detail(&engine, &key, "Applied pending remote changes", cx),
        Err(error) => fail(&engine, &key, error, cx),
    }
}

async fn run_commit(engine: Entity<SyncEngine>, record: RepoRecord, cx: &mut AsyncApp) {
    let key = record.path.clone();
    let repo = match open(record, cx).await {
        Ok(repo) => repo,
        Err(error) => return fail(&engine, &key, error, cx),
    };
    let result = cx
        .background_spawn(async move { tresse_client::commit_with_report(&repo) })
        .await;
    match result {
        Ok(CommitResult::NoChange) => finish_detail(&engine, &key, "No local changes to commit", cx),
        Ok(CommitResult::Committed { version_label, .. }) => {
            finish_detail(&engine, &key, format!("Committed version {version_label}"), cx)
        }
        Err(error) => fail(&engine, &key, error, cx),
    }
}

async fn run_gc(engine: Entity<SyncEngine>, record: RepoRecord, cx: &mut AsyncApp) {
    let key = record.path.clone();
    let repo = match open(record, cx).await {
        Ok(repo) => repo,
        Err(error) => return fail(&engine, &key, error, cx),
    };
    let result = cx
        .background_spawn(async move { tresse_client::gc(&repo) })
        .await;
    match result {
        Ok(gc) => {
            let msg = if gc.removed_objects == 0 {
                "Storage is already clean".to_string()
            } else if gc.removed_objects == 1 {
                "Cleaned 1 unused object".to_string()
            } else {
                format!("Cleaned {} unused objects", gc.removed_objects)
            };
            finish_detail(&engine, &key, msg, cx);
        }
        Err(error) => fail(&engine, &key, error, cx),
    }
}

fn finish_sync(
    engine: &Entity<SyncEngine>,
    key: &str,
    pulled: usize,
    pushed: usize,
    cx: &mut AsyncApp,
) {
    let at = now_ms();
    let key = key.to_string();
    engine.update(cx, |engine, cx| {
        engine.done_sync(&key, pulled, pushed, at);
        Settings::update(cx, |settings| settings.note_synced(&key, at));
        cx.notify();
    });
    tracing::info!(folder = %key, pulled, pushed, "synced");
}

fn finish_detail(
    engine: &Entity<SyncEngine>,
    key: &str,
    detail: impl Into<SharedString>,
    cx: &mut AsyncApp,
) {
    let at = now_ms();
    let key = key.to_string();
    let detail = detail.into();
    engine.update(cx, |engine, cx| {
        engine.done_detail(&key, detail, at);
        cx.notify();
    });
}

fn fail(engine: &Entity<SyncEngine>, key: &str, error: String, cx: &mut AsyncApp) {
    let at = now_ms();
    tracing::warn!(folder = %key, %error, "operation failed");
    let key = key.to_string();
    engine.update(cx, |engine, cx| {
        engine.failed(&key, error, at);
        cx.notify();
    });
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

/// The clock a person reads, for "last synced at".
pub fn clock(at: u64) -> String {
    chrono::DateTime::from_timestamp_millis(at as i64)
        .map(|time| {
            time.with_timezone(&chrono::Local)
                .format("%H:%M")
                .to_string()
        })
        .unwrap_or_default()
}
