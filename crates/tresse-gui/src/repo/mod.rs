//! One folder's workspace: overview, full version history with revert &
//! compare, and tracked files browser with per-file history.

pub mod diff_view;
pub mod inspector;
pub mod revert_dialog;

use std::collections::BTreeSet;
use std::rc::Rc;

use fiber::prim::{Surface, column, row, surface};
use fiber::{
    ActiveColors as _, ActivePalette as _, ActiveScale as _, Banner, Busy, ButtonGroup, Chips,
    Collection, Command, Confirm, Empty, ItemActions, ListRow, Menu, Notice, Page, Pill, Purpose,
    Screen, SectionHeader, Setting, Signal, Skeleton, Stack, Tabs, Text, TextField, TextFieldState,
    Tile, TileSize, Tone,
};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, ClipboardItem, Context, Entity, EventEmitter, SharedString, Window, div,
};
use tresse_client::{PathKind, RemoteConfig, RepoOverview, TrackedFile, VersionEntry};

use crate::connect;
use crate::folders;
use crate::repo::revert_dialog::RevertRequest;
use crate::settings::RepoRecord;
use crate::sync_engine::{self, Phase, SyncEngine};
use crate::ui::{
    Lucide, card_section, change_count_pills, kind_icon, kind_label, metric_card, summarize_paths,
};

/// What the repository workspace asks the window / navigator to do.
pub enum Event {
    /// The connection or folder state changed; reload the folders list too.
    Changed,
    /// Open the inspector for a single version.
    OpenVersion(u64),
    /// Open the inspector comparing two versions (`base` → `target`).
    OpenCompare {
        base_source: Option<u64>,
        target_source: u64,
    },
    /// Open the inspector showing a single file's full history.
    OpenFileHistory(String),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RepoTab {
    #[default]
    Overview,
    Versions,
    Files,
}

impl RepoTab {
    pub fn key(self) -> &'static str {
        match self {
            RepoTab::Overview => "overview",
            RepoTab::Versions => "versions",
            RepoTab::Files => "files",
        }
    }

    pub fn from_key(key: &str) -> Self {
        match key {
            "versions" => RepoTab::Versions,
            "files" => RepoTab::Files,
            _ => RepoTab::Overview,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum FileFilter {
    #[default]
    All,
    Text,
    Binary,
    Rdx,
    Deleted,
}

impl FileFilter {
    fn from_key(key: Option<&SharedString>) -> Self {
        match key.map(|s| s.as_ref()) {
            Some("text") => FileFilter::Text,
            Some("binary") => FileFilter::Binary,
            Some("rdx") => FileFilter::Rdx,
            Some("deleted") => FileFilter::Deleted,
            _ => FileFilter::All,
        }
    }

    fn matches(self, file: &TrackedFile) -> bool {
        match self {
            FileFilter::All => true,
            FileFilter::Text => !file.deleted && file.kind == PathKind::File,
            FileFilter::Binary => !file.deleted && file.kind == PathKind::Blob,
            FileFilter::Rdx => !file.deleted && file.kind == PathKind::Rdx,
            FileFilter::Deleted => file.deleted,
        }
    }
}

#[derive(Default)]
struct LoadedData {
    remote: Option<RemoteConfig>,
    overview: RepoOverview,
    versions: Vec<VersionEntry>,
    files: Vec<TrackedFile>,
}

pub struct RepoView {
    record: RepoRecord,
    engine: Entity<SyncEngine>,
    last_revision: u64,
    tab: RepoTab,
    loading: bool,
    data: LoadedData,
    problem: Option<String>,
    /// Multi-select state on the Versions tab (for multi-version revert & 2-version compare).
    select_mode: bool,
    selected_versions: BTreeSet<u64>,
    versions_filter: Entity<TextFieldState>,
    files_filter: Entity<TextFieldState>,
    file_kind_filter: FileFilter,
    /// Monotonic counter so stale background reloads don't overwrite newer ones.
    load_seq: u64,
}

impl EventEmitter<Event> for RepoView {}

impl RepoView {
    pub fn new(
        record: RepoRecord,
        engine: Entity<SyncEngine>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let last_revision = engine.read(cx).revision(&record.path);
        cx.observe(&engine, |this, engine, cx| {
            let rev = engine.read(cx).revision(&this.record.path);
            if rev != this.last_revision {
                this.last_revision = rev;
                this.reload(cx);
            } else {
                cx.notify();
            }
        })
        .detach();

        let versions_filter = cx.new(|cx| {
            let mut state = TextFieldState::new(Purpose::Plain, window, cx);
            state.set_placeholder("Filter by version ID or file path…", window, cx);
            state
        });
        let files_filter = cx.new(|cx| {
            let mut state = TextFieldState::new(Purpose::Plain, window, cx);
            state.set_placeholder("Filter tracked files…", window, cx);
            state
        });
        cx.observe(&versions_filter, |_, _, cx| cx.notify()).detach();
        cx.observe(&files_filter, |_, _, cx| cx.notify()).detach();

        let mut view = RepoView {
            record,
            engine,
            last_revision,
            tab: RepoTab::Overview,
            loading: true,
            data: LoadedData::default(),
            problem: None,
            select_mode: false,
            selected_versions: BTreeSet::new(),
            versions_filter,
            files_filter,
            file_kind_filter: FileFilter::All,
            load_seq: 0,
        };
        view.reload(cx);
        view
    }

    /// The folder this workspace is about.
    pub fn record(&self) -> &RepoRecord {
        &self.record
    }

    /// The connection, when there is one.
    pub fn remote(&self) -> Option<&RemoteConfig> {
        self.data.remote.as_ref()
    }

    /// What is wrong with the folder itself, when something is.
    pub fn problem(&self) -> Option<&str> {
        self.problem.as_deref()
    }

    /// The currently active tab.
    pub fn tab(&self) -> RepoTab {
        self.tab
    }

    pub fn set_tab(&mut self, tab: RepoTab, cx: &mut Context<Self>) {
        if self.tab != tab {
            self.tab = tab;
            cx.notify();
        }
    }

    /// Number of loaded versions, for status bar & scripted checks.
    pub fn version_count(&self) -> usize {
        self.data.versions.len()
    }

    /// Number of loaded tracked files, for scripted checks.
    pub fn file_count(&self) -> usize {
        self.data.files.len()
    }

    /// Reloads remote configuration, overview stats, versions, and tracked files
    /// off the UI thread.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.load_seq += 1;
        let seq = self.load_seq;
        let record = self.record.clone();
        if self.data.versions.is_empty() && self.data.files.is_empty() {
            self.loading = true;
        }
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    if !record.saf && !std::path::Path::new(&record.path).is_dir() {
                        return Err("The folder is not there.".to_string());
                    }
                    let repo = folders::open(&record)?;
                    let remote = tresse_client::config::read_remote(repo.vault().as_ref())?;
                    let overview = tresse_client::overview(&repo)?;
                    let versions = tresse_client::list_versions(&repo)?;
                    let files = tresse_client::list_files(&repo)?;
                    Ok(LoadedData {
                        remote,
                        overview,
                        versions,
                        files,
                    })
                })
                .await;

            this.update(cx, |this, cx| {
                if this.load_seq != seq {
                    return;
                }
                this.loading = false;
                match result {
                    Ok(data) => {
                        this.problem = None;
                        // Drop any selected version IDs that no longer exist.
                        this.selected_versions
                            .retain(|src| data.versions.iter().any(|v| v.source == *src));
                        this.data = data;
                    }
                    Err(error) => {
                        this.problem = Some(error);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn toggle_select_version(&mut self, source: u64, cx: &mut Context<Self>) {
        if !self.selected_versions.remove(&source) {
            self.selected_versions.insert(source);
        }
        cx.notify();
    }

    fn clear_selection(&mut self, cx: &mut Context<Self>) {
        self.selected_versions.clear();
        self.select_mode = false;
        cx.notify();
    }

    fn versions_after_source(&self, target_source: u64) -> Vec<(u64, String)> {
        let Some(pos) = self
            .data
            .versions
            .iter()
            .position(|v| v.source == target_source)
        else {
            return Vec::new();
        };
        self.data.versions[..pos]
            .iter()
            .rev()
            .map(|v| (v.source, format!("#{} · {}", v.number, v.label)))
            .collect()
    }

    fn open_revert_versions(
        &self,
        sources: Vec<u64>,
        title: SharedString,
        subtitle: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let labels: Vec<String> = sources
            .iter()
            .map(|src| {
                self.data
                    .versions
                    .iter()
                    .find(|v| v.source == *src)
                    .map(|v| format!("#{} · {}", v.number, v.label))
                    .unwrap_or_else(|| format!("{src:016x}"))
            })
            .collect();
        let this = cx.entity().downgrade();
        let on_reverted: Rc<dyn Fn(&mut Window, &mut App)> = Rc::new(move |_, cx| {
            this.update(cx, |this, cx| {
                this.clear_selection(cx);
                this.reload(cx);
            })
            .ok();
        });
        revert_dialog::open(
            RevertRequest {
                record: self.record.clone(),
                title,
                subtitle,
                version_sources: sources,
                version_labels: labels,
                scoped_paths: None,
            },
            Some(on_reverted),
            window,
            cx,
        );
    }

    fn open_compare_selected(&mut self, cx: &mut Context<Self>) {
        if self.selected_versions.len() != 2 {
            return;
        }
        // Order canonically: older as `base`, newer as `target`.
        let picked: Vec<&VersionEntry> = self
            .data
            .versions
            .iter()
            .filter(|v| self.selected_versions.contains(&v.source))
            .collect();
        if picked.len() == 2 {
            // `data.versions` is newest-first, so picked[0] is newer and picked[1] is older.
            let target_source = picked[0].source;
            let base_source = Some(picked[1].source);
            cx.emit(Event::OpenCompare {
                base_source,
                target_source,
            });
        }
    }

    fn confirm_restore_version(&self, entry: &VersionEntry, window: &mut Window, cx: &mut App) {
        let label = entry.label.clone();
        let number = entry.number;
        let record = self.record.clone();
        let engine = self.engine.clone();
        let confirm = Command::new("confirm-restore-version", "Restore working tree")
            .destructive()
            .on_trigger(move |window, cx| {
                sync_engine::restore_version(&engine, record.clone(), label.clone(), cx);
                Notice::new(format!("Restoring working tree to #{number}…"))
                    .tone(Tone::Info)
                    .push(window, cx);
            });
        Confirm::new(
            "restore-working-tree",
            format!("Restore working tree to #{number}?"),
        )
        .body(format!(
            "Writes every file from version {} to disk and removes files not present in it. \
             Uncommitted edits on disk will be overwritten.",
            entry.label
        ))
        .confirm(confirm)
        .open(window, cx);
    }

    fn open_connect(&self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        let changed: Rc<dyn Fn(&mut Window, &mut App)> = Rc::new(move |_, cx| {
            this.update(cx, |this, cx| {
                this.reload(cx);
                cx.emit(Event::Changed);
            })
            .ok();
        });
        connect::open(self.record.clone(), changed, window, cx);
    }

    /// Split button & actions for both the Overview hero card and desktop header.
    pub fn action_group(&self, cx: &mut Context<Self>) -> ButtonGroup {
        let running = self.engine.read(cx).status(&self.record.path).phase.is_running();
        let has_remote = self.data.remote.is_some();
        let this = cx.entity().downgrade();

        let sync_cmd = Command::new("repo-sync", "Sync")
            .icon(Lucide::RefreshCw)
            .disabled(running || !has_remote)
            .on_trigger({
                let this = this.clone();
                move |_, cx| {
                    this.update(cx, |this, cx| {
                        sync_engine::sync(&this.engine, this.record.clone(), cx)
                    })
                    .ok();
                }
            });

        let commit_cmd = Command::new("repo-commit", "Commit snapshot")
            .icon(Lucide::GitCommitHorizontal)
            .disabled(running)
            .on_trigger({
                let this = this.clone();
                move |_, cx| {
                    this.update(cx, |this, cx| {
                        sync_engine::commit(&this.engine, this.record.clone(), cx)
                    })
                    .ok();
                }
            });

        let apply_cmd = Command::new("repo-apply", "Apply remote changes")
            .icon(Lucide::ArrowDownToLine)
            .disabled(running)
            .on_trigger({
                let this = this.clone();
                move |_, cx| {
                    this.update(cx, |this, cx| {
                        sync_engine::apply(&this.engine, this.record.clone(), cx)
                    })
                    .ok();
                }
            });

        let gc_cmd = Command::new("repo-gc", "Clean unused storage")
            .icon(Lucide::Sparkles)
            .disabled(running)
            .on_trigger({
                let this = this.clone();
                move |_, cx| {
                    this.update(cx, |this, cx| {
                        sync_engine::gc(&this.engine, this.record.clone(), cx)
                    })
                    .ok();
                }
            });

        let connect_cmd = Command::new("repo-connect", "Connection…")
            .icon(Lucide::Link2)
            .on_trigger({
                let this = this.clone();
                move |window, cx| {
                    this.update(cx, |this, cx| this.open_connect(window, cx))
                        .ok();
                }
            });

        let primary_split = if has_remote {
            Menu::new(sync_cmd)
                .title("Sync actions")
                .command(commit_cmd)
                .command(apply_cmd)
                .separator()
                .command(gc_cmd)
        } else {
            Menu::new(commit_cmd)
                .title("Repository actions")
                .command(apply_cmd)
                .separator()
                .command(gc_cmd)
        };

        ButtonGroup::new("repo-action-group")
            .split(primary_split)
            .command(connect_cmd)
    }

    fn status_banner(&self, cx: &mut Context<Self>) -> Option<Banner> {
        let key = self.record.path.clone();
        let status = self.engine.read(cx).status(&key);
        let this = cx.entity().downgrade();

        if let Some(problem) = &self.problem {
            return Some(
                Banner::new("repo-problem", problem.clone())
                    .tone(Tone::Danger)
                    .icon(Lucide::TriangleAlert),
            );
        }
        if status.phase == Phase::Failed {
            let msg = status
                .error
                .unwrap_or_else(|| "The last operation failed.".into());
            let retry = self.data.remote.is_some().then(|| {
                Command::new("retry-sync", "Retry").on_trigger(move |_, cx| {
                    this.update(cx, |this, cx| {
                        sync_engine::sync(&this.engine, this.record.clone(), cx)
                    })
                    .ok();
                })
            });
            let mut banner = Banner::new("repo-failed", msg)
                .tone(Tone::Danger)
                .icon(Lucide::CircleX);
            if let Some(retry) = retry {
                banner = banner.action(retry);
            }
            return Some(banner);
        }
        if self.data.overview.has_pending_operation && !status.phase.is_running() {
            return Some(
                Banner::new(
                    "repo-pending",
                    "Pending remote changes have not been written to the folder yet.",
                )
                .tone(Tone::Warning)
                .icon(Lucide::ArrowDownToLine)
                .action(Command::new("apply-pending", "Apply now").on_trigger(move |_, cx| {
                    this.update(cx, |this, cx| {
                        sync_engine::apply(&this.engine, this.record.clone(), cx)
                    })
                    .ok();
                })),
            );
        }
        None
    }

    fn render_overview_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let scale = cx.scale();
        let colors = cx.colors();
        let key = self.record.path.clone();
        let status = self.engine.read(cx).status(&key);
        let overview = &self.data.overview;
        let running = status.phase.is_running();
        let this = cx.entity().downgrade();

        // Hero status card
        let (hero_icon, hero_color, hero_title, hero_detail) = if running {
            (
                Lucide::RefreshCw,
                colors.accent,
                status.phase.label().to_string(),
                "Working in the background…".to_string(),
            )
        } else if status.phase == Phase::Failed {
            (
                Lucide::CircleX,
                colors.danger,
                "Last operation failed".to_string(),
                status
                    .error
                    .as_ref()
                    .map(ToString::to_string)
                    .unwrap_or_else(|| "Check the connection and try again.".to_string()),
            )
        } else if status.phase == Phase::Done {
            let at = status
                .finished_at
                .map(sync_engine::clock)
                .unwrap_or_default();
            (
                Lucide::CircleCheck,
                colors.success,
                status
                    .summary()
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| "Up to date".to_string()),
                if at.is_empty() {
                    "Completed".to_string()
                } else {
                    format!("Completed at {at}")
                },
            )
        } else if let Some(at) = self.record.last_sync_at {
            (
                Lucide::CloudCheck,
                colors.success,
                format!("Last synced at {}", sync_engine::clock(at)),
                match &self.data.remote {
                    Some(remote) => format!("Connected to {}", connect::describe(remote)),
                    None => "Local repository".to_string(),
                },
            )
        } else {
            (
                Lucide::FolderGit2,
                colors.accent,
                match &self.data.remote {
                    Some(_) => "Ready to sync".to_string(),
                    None => "Local Tresse repository".to_string(),
                },
                match &self.data.remote {
                    Some(remote) => format!("Connected to {}", connect::describe(remote)),
                    None => "Versioned locally. Connect a server or bucket to sync across devices."
                        .to_string(),
                },
            )
        };

        let progress = running.then(|| {
            let mut busy = Busy::new("overview-busy").label(status.phase.label());
            if let Some(frac) = status.phase.fraction() {
                busy = busy.fraction(frac);
            }
            busy
        });

        let hero_card = surface(Surface::Elevated, cx)
            .w_full()
            .p(scale.space_l)
            .gap(scale.space_m)
            .child(
                row()
                    .gap(scale.space_m)
                    .child(Tile::new(hero_icon, hero_color).size(TileSize::Large))
                    .child(
                        column()
                            .flex_1()
                            .min_w_0()
                            .gap(scale.space_xs)
                            .child(Text::title(hero_title).truncate())
                            .child(Text::small(hero_detail).muted().clamp(2)),
                    ),
            )
            .children(progress)
            .child(row().flex_wrap().gap(scale.space_s).child(self.action_group(cx)));

        // Metric cards row (wraps cleanly on narrow/phone widths)
        let metrics = row()
            .w_full()
            .flex_wrap()
            .gap(scale.space_m)
            .child(metric_card(
                Lucide::Clock,
                colors.accent,
                "Versions",
                overview.version_count.to_string(),
                overview
                    .latest_version
                    .as_ref()
                    .map(|v| format!("Head: {v}").into()),
                cx,
            ))
            .child(metric_card(
                Lucide::Files,
                colors.info,
                "Tracked files",
                overview.active_files.to_string(),
                (overview.deleted_files > 0)
                    .then(|| format!("{} deleted in history", overview.deleted_files).into()),
                cx,
            ))
            .child(metric_card(
                Lucide::Database,
                colors.warning,
                "Local objects",
                (overview.meta_objects + overview.content_objects).to_string(),
                Some(
                    format!(
                        "{} meta · {} content",
                        overview.meta_objects, overview.content_objects
                    )
                    .into(),
                ),
                cx,
            ));

        // Connection & Configuration card
        let connect_btn = Command::new("overview-configure-conn", "Configure…")
            .icon(Lucide::Link2)
            .on_trigger({
                let this = this.clone();
                move |window, cx| {
                    this.update(cx, |this, cx| this.open_connect(window, cx))
                        .ok();
                }
            })
            .as_button();

        let langs_pills: Vec<Pill> = if overview.languages.is_empty() {
            vec![Pill::new("Blobs only", colors.muted)]
        } else {
            overview
                .languages
                .iter()
                .map(|lang| Pill::new(lang.clone(), colors.accent).icon(Lucide::Code))
                .collect()
        };

        let details_body = column()
            .w_full()
            .gap(scale.space_m)
            .child(
                Setting::new("Remote storage")
                    .detail(match &self.data.remote {
                        Some(remote) => connect::describe(remote),
                        None => "Not connected — versioning on this device only".to_string(),
                    })
                    .control(connect_btn),
            )
            .child(Setting::new("Folder path").detail(key))
            .child(
                Setting::new("Structural languages")
                    .detail(format!(
                        "{} ignore {}",
                        overview.ignore_patterns,
                        if overview.ignore_patterns == 1 {
                            "pattern"
                        } else {
                            "patterns"
                        }
                    ))
                    .below(row().flex_wrap().gap(scale.space_xs).children(langs_pills)),
            );

        let details_card = card_section("Repository details", None, details_body, cx);

        // Quick jump to latest versions if any exist
        let recent_card = (!self.data.versions.is_empty()).then(|| {
            let preview_rows: Vec<ListRow> = self
                .data
                .versions
                .iter()
                .take(3)
                .map(|v| {
                    let src = v.source;
                    let this = this.clone();
                    ListRow::new(
                        ("recent-v", src),
                        format!("#{} · {}", v.number, v.label),
                    )
                    .leading(Tile::new(Lucide::GitCommitHorizontal, colors.accent))
                    .subtitle(summarize_paths(&v.changes))
                    .pills(change_count_pills(v.added, v.modified, v.deleted, cx))
                    .on_activate(move |_, cx| {
                        this.update(cx, |_, cx| cx.emit(Event::OpenVersion(src)))
                            .ok();
                    })
                })
                .collect();

            let see_all = Command::new("see-all-versions", "View all versions")
                .icon(Lucide::ArrowRight)
                .on_trigger({
                    let this = this.clone();
                    move |_, cx| {
                        this.update(cx, |this, cx| this.set_tab(RepoTab::Versions, cx))
                            .ok();
                    }
                })
                .as_button()
                .ghost();

            card_section(
                "Recent versions",
                Some("Click any version to inspect diffs or revert".into()),
                column()
                    .w_full()
                    .gap(scale.space_s)
                    .child(Collection::new("recent-versions").children(preview_rows))
                    .child(row().justify_end().child(see_all)),
                cx,
            )
        });

        Stack::new()
            .child(hero_card)
            .child(metrics)
            .children(recent_card)
            .child(details_card)
            .into_any_element()
    }

    fn render_versions_tab(
        &self,
        active_version: Option<u64>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let scale = cx.scale();
        let colors = cx.colors();
        let palette = cx.palette();
        let this = cx.entity().downgrade();
        let running = self.engine.read(cx).status(&self.record.path).phase.is_running();

        if self.loading && self.data.versions.is_empty() {
            return Stack::new()
                .child(Skeleton::rows(6).with_avatar())
                .into_any_element();
        }

        if self.data.versions.is_empty() {
            let commit_cmd = Command::new("empty-commit", "Commit snapshot")
                .icon(Lucide::GitCommitHorizontal)
                .primary()
                .disabled(running)
                .on_trigger({
                    let this = this.clone();
                    move |_, cx| {
                        this.update(cx, |this, cx| {
                            sync_engine::commit(&this.engine, this.record.clone(), cx)
                        })
                        .ok();
                    }
                });
            return Empty::new(Lucide::Clock, "No versions yet")
                .body(
                    "Commit a snapshot or sync this folder to record its first version. Once \
                     committed, you can inspect diffs, compare versions, and revert changes.",
                )
                .action(commit_cmd)
                .into_any_element();
        }

        let query = self
            .versions_filter
            .read(cx)
            .value(cx)
            .trim()
            .to_lowercase();

        let filtered: Vec<&VersionEntry> = self
            .data
            .versions
            .iter()
            .filter(|v| {
                if query.is_empty() {
                    return true;
                }
                v.label.to_lowercase().contains(&query)
                    || format!("#{}", v.number).contains(&query)
                    || v.changes
                        .iter()
                        .any(|c| c.path.to_lowercase().contains(&query))
            })
            .collect();

        let select_toggle = Command::new("toggle-select-versions", if self.select_mode { "Done selecting" } else { "Select" })
            .icon(if self.select_mode { Lucide::Check } else { Lucide::ListChecks })
            .checked(self.select_mode)
            .on_trigger({
                let this = this.clone();
                move |_, cx| {
                    this.update(cx, |this, cx| {
                        this.select_mode = !this.select_mode;
                        if !this.select_mode {
                            this.selected_versions.clear();
                        }
                        cx.notify();
                    })
                    .ok();
                }
            })
            .as_button();

        let commit_now = Command::new("versions-commit", "Snapshot")
            .icon(Lucide::Plus)
            .disabled(running)
            .on_trigger({
                let this = this.clone();
                move |_, cx| {
                    this.update(cx, |this, cx| {
                        sync_engine::commit(&this.engine, this.record.clone(), cx)
                    })
                    .ok();
                }
            })
            .as_button();

        let toolbar = row()
            .w_full()
            .gap(scale.space_s)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(TextField::new(&self.versions_filter)),
            )
            .child(select_toggle)
            .child(commit_now);

        let selection_bar = (self.select_mode || !self.selected_versions.is_empty()).then(|| {
            let count = self.selected_versions.len();
            let can_revert = count > 0 && !running;
            let can_compare = count == 2;

            let revert_selected = Command::new("revert-selected-versions", "Preview revert…")
                .icon(Lucide::Undo2)
                .primary()
                .disabled(!can_revert)
                .on_trigger({
                    let this = this.clone();
                    move |window, cx| {
                        this.update(cx, |this, cx| {
                            let sources: Vec<u64> =
                                this.selected_versions.iter().copied().collect();
                            let title = SharedString::from(format!(
                                "Revert {} {}",
                                sources.len(),
                                if sources.len() == 1 {
                                    "version"
                                } else {
                                    "versions"
                                }
                            ));
                            let subtitle = SharedString::from(
                                "Creates a new version canceling the selected versions' \
                                 contributions and updates affected files on disk.",
                            );
                            this.open_revert_versions(sources, title, subtitle, window, cx);
                        })
                        .ok();
                    }
                })
                .as_button();

            let compare_selected = Command::new("compare-selected-versions", "Compare (2)")
                .icon(Lucide::GitCompareArrows)
                .disabled(!can_compare)
                .on_trigger({
                    let this = this.clone();
                    move |_, cx| {
                        this.update(cx, |this, cx| this.open_compare_selected(cx))
                            .ok();
                    }
                })
                .as_button();

            let clear_cmd = Command::new("clear-version-selection", "Clear")
                .icon(Lucide::X)
                .on_trigger({
                    let this = this.clone();
                    move |_, cx| {
                        this.update(cx, |this, cx| this.clear_selection(cx)).ok();
                    }
                })
                .as_button()
                .ghost();

            div()
                .w_full()
                .p(scale.space_m)
                .rounded(scale.radius_container)
                .bg(palette.secondary_container)
                .text_color(palette.on_secondary_container)
                .child(
                    row()
                        .w_full()
                        .flex_wrap()
                        .gap(scale.space_s)
                        .child(
                            Text::body(if count == 0 {
                                "Pick versions to revert together, or pick 2 to compare".to_string()
                            } else {
                                format!(
                                    "{count} {} selected",
                                    if count == 1 { "version" } else { "versions" }
                                )
                            })
                            .strong()
                            .grow(),
                        )
                        .child(compare_selected)
                        .child(revert_selected)
                        .child(clear_cmd),
                )
        });

        let latest_source = self.data.versions.first().map(|v| v.source);
        let select_mode = self.select_mode;

        let rows: Vec<ListRow> = filtered
            .iter()
            .map(|v| {
                let src = v.source;
                let number = v.number;
                let label = v.label.clone();
                let is_latest = latest_source == Some(src);
                let checked = self.selected_versions.contains(&src);
                let is_open = active_version == Some(src);

                let leading = if select_mode {
                    if checked {
                        Tile::new(Lucide::Check, colors.accent)
                    } else {
                        Tile::new(Lucide::Circle, colors.muted)
                    }
                } else {
                    Tile::new(
                        Lucide::GitCommitHorizontal,
                        if is_latest {
                            colors.accent
                        } else {
                            colors.muted
                        },
                    )
                };

                let mut pills = Vec::new();
                if is_latest {
                    pills.push(Pill::new("Latest", colors.accent));
                }
                pills.extend(change_count_pills(v.added, v.modified, v.deleted, cx));

                let subtitle = summarize_paths(&v.changes);
                let activate_this = this.clone();
                let inspect_this = this.clone();
                let select_this = this.clone();
                let revert_this = this.clone();
                let revert_to_this = this.clone();
                let restore_this = this.clone();
                let label_for_revert = label.clone();
                let label_for_to = label.clone();
                let label_for_copy = label.clone();
                let entry_for_restore = (*v).clone();

                let mut actions = ItemActions::new()
                    .title(format!("#{number} · {label}"))
                    .command(
                        Command::new(("inspect-v", src), "Inspect changes")
                            .icon(Lucide::FileDiff)
                            .on_trigger(move |_, cx| {
                                inspect_this
                                    .update(cx, |_, cx| cx.emit(Event::OpenVersion(src)))
                                    .ok();
                            }),
                    )
                    .command(
                        Command::new(
                            ("select-v", src),
                            if checked {
                                "Deselect version"
                            } else {
                                "Select for revert / compare"
                            },
                        )
                        .icon(Lucide::ListChecks)
                        .on_trigger(move |_, cx| {
                            select_this
                                .update(cx, |this, cx| {
                                    this.select_mode = true;
                                    this.toggle_select_version(src, cx);
                                })
                                .ok();
                        }),
                    )
                    .command(
                        Command::new(("revert-v", src), "Revert this version…")
                            .icon(Lucide::Undo2)
                            .disabled(running)
                            .on_trigger(move |window, cx| {
                                revert_this
                                    .update(cx, |this, cx| {
                                        this.open_revert_versions(
                                            vec![src],
                                            format!("Revert #{number} · {label_for_revert}").into(),
                                            "Creates a new version canceling this version's \
                                             changes and updates affected files on disk."
                                                .into(),
                                            window,
                                            cx,
                                        )
                                    })
                                    .ok();
                            }),
                    );

                if !is_latest {
                    actions = actions.command(
                        Command::new(("revert-to-v", src), "Revert folder to this version…")
                            .icon(Lucide::Clock)
                            .disabled(running)
                            .on_trigger(move |window, cx| {
                                revert_to_this
                                    .update(cx, |this, cx| {
                                        let after = this.versions_after_source(src);
                                        let sources: Vec<u64> =
                                            after.into_iter().map(|(s, _)| s).collect();
                                        let n = sources.len();
                                        this.open_revert_versions(
                                            sources,
                                            format!("Revert to #{number} · {label_for_to}").into(),
                                            format!(
                                                "Cancels all {n} later {} as a new version so \
                                                 the folder matches #{number}.",
                                                if n == 1 { "version" } else { "versions" }
                                            )
                                            .into(),
                                            window,
                                            cx,
                                        )
                                    })
                                    .ok();
                            }),
                    );
                }

                actions = actions
                    .command(
                        Command::new(("copy-v", src), "Copy version ID")
                            .icon(Lucide::Copy)
                            .on_trigger(move |window, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(
                                    label_for_copy.clone(),
                                ));
                                gpui_android_glue::clipboard::push(cx);
                                Notice::new(format!("Copied {label_for_copy}.")).push(window, cx);
                            }),
                    )
                    .command(
                        Command::new(("restore-v", src), "Restore working tree…")
                            .icon(Lucide::FolderSync)
                            .destructive()
                            .disabled(running)
                            .on_trigger(move |window, cx| {
                                restore_this
                                    .update(cx, |this, cx| {
                                        this.confirm_restore_version(
                                            &entry_for_restore,
                                            window,
                                            cx,
                                        )
                                    })
                                    .ok();
                            }),
                    );

                ListRow::new(("version-row", src), format!("#{number} · {label}"))
                    .leading(leading)
                    .subtitle(subtitle)
                    .pills(pills)
                    .selected(if select_mode { checked } else { is_open })
                    .on_activate(move |_, cx| {
                        activate_this
                            .update(cx, |this, cx| {
                                if this.select_mode {
                                    this.toggle_select_version(src, cx);
                                } else {
                                    cx.emit(Event::OpenVersion(src));
                                }
                            })
                            .ok();
                    })
                    .actions(actions)
            })
            .collect();

        let list_body = if rows.is_empty() {
            Empty::new(Lucide::Search, "No matching versions")
                .body("Try a different version ID or file name.")
                .into_any_element()
        } else {
            surface(Surface::Card, cx)
                .w_full()
                .p(scale.space_xs)
                .child(Collection::new("versions-list").children(rows))
                .into_any_element()
        };

        Stack::new()
            .child(toolbar)
            .children(selection_bar)
            .child(list_body)
            .into_any_element()
    }

    fn render_files_tab(&self, active_file: Option<&str>, cx: &mut Context<Self>) -> AnyElement {
        let scale = cx.scale();
        let colors = cx.colors();
        let this = cx.entity().downgrade();

        if self.loading && self.data.files.is_empty() {
            return Stack::new()
                .child(Skeleton::rows(6).with_avatar())
                .into_any_element();
        }

        if self.data.files.is_empty() {
            return Empty::new(Lucide::Files, "No tracked files yet")
                .body("Commit a snapshot or sync to start tracking files in this folder.")
                .into_any_element();
        }

        let query = self.files_filter.read(cx).value(cx).trim().to_lowercase();
        let filter = self.file_kind_filter;

        let chips = Chips::new("file-kind-chips")
            .all("All")
            .chip("text", "Text", filter == FileFilter::Text)
            .chip("binary", "Binary", filter == FileFilter::Binary)
            .chip("rdx", "RDX", filter == FileFilter::Rdx)
            .chip("deleted", "Deleted", filter == FileFilter::Deleted)
            .on_toggle({
                let this = this.clone();
                move |key, _, cx| {
                    let next = FileFilter::from_key(key);
                    this.update(cx, |this, cx| {
                        this.file_kind_filter = if this.file_kind_filter == next {
                            FileFilter::All
                        } else {
                            next
                        };
                        cx.notify();
                    })
                    .ok();
                }
            });

        let filtered: Vec<&TrackedFile> = self
            .data
            .files
            .iter()
            .filter(|f| filter.matches(f))
            .filter(|f| query.is_empty() || f.path.to_lowercase().contains(&query))
            .collect();

        let (active_rows, deleted_rows): (Vec<ListRow>, Vec<ListRow>) = {
            let mut active = Vec::new();
            let mut deleted = Vec::new();
            for file in &filtered {
                let path = file.path.clone();
                let name = path.rsplit('/').next().unwrap_or(&path).to_string();
                let parent = path
                    .rsplit_once('/')
                    .map(|(dir, _)| dir.to_string())
                    .unwrap_or_else(|| "Repository root".to_string());
                let tile_color = if file.deleted {
                    colors.danger
                } else {
                    match file.kind {
                        PathKind::File => colors.accent,
                        PathKind::Blob => colors.warning,
                        PathKind::Rdx => colors.info,
                        PathKind::Dir => colors.muted,
                    }
                };
                let mut pills = vec![Pill::new(kind_label(file.kind), tile_color)];
                if file.deleted {
                    pills.push(Pill::new("Deleted", colors.danger));
                }
                let click_this = this.clone();
                let click_path = path.clone();
                let copy_path = path.clone();

                let row = ListRow::new(
                    SharedString::from(format!("tracked-file-{path}")),
                    name,
                )
                    .leading(Tile::new(kind_icon(file.kind), tile_color))
                    .subtitle(parent)
                    .pills(pills)
                    .muted(file.deleted)
                    .selected(active_file == Some(path.as_str()))
                    .on_activate(move |_, cx| {
                        click_this
                            .update(cx, |_, cx| {
                                cx.emit(Event::OpenFileHistory(click_path.clone()))
                            })
                            .ok();
                    })
                    .actions(
                        ItemActions::new()
                            .title(path.clone())
                            .command(
                                Command::new(
                                    SharedString::from(format!("copy-file-path-{path}")),
                                    "Copy path",
                                )
                                .icon(Lucide::Copy)
                                .on_trigger(move |window, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        copy_path.clone(),
                                    ));
                                    gpui_android_glue::clipboard::push(cx);
                                    Notice::new(format!("Copied {copy_path}.")).push(window, cx);
                                }),
                            ),
                    );
                if file.deleted {
                    deleted.push(row);
                } else {
                    active.push(row);
                }
            }
            (active, deleted)
        };

        let list_body = if active_rows.is_empty() && deleted_rows.is_empty() {
            Empty::new(Lucide::Search, "No matching files")
                .body("Try clearing the search or filter chips.")
                .into_any_element()
        } else {
            surface(Surface::Card, cx)
                .w_full()
                .p(scale.space_xs)
                .child(
                    Collection::new("tracked-files-list")
                        .section(
                            SectionHeader::new(format!("Active ({})", active_rows.len())),
                            active_rows,
                        )
                        .section(
                            SectionHeader::new(format!("Deleted ({})", deleted_rows.len()))
                                .tone(Tone::Danger),
                            deleted_rows,
                        ),
                )
                .into_any_element()
        };

        Stack::new()
            .child(
                column()
                    .w_full()
                    .gap(scale.space_s)
                    .child(TextField::new(&self.files_filter))
                    .child(chips),
            )
            .child(list_body)
            .into_any_element()
    }

    pub fn render_in_page(
        &self,
        page: &Page,
        active_version: Option<u64>,
        active_file: Option<&str>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let key = self.record.path.clone();
        let status = self.engine.read(cx).status(&key);
        let running = status.phase.is_running();
        let has_remote = self.data.remote.is_some();
        let this = cx.entity().downgrade();

        let status_pill = if running {
            Some((SharedString::from(status.phase.label()), Signal::Busy))
        } else if status.phase == Phase::Failed || self.problem.is_some() {
            Some((SharedString::from("Attention"), Signal::Waiting(Tone::Danger)))
        } else {
            None
        };

        let primary_cmd = if has_remote {
            Command::new("sync-now", "Sync now")
                .icon(Lucide::RefreshCw)
                .primary()
                .disabled(running)
                .on_trigger({
                    let this = this.clone();
                    move |_, cx| {
                        this.update(cx, |view, cx| {
                            sync_engine::sync(&view.engine, view.record.clone(), cx)
                        })
                        .ok();
                    }
                })
        } else {
            Command::new("commit-now", "Snapshot")
                .icon(Lucide::GitCommitHorizontal)
                .primary()
                .disabled(running)
                .on_trigger({
                    let this = this.clone();
                    move |_, cx| {
                        this.update(cx, |view, cx| {
                            sync_engine::commit(&view.engine, view.record.clone(), cx)
                        })
                        .ok();
                    }
                })
        };

        let secondary_cmd = has_remote.then(|| {
            Command::new("commit-secondary", "Snapshot")
                .icon(Lucide::GitCommitHorizontal)
                .disabled(running)
                .on_trigger({
                    let this = this.clone();
                    move |_, cx| {
                        this.update(cx, |view, cx| {
                            sync_engine::commit(&view.engine, view.record.clone(), cx)
                        })
                        .ok();
                    }
                })
        });

        let apply_cmd = Command::new("apply-remote", "Apply remote changes")
            .icon(Lucide::ArrowDownToLine)
            .overflow()
            .disabled(running)
            .on_trigger({
                let this = this.clone();
                move |_, cx| {
                    this.update(cx, |view, cx| {
                        sync_engine::apply(&view.engine, view.record.clone(), cx)
                    })
                    .ok();
                }
            });

        let gc_cmd = Command::new("clean-storage", "Clean unused storage")
            .icon(Lucide::Sparkles)
            .overflow()
            .disabled(running)
            .on_trigger({
                let this = this.clone();
                move |_, cx| {
                    this.update(cx, |view, cx| {
                        sync_engine::gc(&view.engine, view.record.clone(), cx)
                    })
                    .ok();
                }
            });

        let configure_cmd = Command::new("configure-connection", "Configure connection…")
            .icon(Lucide::Link2)
            .overflow()
            .on_trigger({
                let this = this.clone();
                move |window, cx| {
                    this.update(cx, |view, cx| view.open_connect(window, cx))
                        .ok();
                }
            });

        let refresh_cmd = Command::new("refresh-repo", "Refresh")
            .icon(Lucide::RotateCw)
            .overflow()
            .on_trigger({
                let this = this.clone();
                move |_, cx| {
                    this.update(cx, |view, cx| view.reload(cx)).ok();
                }
            });

        let versions_label = if self.data.versions.is_empty() {
            "Versions".to_string()
        } else {
            format!("Versions ({})", self.data.versions.len())
        };
        let files_label = if self.data.files.is_empty() {
            "Files".to_string()
        } else {
            format!("Files ({})", self.data.files.len())
        };

        let tabs = Tabs::new("repo-tabs", self.tab.key())
            .tab(RepoTab::Overview.key(), "Overview")
            .tab(RepoTab::Versions.key(), versions_label)
            .tab(RepoTab::Files.key(), files_label)
            .fill(true)
            .on_change({
                let this = this.clone();
                move |key, _, cx| {
                    let tab = RepoTab::from_key(key);
                    this.update(cx, |this, cx| this.set_tab(tab, cx)).ok();
                }
            });

        let tab_body = match self.tab {
            RepoTab::Overview => self.render_overview_tab(cx),
            RepoTab::Versions => self.render_versions_tab(active_version, cx),
            RepoTab::Files => self.render_files_tab(active_file, cx),
        };

        let body = column()
            .size_full()
            .child(tabs)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .child(fiber::prim::scroll_y("repo-tab-scroll", cx, tab_body)),
            );

        let mut screen = Screen::new(
            SharedString::from(format!("repo-{key}")),
            self.record.name.clone(),
        )
        .subtitle(match &self.data.remote {
            Some(remote) => connect::describe(remote),
            None => "Local repository".to_string(),
        })
        .status(status_pill)
        .page(page)
        .banner(self.status_banner(cx))
        .command(primary_cmd)
        .command(apply_cmd)
        .command(gc_cmd)
        .command(configure_cmd)
        .command(refresh_cmd)
        .scrolls(false)
        .content(body);

        if let Some(secondary) = secondary_cmd {
            screen = screen.secondary(secondary);
        }

        screen
    }
}

impl Render for RepoView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Fallback when rendered directly; normally rendered via `render_in_page`.
        self.render_overview_tab(cx)
    }
}
