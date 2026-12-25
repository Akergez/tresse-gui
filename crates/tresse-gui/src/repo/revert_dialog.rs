//! Revert preview dialog / bottom sheet: inspects every file a revert will
//! affect, lets the person cherry-pick paths and preview resulting diffs, and
//! executes the revert as a new Tresse CRDT version.

use std::collections::BTreeSet;
use std::rc::Rc;

use fiber::prim::{Surface, column, pressable, row, surface};
use fiber::{
    ActiveColors as _, ActivePalette as _, ActiveScale as _, Busy, Collection, Form, Icon, Note,
    Notice, Pill, Sizable as _, Skeleton, Text, Toggle, Tone,
};
use gpui_kit::prelude::*;
use gpui_kit::{App, Context, SharedString, Window, div, rems};
use tresse_client::{FileDiffView, PathChange};

use crate::folders;
use crate::repo::diff_view;
use crate::settings::RepoRecord;
use crate::sync_engine::{self, SyncEngine};
use crate::ui::{Lucide, status_color, status_icon, status_label};

/// What the user asked to revert.
#[derive(Clone, Debug)]
pub struct RevertRequest {
    pub record: RepoRecord,
    /// Human-readable title for the dialog/sheet (e.g. "Revert version #4" or
    /// "Revert to #2").
    pub title: SharedString,
    /// Short explanation of what will happen.
    pub subtitle: SharedString,
    /// Version sources to cancel (`S` in `E \ S`).
    pub version_sources: Vec<u64>,
    /// Display labels corresponding to `version_sources`.
    pub version_labels: Vec<String>,
    /// Optional path scope (e.g. when reverting a single file from File History).
    pub scoped_paths: Option<Vec<String>>,
}

/// Opens the Material 3 revert preview dialog (desktop) or bottom sheet (phone).
pub fn open(
    request: RevertRequest,
    on_reverted: Option<Rc<dyn Fn(&mut Window, &mut App)>>,
    window: &mut Window,
    cx: &mut App,
) {
    let title = request.title.clone();
    let view = cx.new(|cx| RevertPreviewView::new(request, cx));
    let committing = view.clone();
    Form::new(title, view)
        .commit("Revert changes", move |window, cx| {
            let plan = committing.read(cx).commit_plan();
            let Some((record, sources, paths)) = plan else {
                Notice::new("Select at least one file to revert.").push(window, cx);
                return false;
            };
            let engine = SyncEngine::global(cx);
            let on_reverted = on_reverted.clone();
            let window_handle = window.window_handle();
            sync_engine::revert_versions(
                &engine,
                record,
                sources,
                paths,
                move |result, cx| {
                    let _ = window_handle.update(cx, |_, window, cx| match result {
                        Ok(report) => {
                            if let Some(cb) = &on_reverted {
                                cb(window, cx);
                            }
                            let msg = match report.version_label {
                                Some(label) => {
                                    if report.skipped.is_empty() {
                                        format!(
                                            "Created revert version {label} ({} restored, {} removed).",
                                            report.restored, report.removed
                                        )
                                    } else {
                                        format!(
                                            "Created revert version {label} ({} restored, {} removed, {} kept local edits).",
                                            report.restored,
                                            report.removed,
                                            report.skipped.len()
                                        )
                                    }
                                }
                                None => "Files are already at that state.".to_string(),
                            };
                            Notice::new(msg).tone(Tone::Success).push(window, cx);
                        }
                        Err(error) => {
                            Notice::error(format!("Revert failed: {error}")).push(window, cx);
                        }
                    });
                },
                cx,
            );
            true
        })
        .width(rems(50.))
        .open(window, cx);
}

struct RevertPreviewView {
    request: RevertRequest,
    loading: bool,
    error: Option<SharedString>,
    changes: Vec<PathChange>,
    selected_paths: BTreeSet<String>,
    inspected_path: Option<String>,
    diff_loading: bool,
    diff: Option<Result<FileDiffView, String>>,
}

impl RevertPreviewView {
    fn new(request: RevertRequest, cx: &mut Context<Self>) -> Self {
        let mut view = Self {
            request,
            loading: true,
            error: None,
            changes: Vec::new(),
            selected_paths: BTreeSet::new(),
            inspected_path: None,
            diff_loading: false,
            diff: None,
        };
        view.load_preview(cx);
        view
    }

    fn load_preview(&mut self, cx: &mut Context<Self>) {
        let record = self.request.record.clone();
        let sources = self.request.version_sources.clone();
        let scoped = self.request.scoped_paths.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let repo = folders::open(&record)?;
                    tresse_client::preview_revert(&repo, &sources, scoped.as_deref())
                })
                .await;
            this.update(cx, |this, cx| {
                this.loading = false;
                match result {
                    Ok(changes) => {
                        this.selected_paths =
                            changes.iter().map(|c| c.path.clone()).collect();
                        let first = changes.first().map(|c| c.path.clone());
                        this.changes = changes;
                        if let Some(path) = first {
                            this.inspect_path(path, cx);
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

    fn inspect_path(&mut self, path: String, cx: &mut Context<Self>) {
        self.inspected_path = Some(path.clone());
        self.diff_loading = true;
        self.diff = None;
        cx.notify();

        let record = self.request.record.clone();
        let sources = self.request.version_sources.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn({
                    let path = path.clone();
                    async move {
                        let repo = folders::open(&record)?;
                        tresse_client::preview_revert_file(&repo, &sources, &path)
                    }
                })
                .await;
            this.update(cx, |this, cx| {
                if this.inspected_path.as_deref() == Some(path.as_str()) {
                    this.diff_loading = false;
                    this.diff = Some(result);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn toggle_path(&mut self, path: &str, checked: bool, cx: &mut Context<Self>) {
        if checked {
            self.selected_paths.insert(path.to_string());
        } else {
            self.selected_paths.remove(path);
        }
        cx.notify();
    }

    /// Returns the execution plan if the form can commit right now.
    fn commit_plan(&self) -> Option<(RepoRecord, Vec<u64>, Option<Vec<String>>)> {
        if self.loading || self.changes.is_empty() || self.selected_paths.is_empty() {
            return None;
        }
        let all_selected = self.selected_paths.len() == self.changes.len()
            && self.request.scoped_paths.is_none();
        let paths = if all_selected {
            None
        } else {
            Some(self.selected_paths.iter().cloned().collect())
        };
        Some((
            self.request.record.clone(),
            self.request.version_sources.clone(),
            paths,
        ))
    }
}

impl Render for RevertPreviewView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let scale = cx.scale();
        let colors = cx.colors();
        let palette = cx.palette();

        let mut header_pills = Vec::new();
        for label in self.request.version_labels.iter().take(4) {
            header_pills.push(Pill::new(label.clone(), colors.accent).icon(Lucide::Clock));
        }
        if self.request.version_labels.len() > 4 {
            header_pills.push(Pill::new(
                format!("+{} more", self.request.version_labels.len() - 4),
                colors.muted,
            ));
        }

        let intro = column()
            .gap(scale.space_s)
            .child(
                Note::new(self.request.subtitle.clone()).tone(Tone::Info),
            )
            .when(!header_pills.is_empty(), |col| {
                col.child(row().flex_wrap().gap(scale.space_xs).children(header_pills))
            });

        if self.loading {
            return column()
                .w_full()
                .gap(scale.space_m)
                .child(intro)
                .child(Skeleton::rows(4))
                .into_any_element();
        }

        if let Some(error) = &self.error {
            return column()
                .w_full()
                .gap(scale.space_m)
                .child(intro)
                .child(Note::new(error.clone()).tone(Tone::Danger))
                .into_any_element();
        }

        if self.changes.is_empty() {
            return column()
                .w_full()
                .gap(scale.space_m)
                .child(intro)
                .child(
                    Note::new(
                        "Nothing would change: later versions already brought these paths to the \
                         target state.",
                    )
                    .tone(Tone::Warning),
                )
                .into_any_element();
        }

        let this = cx.entity().downgrade();
        let rows: Vec<_> = self
            .changes
            .iter()
            .map(|change| {
                let path = change.path.clone();
                let checked = self.selected_paths.contains(&path);
                let inspected = self.inspected_path.as_deref() == Some(path.as_str());
                let color = status_color(change.status, cx);
                let toggle_this = this.clone();
                let toggle_path = path.clone();
                let inspect_this = this.clone();
                let inspect_path = path.clone();
                let status = change.status;

                row()
                    .w_full()
                    .px(scale.space_s)
                    .py(scale.space_xs)
                    .gap(scale.space_s)
                    .rounded(scale.radius_chip)
                    .when(inspected, |r| r.bg(palette.secondary_container))
                    .child(
                        Toggle::new(
                            SharedString::from(format!("revert-check-{path}")),
                            "",
                            checked,
                        )
                            .on_change(move |on, _, cx| {
                                toggle_this
                                    .update(cx, |this, cx| this.toggle_path(&toggle_path, on, cx))
                                    .ok();
                            }),
                    )
                    .child(
                        pressable(SharedString::from(format!("revert-inspect-{path}")), cx)
                            .flex_1()
                            .min_w_0()
                            .px(scale.space_s)
                            .py(scale.space_xs)
                            .rounded(scale.radius_chip)
                            .gap(scale.space_s)
                            .on_click(move |_, _, cx| {
                                inspect_this
                                    .update(cx, |this, cx| {
                                        this.inspect_path(inspect_path.clone(), cx)
                                    })
                                    .ok();
                            })
                            .child(Icon::new(status_icon(status)).small().text_color(color))
                            .child(Text::mono(path).truncate().grow())
                            .child(Pill::new(status_label(status), color)),
                    )
            })
            .collect();

        let summary_text = format!(
            "{} of {} {} selected — click a file to preview the resulting diff",
            self.selected_paths.len(),
            self.changes.len(),
            if self.changes.len() == 1 { "file" } else { "files" }
        );

        let diff_preview = if let Some(path) = &self.inspected_path {
            if self.diff_loading {
                surface(Surface::Card, cx)
                    .w_full()
                    .p(scale.space_l)
                    .child(Busy::new("revert-diff-loading").label(format!("Loading diff for {path}…")))
                    .into_any_element()
            } else if let Some(result) = &self.diff {
                match result {
                    Ok(diff) => diff_view::render_diff(
                        SharedString::from(format!("revert-diff-{path}")),
                        path,
                        diff,
                        cx,
                    ),
                    Err(error) => Note::new(format!("Could not load diff: {error}"))
                        .tone(Tone::Danger)
                        .into_any_element(),
                }
            } else {
                div().into_any_element()
            }
        } else {
            div().into_any_element()
        };

        column()
            .w_full()
            .gap(scale.space_m)
            .child(intro)
            .child(Text::small(summary_text).muted())
            .child(Collection::new("revert-paths").boxed(rems(11.)).children(rows))
            .child(diff_preview)
            .into_any_element()
    }
}
