//! The 3rd-pane inspector (and pushed detail page on compact screens) for:
//! - Inspecting a single version (changed files, painted diffs, revert & restore)
//! - Comparing two versions (`base` → `target`)
//! - Inspecting a single file's full version history and per-file reverts

use fiber::prim::{Surface, column, row, surface};
use fiber::{
    ActiveColors as _, ActiveScale as _, Busy, ButtonGroup, Collection, Command, Confirm, Empty,
    ItemActions, ListRow, Note, Notice, Page, Pill, Screen, SectionHeader, Skeleton, Stack, Text,
    Tile, TileSize, Tone,
};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, ClipboardItem, Context, Entity, EventEmitter, SharedString, Window, div,
};
use tresse_client::{FileDiffView, PathChange, PathHistoryItem, VersionEntry};

use crate::folders;
use crate::repo::diff_view;
use crate::repo::revert_dialog::{self, RevertRequest};
use crate::settings::RepoRecord;
use crate::sync_engine::{self, SyncEngine};
use crate::ui::{
    Lucide, change_count_pills, kind_icon, kind_label, status_color, status_icon, status_label,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InspectMode {
    Version {
        version_source: u64,
    },
    Compare {
        base_source: Option<u64>,
        target_source: u64,
    },
    FileHistory {
        path: String,
    },
}

/// Actions the inspector asks the shell / navigator to perform.
pub enum InspectorEvent {
    /// Open a file's full history pane.
    OpenFileHistory(String),
    /// Open a specific version's detail pane.
    OpenVersion(u64),
    /// Swap comparison direction (`base` ↔ `target`).
    OpenCompare {
        base_source: Option<u64>,
        target_source: u64,
    },
}

pub struct InspectorView {
    record: RepoRecord,
    mode: InspectMode,
    engine: Entity<SyncEngine>,
    last_revision: u64,
    loading: bool,
    error: Option<SharedString>,
    /// Loaded versions list (used for labels, numbers, and "revert to here").
    all_versions: Vec<VersionEntry>,
    /// Changed files for `Version` and `Compare` modes.
    changes: Vec<PathChange>,
    /// History entries for `FileHistory` mode.
    file_history: Vec<PathHistoryItem>,
    /// Currently selected path (in `Version` / `Compare` modes).
    selected_path: Option<String>,
    /// Currently selected version source (in `FileHistory` mode).
    selected_version: Option<u64>,
    diff_loading: bool,
    diff: Option<Result<FileDiffView, String>>,
    /// Counter to discard stale async diff responses.
    diff_seq: u64,
}

impl EventEmitter<InspectorEvent> for InspectorView {}

impl InspectorView {
    pub fn new(
        record: RepoRecord,
        mode: InspectMode,
        engine: Entity<SyncEngine>,
        cx: &mut Context<Self>,
    ) -> Self {
        let last_revision = engine.read(cx).revision(&record.path);
        cx.observe(&engine, |this, engine, cx| {
            let rev = engine.read(cx).revision(&this.record.path);
            if rev != this.last_revision {
                this.last_revision = rev;
                this.load(cx);
            } else {
                cx.notify();
            }
        })
        .detach();
        let mut view = Self {
            record,
            mode,
            engine,
            last_revision,
            loading: true,
            error: None,
            all_versions: Vec::new(),
            changes: Vec::new(),
            file_history: Vec::new(),
            selected_path: None,
            selected_version: None,
            diff_loading: false,
            diff: None,
            diff_seq: 0,
        };
        view.load(cx);
        view
    }

    pub fn record(&self) -> &RepoRecord {
        &self.record
    }

    pub fn load(&mut self, cx: &mut Context<Self>) {
        self.loading = true;
        self.error = None;
        let record = self.record.clone();
        let mode = self.mode.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let repo = folders::open(&record)?;
                    let versions = tresse_client::list_versions(&repo)?;
                    match mode {
                        InspectMode::Version { version_source } => {
                            let changes = versions
                                .iter()
                                .find(|v| v.source == version_source)
                                .map(|v| v.changes.clone())
                                .unwrap_or_default();
                            Ok::<_, String>((versions, changes, Vec::new()))
                        }
                        InspectMode::Compare {
                            base_source,
                            target_source,
                        } => {
                            let changes =
                                tresse_client::compare_versions(&repo, base_source, target_source)?;
                            Ok((versions, changes, Vec::new()))
                        }
                        InspectMode::FileHistory { path } => {
                            let history = tresse_client::file_history(&repo, &path)?;
                            Ok((versions, Vec::new(), history))
                        }
                    }
                })
                .await;

            this.update(cx, |this, cx| {
                this.loading = false;
                match result {
                    Ok((versions, changes, history)) => {
                        this.all_versions = versions;
                        this.changes = changes;
                        this.file_history = history;

                        match &this.mode {
                            InspectMode::Version { .. } | InspectMode::Compare { .. } => {
                                let keep = this.selected_path.as_ref().is_some_and(|p| {
                                    this.changes.iter().any(|c| &c.path == p)
                                });
                                if !keep {
                                    this.selected_path =
                                        this.changes.first().map(|c| c.path.clone());
                                }
                                if let Some(path) = this.selected_path.clone() {
                                    this.load_diff_for_path(path, cx);
                                } else {
                                    this.diff = None;
                                }
                            }
                            InspectMode::FileHistory { .. } => {
                                let keep = this.selected_version.is_some_and(|src| {
                                    this.file_history.iter().any(|h| h.source == src)
                                });
                                if !keep {
                                    this.selected_version =
                                        this.file_history.first().map(|h| h.source);
                                }
                                if let Some(src) = this.selected_version {
                                    this.load_diff_for_version(src, cx);
                                } else {
                                    this.diff = None;
                                }
                            }
                        }
                    }
                    Err(error) => {
                        this.error = Some(error.into());
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn load_diff_for_path(&mut self, path: String, cx: &mut Context<Self>) {
        self.selected_path = Some(path.clone());
        self.diff_loading = true;
        self.diff = None;
        self.diff_seq += 1;
        let seq = self.diff_seq;
        let record = self.record.clone();
        let mode = self.mode.clone();
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let repo = folders::open(&record)?;
                    match mode {
                        InspectMode::Version { version_source } => {
                            tresse_client::version_diff_file(&repo, version_source, &path)
                        }
                        InspectMode::Compare {
                            base_source,
                            target_source,
                        } => tresse_client::compare_file(&repo, base_source, target_source, &path),
                        InspectMode::FileHistory { .. } => Ok(FileDiffView::Untouched),
                    }
                })
                .await;
            this.update(cx, |this, cx| {
                if this.diff_seq == seq {
                    this.diff_loading = false;
                    this.diff = Some(result);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn load_diff_for_version(&mut self, version_source: u64, cx: &mut Context<Self>) {
        let InspectMode::FileHistory { path } = &self.mode else {
            return;
        };
        let path = path.clone();
        self.selected_version = Some(version_source);
        self.diff_loading = true;
        self.diff = None;
        self.diff_seq += 1;
        let seq = self.diff_seq;
        let record = self.record.clone();
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let repo = folders::open(&record)?;
                    tresse_client::version_diff_file(&repo, version_source, &path)
                })
                .await;
            this.update(cx, |this, cx| {
                if this.diff_seq == seq {
                    this.diff_loading = false;
                    this.diff = Some(result);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn version_info(&self, source: u64) -> Option<&VersionEntry> {
        self.all_versions.iter().find(|v| v.source == source)
    }

    fn versions_after_source(&self, target_source: u64) -> Vec<(u64, String)> {
        // `all_versions` is newest first, so everything strictly BEFORE target's
        // index in `all_versions` is strictly AFTER `target` in canonical order.
        let Some(pos) = self.all_versions.iter().position(|v| v.source == target_source) else {
            return Vec::new();
        };
        self.all_versions[..pos]
            .iter()
            .rev()
            .map(|v| (v.source, format!("#{} · {}", v.number, v.label)))
            .collect()
    }

    fn open_revert_single_version(
        &self,
        version_source: u64,
        scoped_path: Option<String>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let label = self
            .version_info(version_source)
            .map(|v| format!("#{} · {}", v.number, v.label))
            .unwrap_or_else(|| format!("{version_source:016x}"));
        let (title, subtitle) = match &scoped_path {
            Some(path) => (
                SharedString::from(format!("Undo change in {path}")),
                SharedString::from(format!(
                    "Creates a new version canceling {label}'s contribution to {path}. History is preserved."
                )),
            ),
            None => (
                SharedString::from(format!("Revert {label}")),
                SharedString::from(
                    "Creates a new version canceling this version's changes and updates affected \
                     files on disk. Nothing in history is erased.",
                ),
            ),
        };
        revert_dialog::open(
            RevertRequest {
                record: self.record.clone(),
                title,
                subtitle,
                version_sources: vec![version_source],
                version_labels: vec![label],
                scoped_paths: scoped_path.map(|p| vec![p]),
            },
            None,
            window,
            cx,
        );
    }

    fn open_revert_to_version(
        &self,
        target_source: u64,
        scoped_path: Option<String>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let after = self.versions_after_source(target_source);
        if after.is_empty() {
            Notice::new("This is already the latest version.").push(window, cx);
            return;
        }
        let target_label = self
            .version_info(target_source)
            .map(|v| format!("#{} · {}", v.number, v.label))
            .unwrap_or_else(|| format!("{target_source:016x}"));
        let sources: Vec<u64> = after.iter().map(|(s, _)| *s).collect();
        let labels: Vec<String> = after.iter().map(|(_, l)| l.clone()).collect();
        let (title, subtitle) = match &scoped_path {
            Some(path) => (
                SharedString::from(format!("Revert {path} to {target_label}")),
                SharedString::from(format!(
                    "Cancels {} later {} on {path} as a new version so it matches {target_label}.",
                    sources.len(),
                    if sources.len() == 1 { "version" } else { "versions" }
                )),
            ),
            None => (
                SharedString::from(format!("Revert folder to {target_label}")),
                SharedString::from(format!(
                    "Creates a new version canceling all {} {} after {target_label} and updates \
                     affected files on disk. History is preserved and syncs cleanly.",
                    sources.len(),
                    if sources.len() == 1 { "version" } else { "versions" }
                )),
            ),
        };
        revert_dialog::open(
            RevertRequest {
                record: self.record.clone(),
                title,
                subtitle,
                version_sources: sources,
                version_labels: labels,
                scoped_paths: scoped_path.map(|p| vec![p]),
            },
            None,
            window,
            cx,
        );
    }

    fn confirm_restore_version(&self, version_source: u64, window: &mut Window, cx: &mut App) {
        let Some(info) = self.version_info(version_source) else {
            return;
        };
        let label = info.label.clone();
        let number = info.number;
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
            format!("Restore working tree to #{}?", info.number),
        )
        .body(format!(
            "Writes every file from version {} to disk and removes files not present in it. \
             Uncommitted edits on disk will be overwritten. Unlike Revert, this does not create \
             a new version until your next commit or sync.",
            info.label
        ))
        .confirm(confirm)
        .open(window, cx);
    }

    fn render_diff_panel(&self, active_path: Option<&str>, cx: &App) -> AnyElement {
        let scale = cx.scale();
        if self.diff_loading {
            return surface(Surface::Card, cx)
                .w_full()
                .p(scale.space_l)
                .child(Busy::new("inspector-diff-busy").label("Loading diff…"))
                .into_any_element();
        }
        let Some(path) = active_path else {
            return Empty::new(Lucide::FileDiff, "Select a file")
                .body("Pick a file above to inspect its changes.")
                .into_any_element();
        };
        match &self.diff {
            Some(Ok(diff)) => diff_view::render_diff(
                SharedString::from(format!("inspector-diff-{path}")),
                path,
                diff,
                cx,
            ),
            Some(Err(error)) => Note::new(format!("Could not load diff: {error}"))
                .tone(Tone::Danger)
                .into_any_element(),
            None => div().into_any_element(),
        }
    }

    fn render_version_mode(&self, version_source: u64, cx: &mut Context<Self>) -> AnyElement {
        let scale = cx.scale();
        let colors = cx.colors();
        let this = cx.entity().downgrade();
        let running = self.engine.read(cx).status(&self.record.path).phase.is_running();

        let info = self.version_info(version_source);
        let is_latest = self
            .all_versions
            .first()
            .is_some_and(|v| v.source == version_source);

        let header_card = if let Some(info) = info {
            let label_copy = info.label.clone();
            let mut pills = Vec::new();
            if is_latest {
                pills.push(Pill::new("Latest", colors.accent).icon(Lucide::Sparkles));
            }
            pills.extend(change_count_pills(info.added, info.modified, info.deleted, cx));

            let revert_cmd = Command::new("revert-this-version", "Revert version…")
                .icon(Lucide::Undo2)
                .disabled(running)
                .on_trigger({
                    let this = this.clone();
                    move |window, cx| {
                        this.update(cx, |this, cx| {
                            this.open_revert_single_version(version_source, None, window, cx)
                        })
                        .ok();
                    }
                });

            let revert_to_cmd = Command::new("revert-to-version", "Revert to here…")
                .icon(Lucide::Clock)
                .disabled(running || is_latest)
                .on_trigger({
                    let this = this.clone();
                    move |window, cx| {
                        this.update(cx, |this, cx| {
                            this.open_revert_to_version(version_source, None, window, cx)
                        })
                        .ok();
                    }
                });

            let restore_cmd = Command::new("restore-version-files", "Restore files…")
                .icon(Lucide::FolderSync)
                .disabled(running)
                .on_trigger({
                    let this = this.clone();
                    move |window, cx| {
                        this.update(cx, |this, cx| {
                            this.confirm_restore_version(version_source, window, cx)
                        })
                        .ok();
                    }
                });

            let copy_cmd = Command::new("copy-version-id", "Copy version ID")
                .icon(Lucide::Copy)
                .on_trigger(move |window, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(label_copy.clone()));
                    gpui_android_glue::clipboard::push(cx);
                    Notice::new(format!("Copied {label_copy}.")).push(window, cx);
                });

            let actions = ButtonGroup::new("version-actions")
                .command(revert_cmd)
                .command(revert_to_cmd)
                .icon(restore_cmd)
                .icon(copy_cmd);

            surface(Surface::Elevated, cx)
                .w_full()
                .p(scale.space_l)
                .gap(scale.space_m)
                .child(
                    row()
                        .gap(scale.space_m)
                        .child(
                            Tile::new(Lucide::GitCommitHorizontal, colors.accent)
                                .size(TileSize::Medium),
                        )
                        .child(
                            column()
                                .flex_1()
                                .min_w_0()
                                .gap(scale.space_xs)
                                .child(
                                    row()
                                        .flex_wrap()
                                        .gap(scale.space_s)
                                        .child(Text::title(format!("Version #{}", info.number)))
                                        .children(pills),
                                )
                                .child(Text::mono(info.label.clone()).muted().truncate()),
                        ),
                )
                .child(row().flex_wrap().gap(scale.space_s).child(actions))
                .into_any_element()
        } else {
            Note::new("Version not found in this repository.")
                .tone(Tone::Warning)
                .into_any_element()
        };

        let files_section = if self.changes.is_empty() {
            Empty::new(Lucide::FileCheck, "No file changes")
                .body("This version recorded no tracked file changes.")
                .into_any_element()
        } else {
            let rows: Vec<ListRow> = self
                .changes
                .iter()
                .map(|change| {
                    let path = change.path.clone();
                    let selected = self.selected_path.as_deref() == Some(path.as_str());
                    let color = status_color(change.status, cx);
                    let click_this = this.clone();
                    let click_path = path.clone();
                    let hist_this = this.clone();
                    let hist_path = path.clone();
                    let rev_this = this.clone();
                    let rev_path = path.clone();

                    ListRow::new(
                        SharedString::from(format!("ver-file-{path}")),
                        path.clone(),
                    )
                    .leading(Tile::new(status_icon(change.status), color))
                    .pills([
                        Pill::new(status_label(change.status), color),
                        Pill::new(kind_label(change.kind), colors.muted).icon(kind_icon(change.kind)),
                    ])
                    .selected(selected)
                    .on_activate(move |_, cx| {
                        click_this
                            .update(cx, |this, cx| {
                                this.load_diff_for_path(click_path.clone(), cx)
                            })
                            .ok();
                    })
                    .actions(
                        ItemActions::new()
                            .title(path.clone())
                            .command(
                                Command::new(
                                    SharedString::from(format!("open-file-hist-{path}")),
                                    "File history",
                                )
                                .icon(Lucide::Clock)
                                .on_trigger(move |_, cx| {
                                    hist_this
                                        .update(cx, |_, cx| {
                                            cx.emit(InspectorEvent::OpenFileHistory(
                                                hist_path.clone(),
                                            ))
                                        })
                                        .ok();
                                }),
                            )
                            .command(
                                Command::new(
                                    SharedString::from(format!("revert-ver-file-{path}")),
                                    "Revert this file…",
                                )
                                .icon(Lucide::Undo2)
                                .disabled(running)
                                .on_trigger(move |window, cx| {
                                    rev_this
                                        .update(cx, |this, cx| {
                                            this.open_revert_single_version(
                                                version_source,
                                                Some(rev_path.clone()),
                                                window,
                                                cx,
                                            )
                                        })
                                        .ok();
                                }),
                            ),
                    )
                })
                .collect();

            surface(Surface::Card, cx)
                .w_full()
                .p(scale.space_s)
                .child(Collection::new("version-changes").section(
                    SectionHeader::new(format!(
                        "Changed files ({})",
                        self.changes.len()
                    )),
                    rows,
                ))
                .into_any_element()
        };

        Stack::new()
            .child(header_card)
            .child(files_section)
            .child(self.render_diff_panel(self.selected_path.as_deref(), cx))
            .into_any_element()
    }

    fn render_compare_mode(
        &self,
        base_source: Option<u64>,
        target_source: u64,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let scale = cx.scale();
        let colors = cx.colors();
        let this = cx.entity().downgrade();

        let base_label = base_source
            .and_then(|s| self.version_info(s))
            .map(|v| format!("#{} · {}", v.number, v.label))
            .unwrap_or_else(|| "(empty)".to_string());
        let target_label = self
            .version_info(target_source)
            .map(|v| format!("#{} · {}", v.number, v.label))
            .unwrap_or_else(|| format!("{target_source:016x}"));

        let swap = base_source.map(|base| {
            Command::new("swap-compare", "Swap direction")
                .icon(Lucide::ArrowLeftRight)
                .on_trigger({
                    let this = this.clone();
                    move |_, cx| {
                        this.update(cx, |_, cx| {
                            cx.emit(InspectorEvent::OpenCompare {
                                base_source: Some(target_source),
                                target_source: base,
                            })
                        })
                        .ok();
                    }
                })
        });

        let header_card = surface(Surface::Elevated, cx)
            .w_full()
            .p(scale.space_l)
            .gap(scale.space_m)
            .child(
                row()
                    .gap(scale.space_m)
                    .child(Tile::new(Lucide::GitCompareArrows, colors.info).size(TileSize::Medium))
                    .child(
                        column()
                            .flex_1()
                            .min_w_0()
                            .gap(scale.space_xs)
                            .child(Text::title("Compare versions"))
                            .child(
                                row()
                                    .flex_wrap()
                                    .gap(scale.space_xs)
                                    .child(Pill::new(base_label, colors.muted))
                                    .child(Text::small("→").muted())
                                    .child(Pill::new(target_label, colors.accent)),
                            ),
                    )
                    .children(swap.map(|cmd| cmd.as_button())),
            )
            .into_any_element();

        let files_section = if self.changes.is_empty() {
            Empty::new(Lucide::Check, "No differences")
                .body("Both versions have identical tracked files.")
                .into_any_element()
        } else {
            let rows: Vec<ListRow> = self
                .changes
                .iter()
                .map(|change| {
                    let path = change.path.clone();
                    let selected = self.selected_path.as_deref() == Some(path.as_str());
                    let color = status_color(change.status, cx);
                    let click_this = this.clone();
                    let click_path = path.clone();

                    ListRow::new(
                        SharedString::from(format!("cmp-file-{path}")),
                        path.clone(),
                    )
                    .leading(Tile::new(status_icon(change.status), color))
                    .pills([
                        Pill::new(status_label(change.status), color),
                        Pill::new(kind_label(change.kind), colors.muted).icon(kind_icon(change.kind)),
                    ])
                    .selected(selected)
                    .on_activate(move |_, cx| {
                        click_this
                            .update(cx, |this, cx| {
                                this.load_diff_for_path(click_path.clone(), cx)
                            })
                            .ok();
                    })
                })
                .collect();

            surface(Surface::Card, cx)
                .w_full()
                .p(scale.space_s)
                .child(Collection::new("compare-changes").section(
                    SectionHeader::new(format!(
                        "Changed files ({})",
                        self.changes.len()
                    )),
                    rows,
                ))
                .into_any_element()
        };

        Stack::new()
            .child(header_card)
            .child(files_section)
            .child(self.render_diff_panel(self.selected_path.as_deref(), cx))
            .into_any_element()
    }

    fn render_file_history_mode(&self, path: &str, cx: &mut Context<Self>) -> AnyElement {
        let scale = cx.scale();
        let colors = cx.colors();
        let this = cx.entity().downgrade();
        let running = self.engine.read(cx).status(&self.record.path).phase.is_running();

        let selected_source = self.selected_version;
        let selected_is_latest = selected_source
            .and_then(|src| self.all_versions.first().map(|latest| latest.source == src))
            .unwrap_or(true);

        let header_actions = selected_source.map(|src| {
            let path_for_undo = path.to_string();
            let path_for_to = path.to_string();
            ButtonGroup::new("file-history-actions")
                .command(
                    Command::new("revert-file-change", "Undo this change…")
                        .icon(Lucide::Undo2)
                        .disabled(running)
                        .on_trigger({
                            let this = this.clone();
                            move |window, cx| {
                                this.update(cx, |this, cx| {
                                    this.open_revert_single_version(
                                        src,
                                        Some(path_for_undo.clone()),
                                        window,
                                        cx,
                                    )
                                })
                                .ok();
                            }
                        }),
                )
                .command(
                    Command::new("revert-file-to-version", "Revert file to version…")
                        .icon(Lucide::Clock)
                        .disabled(running || selected_is_latest)
                        .on_trigger({
                            let this = this.clone();
                            move |window, cx| {
                                this.update(cx, |this, cx| {
                                    this.open_revert_to_version(
                                        src,
                                        Some(path_for_to.clone()),
                                        window,
                                        cx,
                                    )
                                })
                                .ok();
                            }
                        }),
                )
        });

        let header_card = surface(Surface::Elevated, cx)
            .w_full()
            .p(scale.space_l)
            .gap(scale.space_m)
            .child(
                row()
                    .gap(scale.space_m)
                    .child(Tile::new(Lucide::FileClock, colors.accent).size(TileSize::Medium))
                    .child(
                        column()
                            .flex_1()
                            .min_w_0()
                            .gap(scale.space_xs)
                            .child(Text::title(path.to_string()).truncate())
                            .child(
                                Text::small(format!(
                                    "Touched in {} {}",
                                    self.file_history.len(),
                                    if self.file_history.len() == 1 {
                                        "version"
                                    } else {
                                        "versions"
                                    }
                                ))
                                .muted(),
                            ),
                    ),
            )
            .children(header_actions.map(|group| row().flex_wrap().child(group)))
            .into_any_element();

        let timeline_section = if self.file_history.is_empty() {
            Empty::new(Lucide::Clock, "No history for this path")
                .body("No version has recorded changes for this file yet.")
                .into_any_element()
        } else {
            let rows: Vec<ListRow> = self
                .file_history
                .iter()
                .map(|item| {
                    let src = item.source;
                    let selected = self.selected_version == Some(src);
                    let color = status_color(item.status, cx);
                    let click_this = this.clone();
                    let open_ver_this = this.clone();
                    let undo_this = this.clone();
                    let to_this = this.clone();
                    let path_owned = path.to_string();
                    let path_owned2 = path.to_string();
                    let is_latest = self
                        .all_versions
                        .first()
                        .is_some_and(|v| v.source == src);

                    ListRow::new(
                        ("fh-ver", src),
                        format!("#{} · {}", item.version_number, item.label),
                    )
                    .leading(Tile::new(status_icon(item.status), color))
                    .pills([Pill::new(status_label(item.status), color)])
                    .selected(selected)
                    .on_activate(move |_, cx| {
                        click_this
                            .update(cx, |this, cx| this.load_diff_for_version(src, cx))
                            .ok();
                    })
                    .actions(
                        ItemActions::new()
                            .title(format!("#{}", item.version_number))
                            .command(
                                Command::new(("fh-open-ver", src), "Open full version")
                                    .icon(Lucide::GitCommitHorizontal)
                                    .on_trigger(move |_, cx| {
                                        open_ver_this
                                            .update(cx, |_, cx| {
                                                cx.emit(InspectorEvent::OpenVersion(src))
                                            })
                                            .ok();
                                    }),
                            )
                            .command(
                                Command::new(("fh-undo", src), "Undo this change…")
                                    .icon(Lucide::Undo2)
                                    .disabled(running)
                                    .on_trigger(move |window, cx| {
                                        undo_this
                                            .update(cx, |this, cx| {
                                                this.open_revert_single_version(
                                                    src,
                                                    Some(path_owned.clone()),
                                                    window,
                                                    cx,
                                                )
                                            })
                                            .ok();
                                    }),
                            )
                            .command(
                                Command::new(("fh-to", src), "Revert file to this version…")
                                    .icon(Lucide::Clock)
                                    .disabled(running || is_latest)
                                    .on_trigger(move |window, cx| {
                                        to_this
                                            .update(cx, |this, cx| {
                                                this.open_revert_to_version(
                                                    src,
                                                    Some(path_owned2.clone()),
                                                    window,
                                                    cx,
                                                )
                                            })
                                            .ok();
                                    }),
                            ),
                    )
                })
                .collect();

            surface(Surface::Card, cx)
                .w_full()
                .p(scale.space_s)
                .child(
                    Collection::new("file-history-list")
                        .section(SectionHeader::new("File timeline"), rows),
                )
                .into_any_element()
        };

        Stack::new()
            .child(header_card)
            .child(timeline_section)
            .child(self.render_diff_panel(Some(path), cx))
            .into_any_element()
    }

    pub fn render_in_page(&self, page: &Page, cx: &mut Context<Self>) -> impl IntoElement {
        let (title, subtitle): (SharedString, SharedString) = match &self.mode {
            InspectMode::Version { version_source } => {
                if let Some(info) = self.version_info(*version_source) {
                    (
                        format!("Version #{}", info.number).into(),
                        info.label.clone().into(),
                    )
                } else {
                    ("Version".into(), self.record.name.clone().into())
                }
            }
            InspectMode::Compare { .. } => (
                "Compare".into(),
                self.record.name.clone().into(),
            ),
            InspectMode::FileHistory { path } => {
                let file_name = path.rsplit('/').next().unwrap_or(path);
                (file_name.to_string().into(), path.clone().into())
            }
        };

        let content: AnyElement = if self.loading {
            Stack::new()
                .child(Skeleton::rows(6).with_avatar())
                .into_any_element()
        } else if let Some(error) = &self.error {
            Stack::new()
                .child(Note::new(error.clone()).tone(Tone::Danger))
                .into_any_element()
        } else {
            match &self.mode {
                InspectMode::Version { version_source } => {
                    self.render_version_mode(*version_source, cx)
                }
                InspectMode::Compare {
                    base_source,
                    target_source,
                } => self.render_compare_mode(*base_source, *target_source, cx),
                InspectMode::FileHistory { path } => self.render_file_history_mode(path, cx),
            }
        };

        Screen::new("inspector", title)
            .subtitle(subtitle)
            .page(page)
            .content(content)
    }
}

impl Render for InspectorView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Standalone render fallback (normally rendered via `render_in_page`).
        let scale = cx.scale();
        div()
            .size_full()
            .p(scale.space_m)
            .child(if self.loading {
                Skeleton::rows(5).into_any_element()
            } else {
                match &self.mode {
                    InspectMode::Version { version_source } => {
                        self.render_version_mode(*version_source, cx)
                    }
                    InspectMode::Compare {
                        base_source,
                        target_source,
                    } => self.render_compare_mode(*base_source, *target_source, cx),
                    InspectMode::FileHistory { path } => self.render_file_history_mode(path, cx),
                }
            })
    }
}
