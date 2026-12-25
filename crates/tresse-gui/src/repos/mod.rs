//! The folders this application manages: the list, and adding one to it.
//!
//! A folder is a Tresse repository when it has `.tresse/` in it. Adding an
//! existing one only writes a line to `settings.json`; adding a folder that
//! has no history yet asks first, then starts one in place. Either way the
//! folder's own files — its `tresse.toml`, its remote — stay the only place
//! that describes it.

use std::rc::Rc;

use fiber::{
    ActiveColors as _, Collection, Command, Confirm, Empty, ItemActions, ListRow, Notice, Pill,
    SectionHeader, Signal, Tile, Tone,
};
use gpui_kit::prelude::*;
use gpui_kit::{App, Context, Entity, EventEmitter, SharedString, WeakEntity, Window, div};

use crate::folders;
use crate::settings::{RepoRecord, Settings};
use crate::sync_engine::{self, Phase, SyncEngine};
use crate::ui::Lucide;
use tresse_client::{RemoteConfig, StorageType};

/// What the list asks the window to do.
pub enum Event {
    /// Open one folder's workspace.
    Open(RepoRecord),
    /// A folder was removed from the managed list.
    Removed(String),
}

/// One folder as the list shows it.
struct Row {
    record: RepoRecord,
    remote: Option<RemoteConfig>,
    version_count: Option<usize>,
    /// What is wrong with the folder itself: it moved, the grant is gone, or
    /// it is not (or no longer) a Tresse repository.
    problem: Option<String>,
}

impl Row {
    /// Reads what the folder says about itself. Never writes: a folder that
    /// moved is reported, not recreated.
    fn read(record: &RepoRecord) -> Self {
        let mut row = Row {
            record: record.clone(),
            remote: None,
            version_count: None,
            problem: None,
        };
        if !record.saf && !std::path::Path::new(&record.path).is_dir() {
            row.problem = Some("The folder is not there.".to_string());
            return row;
        }
        let repo = match folders::open(record) {
            Ok(repo) => repo,
            Err(error) => {
                row.problem = Some(error);
                return row;
            }
        };
        match repo.vault().metadata(".tresse") {
            Ok(Some(meta)) if meta.is_dir => {}
            Ok(_) => {
                row.problem = Some("Not a Tresse repository here.".to_string());
                return row;
            }
            Err(error) => {
                row.problem = Some(error.to_string());
                return row;
            }
        }
        match tresse_client::config::read_remote(repo.vault().as_ref()) {
            Ok(remote) => row.remote = remote,
            Err(error) => {
                row.problem = Some(error);
                return row;
            }
        }
        if let Ok(overview) = tresse_client::overview(&repo) {
            row.version_count = Some(overview.version_count);
        }
        row
    }
}

/// The list itself, and what can be done from it.
pub struct Repositories {
    rows: Vec<Row>,
    engine: Entity<SyncEngine>,
    selected_path: Option<String>,
}

impl EventEmitter<Event> for Repositories {}

impl Repositories {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let engine = SyncEngine::global(cx);
        cx.observe(&engine, |this, _, cx| {
            this.reload(cx);
            cx.notify();
        })
        .detach();
        let mut repositories = Self {
            rows: Vec::new(),
            engine,
            selected_path: None,
        };
        repositories.reload(cx);
        repositories
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    /// Marks which folder is currently open beside the list.
    pub fn set_selected(&mut self, path: Option<String>, cx: &mut Context<Self>) {
        if self.selected_path != path {
            self.selected_path = path;
            cx.notify();
        }
    }

    /// Reads every folder again: its remote, version count, and what the latest sync said.
    pub(crate) fn reload(&mut self, cx: &App) {
        self.rows = Settings::global(cx)
            .repositories()
            .iter()
            .map(Row::read)
            .collect();
    }

    fn contains(&self, path: &str) -> bool {
        self.rows.iter().any(|row| row.record.path == path)
    }

    /// Ask the system for a folder, then decide what kind of folder it is.
    pub fn add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // A scripted run has no hand to answer a file dialog with: the folder
        // it is about is named when the application starts. Debug builds
        // only, so nothing ships with a way around the picker.
        #[cfg(all(not(target_os = "android"), debug_assertions))]
        if let Some(path) = std::env::var_os("TRESSE_GUI_FOLDER") {
            let path = std::path::PathBuf::from(path);
            let record = RepoRecord {
                name: folders::folder_name(&path),
                path: path.display().to_string(),
                last_sync_at: None,
                saf: false,
            };
            self.choose(record, window, cx);
            return;
        }
        #[cfg(not(target_os = "android"))]
        {
            let prompt = cx.prompt_for_paths(gpui_kit::PathPromptOptions {
                files: false,
                directories: true,
                multiple: false,
                prompt: Some("Add a folder".into()),
            });
            cx.spawn_in(window, async move |this, cx| {
                let result = async {
                    let paths = prompt
                        .await
                        .map_err(|e| e.to_string())?
                        .map_err(|e| e.to_string())?;
                    Ok::<_, String>(paths.and_then(|paths| paths.into_iter().next()))
                }
                .await;
                this.update_in(cx, |this, window, cx| match result {
                    Ok(Some(path)) => {
                        let record = RepoRecord {
                            name: folders::folder_name(&path),
                            path: path.display().to_string(),
                            last_sync_at: None,
                            saf: false,
                        };
                        this.choose(record, window, cx);
                    }
                    Ok(None) => {}
                    Err(error) => Notice::error(error).push(window, cx),
                })
                .ok();
            })
            .detach();
        }
        #[cfg(target_os = "android")]
        {
            cx.spawn_in(window, async move |this, cx| {
                let picked = cx
                    .background_spawn(async { crate::saf::pick_folder() })
                    .await;
                this.update_in(cx, |this, window, cx| match picked {
                    Ok(Some((uri, name))) => {
                        let record = RepoRecord {
                            name,
                            path: uri,
                            last_sync_at: None,
                            saf: true,
                        };
                        this.choose(record, window, cx);
                    }
                    Ok(None) => {}
                    Err(error) => Notice::error(error).push(window, cx),
                })
                .ok();
            })
            .detach();
        }
    }

    /// An existing repository is added at once; anything else is asked about
    /// before a history is started in it.
    fn choose(&mut self, record: RepoRecord, window: &mut Window, cx: &mut Context<Self>) {
        if self.contains(&record.path) {
            Notice::new("This folder is already in the list.").push(window, cx);
            return;
        }
        let existing = match folders::open(&record) {
            Ok(repo) => repo
                .vault()
                .metadata(".tresse")
                .ok()
                .flatten()
                .is_some_and(|meta| meta.is_dir),
            Err(error) => {
                Notice::error(error).push(window, cx);
                return;
            }
        };
        if existing {
            let name = record.name.clone();
            self.register(record, cx);
            Notice::new(format!("Added “{name}”."))
                .tone(Tone::Success)
                .push(window, cx);
            return;
        }
        let this = cx.weak_entity();
        let target = record.clone();
        let name = record.name.clone();
        let make =
            Command::new("make-repository", "Make repository").on_trigger(move |window, cx| {
                this.update(cx, |this, cx| {
                    this.make_repository(target.clone(), window, cx)
                })
                .ok();
            });
        Confirm::new(
            "make-repository",
            format!("Make “{name}” a Tresse repository?"),
        )
        .body(
            "The folder has no Tresse history yet. One is started in it and its files are \
             kept as they are; the first commit or sync versions them.",
        )
        .confirm(make)
        .open(window, cx);
    }

    fn make_repository(&mut self, record: RepoRecord, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        let target = record.clone();
        cx.spawn_in(window, async move |_, cx| {
            let result = cx
                .background_spawn({
                    let record = target.clone();
                    async move {
                        let repo = folders::open(&record)?;
                        tresse_client::init(&repo)?;
                        Ok::<_, String>(())
                    }
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                let name = record.name.clone();
                match result {
                    Ok(()) => {
                        this.register(record, cx);
                        Notice::new(format!("Made “{name}” a Tresse repository."))
                            .tone(Tone::Success)
                            .push(window, cx);
                    }
                    Err(error) => {
                        Notice::error(format!("Couldn’t make it a repository. ({error})"))
                            .push(window, cx);
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    fn register(&mut self, record: RepoRecord, cx: &mut Context<Self>) {
        Settings::update(cx, |settings| settings.add_repository(record));
        self.reload(cx);
        cx.notify();
    }

    fn remove(&mut self, path: &str, cx: &mut Context<Self>) {
        Settings::update(cx, |settings| settings.remove_repository(path));
        self.reload(cx);
        cx.emit(Event::Removed(path.to_string()));
        cx.notify();
    }

    fn row(&self, row: &Row, cx: &mut Context<Self>) -> ListRow {
        let colors = cx.colors();
        let key = row.record.path.clone();
        let status = self.engine.read(cx).status(&key);
        let id = SharedString::from(format!("folder-{key}"));
        let selected = self.selected_path.as_deref() == Some(key.as_str());

        let (tile_icon, tile_color) = if row.problem.is_some() || status.phase == Phase::Failed {
            (Lucide::TriangleAlert, colors.danger)
        } else if row.remote.is_some() {
            (Lucide::FolderSync, colors.accent)
        } else {
            (Lucide::FolderGit2, colors.info)
        };

        let mut pills = Vec::new();
        if let Some(count) = row.version_count {
            let label = if count == 1 {
                "1 ver".to_string()
            } else {
                format!("{count} vers")
            };
            pills.push(Pill::new(label, colors.accent).icon(Lucide::Clock));
        }
        if let Some(remote) = &row.remote {
            pills.push(Pill::new(storage_label(remote.storage_type), colors.info));
        } else if row.problem.is_none() {
            pills.push(Pill::new("Local", colors.muted));
        }

        let mut list_row = ListRow::new(id, row.record.name.clone())
            .leading(Tile::new(tile_icon, tile_color))
            .subtitle(key.clone())
            .pills(pills)
            .selected(selected)
            .unread(status.phase.is_running());

        if status.phase.is_running() {
            list_row = list_row
                .trailing(div().text_color(colors.accent).child(status.phase.label()))
                .signal(Some(Signal::Busy));
        } else if let Some(error) = &status.error {
            list_row = list_row
                .supporting(error.clone())
                .supporting_tone(Tone::Danger)
                .signal(Some(Signal::Waiting(Tone::Danger)));
        } else if let Some(problem) = &row.problem {
            list_row = list_row
                .supporting(problem.clone())
                .supporting_tone(Tone::Danger)
                .signal(Some(Signal::Waiting(Tone::Danger)));
        } else if let Some(at) = status.finished_at.or(row.record.last_sync_at) {
            list_row = list_row.trailing(
                div()
                    .text_color(colors.muted)
                    .child(sync_engine::clock(at)),
            );
        }

        let open = {
            let this = cx.weak_entity();
            let record = row.record.clone();
            move |_: &mut Window, cx: &mut App| {
                this.update(cx, |_, cx| cx.emit(Event::Open(record.clone())))
                    .ok();
            }
        };
        let actions = self.row_actions(row, cx);
        list_row.on_activate(open).actions(actions)
    }

    fn row_actions(&self, row: &Row, cx: &mut Context<Self>) -> ItemActions {
        let this: WeakEntity<Self> = cx.weak_entity();
        let path = row.record.path.clone();
        let name = row.record.name.clone();
        let record = row.record.clone();
        let has_remote = row.remote.is_some();
        let engine = self.engine.clone();

        let changed_this = this.clone();
        let changed: Rc<dyn Fn(&mut Window, &mut App)> = Rc::new(move |_, cx| {
            changed_this
                .update(cx, |this, cx| {
                    this.reload(cx);
                    cx.notify();
                })
                .ok();
        });

        let mut actions = ItemActions::new().title(name.clone());
        if has_remote {
            let sync_engine = engine.clone();
            let sync_record = record.clone();
            let sync_this = this.clone();
            actions = actions.command(
                Command::new(SharedString::from(format!("sync-folder-{path}")), "Sync now")
                    .icon(Lucide::RefreshCw)
                    .on_trigger(move |_, cx| {
                        sync_this
                            .update(cx, |_, cx| {
                                sync_engine::sync(&sync_engine, sync_record.clone(), cx)
                            })
                            .ok();
                    }),
            );
        }

        let commit_engine = engine.clone();
        let commit_record = record.clone();
        let commit_this = this.clone();
        let configure_record = record.clone();

        actions
            .command(
                Command::new(
                    SharedString::from(format!("commit-folder-{path}")),
                    "Commit snapshot",
                )
                .icon(Lucide::GitCommitHorizontal)
                .on_trigger(move |_, cx| {
                    commit_this
                        .update(cx, |_, cx| {
                            sync_engine::commit(&commit_engine, commit_record.clone(), cx)
                        })
                        .ok();
                }),
            )
            .command(
                Command::new(
                    SharedString::from(format!("configure-folder-{path}")),
                    "Configure connection…",
                )
                .icon(Lucide::Link2)
                .on_trigger(move |window, cx| {
                    crate::connect::open(configure_record.clone(), changed.clone(), window, cx);
                }),
            )
            .command(
                Command::new(
                    SharedString::from(format!("remove-folder-{path}")),
                    "Remove from list",
                )
                .icon(Lucide::Trash)
                .destructive()
                .on_trigger(move |window, cx| {
                    let path = path.clone();
                    this.update(cx, |this, cx| this.remove(&path, cx)).ok();
                    Notice::new(format!(
                        "Removed “{name}” from the list. The folder and its history stay where they are."
                    ))
                    .push(window, cx);
                }),
            )
    }
}

impl Render for Repositories {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.rows.is_empty() {
            return Empty::new(Lucide::FolderOpen, "No folders yet")
                .body(
                    "Add a folder to browse its Tresse version history, inspect diffs, revert \
                     changes, and sync with a Tresse server or S3 bucket.",
                )
                .action(add_command(cx.weak_entity()))
                .into_any_element();
        }

        let mut attention = Vec::new();
        let mut connected = Vec::new();
        let mut local = Vec::new();
        for row in &self.rows {
            let status = self.engine.read(cx).status(&row.record.path);
            let item = self.row(row, cx);
            if row.problem.is_some() || status.phase == Phase::Failed {
                attention.push(item);
            } else if row.remote.is_some() {
                connected.push(item);
            } else {
                local.push(item);
            }
        }

        let non_empty_groups =
            usize::from(!attention.is_empty())
                + usize::from(!connected.is_empty())
                + usize::from(!local.is_empty());

        if non_empty_groups <= 1 {
            let all = attention.into_iter().chain(connected).chain(local);
            return Collection::new("folders").children(all).into_any_element();
        }

        Collection::new("folders")
            .section(
                SectionHeader::new("Needs attention").tone(Tone::Danger),
                attention,
            )
            .section(SectionHeader::new("Synced"), connected)
            .section(SectionHeader::new("Local"), local)
            .into_any_element()
    }
}

/// The page's one primary command, also the empty state's way in.
pub fn add_command(this: WeakEntity<Repositories>) -> Command {
    Command::new("add-folder", "Add folder…")
        .icon(Lucide::Plus)
        .primary()
        .on_trigger(move |window, cx| {
            this.update(cx, |this, cx| this.add(window, cx)).ok();
        })
}

fn storage_label(storage: StorageType) -> &'static str {
    match storage {
        StorageType::Http => "Server",
        StorageType::S3 => "S3",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync_engine::Phase;

    fn record(path: &std::path::Path) -> RepoRecord {
        RepoRecord {
            path: path.display().to_string(),
            name: folders::folder_name(path),
            last_sync_at: None,
            saf: false,
        }
    }

    #[test]
    fn a_repository_is_recognised_by_its_tresse_directory() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::create_dir(directory.path().join(".tresse")).unwrap();
        let row = Row::read(&record(directory.path()));
        assert!(row.problem.is_none());
        assert!(row.remote.is_none());
    }

    #[test]
    fn a_folder_without_tresse_is_reported_not_made_one() {
        let directory = tempfile::tempdir().unwrap();
        let row = Row::read(&record(directory.path()));
        assert_eq!(
            row.problem.as_deref(),
            Some("Not a Tresse repository here.")
        );
        assert!(!directory.path().join(".tresse").exists());
    }

    #[test]
    fn a_moved_folder_is_reported_and_not_recreated() {
        let directory = tempfile::tempdir().unwrap();
        let gone = directory.path().join("gone");
        let row = Row::read(&record(&gone));
        assert_eq!(row.problem.as_deref(), Some("The folder is not there."));
        assert!(!gone.exists());
    }

    #[test]
    fn the_remote_is_read_from_the_folder_itself() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::create_dir(directory.path().join(".tresse")).unwrap();
        std::fs::write(
            directory.path().join(".tresse/remotes.toml"),
            "[[remotes.origin]]\nurl = \"https://tresse.example.com\"\ntoken = \"t\"\nrepo_id = \"notes\"\n\
             encryption_key = \"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=\"\n",
        )
        .unwrap();
        let row = Row::read(&record(directory.path()));
        assert!(row.problem.is_none());
        assert_eq!(
            row.remote.as_ref().map(|remote| remote.storage_type),
            Some(StorageType::Http)
        );
    }

    #[test]
    fn idle_folders_report_no_phase_and_a_finished_one_summarises() {
        let idle = sync_engine::Status::default();
        assert_eq!(idle.phase, Phase::Idle);
        assert!(idle.summary().is_none());
        let done = sync_engine::Status {
            phase: Phase::Done,
            pulled: 2,
            pushed: 1,
            ..Default::default()
        };
        assert_eq!(done.summary().as_deref(), Some("2 received, 1 sent"));
    }
}
