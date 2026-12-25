use std::collections::HashMap;

use fiber::prim::{Surface, column, row, surface};
use fiber::{
    ActiveColors as _, ActiveScale as _, AppFrame, ButtonGroup, Command, Empty, Icon, Menu,
    Navigator, NavigatorEvent, NavigatorState, Page, Route as FiberRoute, Screen, Sizable as _,
    Text, Tile, TileSize,
};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, Context, Entity, FocusHandle, Pixels, Rems, SharedString, Subscription,
    Window, div, px, rems,
};

use crate::connect;
use crate::repo::inspector::{InspectMode, InspectorEvent, InspectorView};
use crate::repo::{self, RepoView};
use crate::repos::{self, Repositories};
use crate::settings::RepoRecord;
use crate::shell::{
    AddFolder, CONTEXT, CommitActive, GoBack, OpenSettings, RefreshActive, SyncActive,
};
use crate::sync_engine::{self, SyncEngine};
use crate::ui::Lucide;

/// What the window is showing, for the scripted checks.
pub enum Stage {
    /// Nothing has been decided yet: the window has only just opened.
    Starting,
    /// The folders this installation manages.
    Repositories,
    /// One folder's workspace (or a version/diff/file-history pane over it).
    Repository(Entity<RepoView>),
}

/// Every navigable place in the application.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Route {
    /// The managed Tresse folders list.
    Folders,
    /// Shown beside `Folders` on wide windows when no folder is open.
    Welcome,
    /// One folder's workspace (Overview / Versions / Files).
    Repository(String),
    /// Inspecting a single version's changed files, diffs, and revert/restore actions.
    VersionDetail { repo: String, version_source: u64 },
    /// Comparing two versions (`base_source` → `target_source`).
    Compare {
        repo: String,
        base_source: Option<u64>,
        target_source: u64,
    },
    /// Viewing the full version timeline and diffs of a single tracked file.
    FileHistory { repo: String, path: String },
}

impl Route {
    pub fn repo_path(&self) -> Option<&str> {
        match self {
            Route::Folders | Route::Welcome => None,
            Route::Repository(path)
            | Route::VersionDetail { repo: path, .. }
            | Route::Compare { repo: path, .. }
            | Route::FileHistory { repo: path, .. } => Some(path.as_str()),
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            Route::Folders => "folders",
            Route::Welcome => "welcome",
            Route::Repository(_) => "repository",
            Route::VersionDetail { .. } => "version",
            Route::Compare { .. } => "compare",
            Route::FileHistory { .. } => "file-history",
        }
    }

    fn column_key(&self) -> ColumnKey {
        match self {
            Route::Folders => ColumnKey::Folders,
            Route::Repository(_) => ColumnKey::Repository,
            _ => ColumnKey::Inspector,
        }
    }
}

impl FiberRoute for Route {
    fn companion(&self) -> Option<Self> {
        match self {
            Route::Folders | Route::Welcome => None,
            Route::Repository(_) => Some(Route::Folders),
            Route::VersionDetail { repo, .. }
            | Route::Compare { repo, .. }
            | Route::FileHistory { repo, .. } => Some(Route::Repository(repo.clone())),
        }
    }

    fn wide_detail(&self) -> Option<Self> {
        match self {
            Route::Folders => Some(Route::Welcome),
            _ => None,
        }
    }

    fn column_width(&self) -> Rems {
        match self {
            Route::Folders => rems(18.5),
            Route::Repository(_) => rems(25.5),
            _ => rems(28.),
        }
    }

    fn scrolls_sideways(&self) -> bool {
        matches!(
            self,
            Route::VersionDetail { .. } | Route::Compare { .. } | Route::FileHistory { .. }
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum ColumnKey {
    Folders,
    Repository,
    Inspector,
}

pub struct Shell {
    started: bool,
    navigator: Entity<NavigatorState<Route>>,
    repositories: Entity<Repositories>,
    engine: Entity<SyncEngine>,
    active_repo: Option<(String, Entity<RepoView>)>,
    active_inspector: Option<(String, InspectMode, Entity<InspectorView>)>,
    column_widths: HashMap<ColumnKey, Pixels>,
    /// The window's own focus, so the shortcuts work wherever the keyboard
    /// was last.
    focus: FocusHandle,
    _appearance: Subscription,
    _repositories: Subscription,
    _navigator: Subscription,
    _engine: Subscription,
    _repo_sub: Option<Subscription>,
    _inspector_sub: Option<Subscription>,
}

impl Shell {
    /// What the window is showing, for the scripted checks.
    pub fn stage(&self, cx: &App) -> Stage {
        if !self.started {
            return Stage::Starting;
        }
        match self.navigator.read(cx).top() {
            Route::Folders | Route::Welcome => Stage::Repositories,
            _ => match &self.active_repo {
                Some((_, view)) => Stage::Repository(view.clone()),
                None => Stage::Repositories,
            },
        }
    }

    /// The current top route in the navigator, for scripted checks.
    pub fn route(&self, cx: &App) -> Route {
        self.navigator.read(cx).top().clone()
    }

    /// The list of folders, for the scripted checks.
    pub fn repositories(&self) -> &Entity<Repositories> {
        &self.repositories
    }

    pub(super) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        // Only now is there a window to ask what the desktop looks like.
        crate::appearance::apply(Some(window), cx);
        let appearance = window
            .observe_window_appearance(|window, cx| crate::appearance::apply(Some(window), cx));
        let engine = SyncEngine::global(cx);
        let repositories = cx.new(|cx| Repositories::new(cx));
        let navigator = cx.new(|_| NavigatorState::new(Route::Folders));

        let repo_list_sub = cx.subscribe_in(
            &repositories,
            window,
            |shell, _, event: &repos::Event, window, cx| {
                shell.repositories_event(event, window, cx)
            },
        );
        let nav_sub = cx.subscribe(&navigator, |shell, _, _: &NavigatorEvent, cx| {
            shell.sync_selection(cx);
        });
        let engine_sub = cx.observe(&engine, |_, _, cx| cx.notify());

        Shell {
            started: false,
            navigator,
            repositories,
            engine,
            active_repo: None,
            active_inspector: None,
            column_widths: HashMap::new(),
            focus: cx.focus_handle(),
            _appearance: appearance,
            _repositories: repo_list_sub,
            _navigator: nav_sub,
            _engine: engine_sub,
            _repo_sub: None,
            _inspector_sub: None,
        }
    }

    /// Decides what this window is for. Runs once, right after it opens.
    pub(super) fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
        self.started = true;
        cx.notify();
    }

    fn sync_selection(&mut self, cx: &mut Context<Self>) {
        let top = self.navigator.read(cx).top().clone();
        let selected_repo = top.repo_path().map(str::to_string);
        self.repositories.update(cx, |repos, cx| {
            repos.set_selected(selected_repo, cx);
        });
        cx.notify();
    }

    fn repositories_event(
        &mut self,
        event: &repos::Event,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            repos::Event::Open(record) => self.open_repo(record.clone(), window, cx),
            repos::Event::Removed(path) => {
                let removed = path.clone();
                if self
                    .active_repo
                    .as_ref()
                    .is_some_and(|(p, _)| p == &removed)
                {
                    self.active_repo = None;
                    self._repo_sub = None;
                }
                if self
                    .active_inspector
                    .as_ref()
                    .is_some_and(|(p, _, _)| p == &removed)
                {
                    self.active_inspector = None;
                    self._inspector_sub = None;
                }
                self.navigator.update(cx, |nav, cx| {
                    nav.retain(|r| r.repo_path() != Some(removed.as_str()), cx);
                });
                cx.notify();
            }
        }
    }

    /// Opens one folder's workspace in the navigator.
    fn open_repo(&mut self, record: RepoRecord, window: &mut Window, cx: &mut Context<Self>) {
        let path = record.path.clone();
        let reuse = self
            .active_repo
            .as_ref()
            .is_some_and(|(p, _)| p == &path);
        if !reuse {
            let engine = self.engine.clone();
            let view = cx.new(|cx| RepoView::new(record, engine, window, cx));
            let subscription = cx.subscribe_in(
                &view,
                window,
                |shell, view, event: &repo::Event, window, cx| {
                    let record = view.read(cx).record().clone();
                    match event {
                        repo::Event::Changed => {
                            shell.repositories.update(cx, |repositories, cx| {
                                repositories.reload(cx);
                                cx.notify();
                            });
                            view.update(cx, |view, cx| view.reload(cx));
                        }
                        repo::Event::OpenVersion(version_source) => {
                            shell.open_inspector(
                                record,
                                InspectMode::Version {
                                    version_source: *version_source,
                                },
                                window,
                                cx,
                            );
                        }
                        repo::Event::OpenCompare {
                            base_source,
                            target_source,
                        } => {
                            shell.open_inspector(
                                record,
                                InspectMode::Compare {
                                    base_source: *base_source,
                                    target_source: *target_source,
                                },
                                window,
                                cx,
                            );
                        }
                        repo::Event::OpenFileHistory(file_path) => {
                            shell.open_inspector(
                                record,
                                InspectMode::FileHistory {
                                    path: file_path.clone(),
                                },
                                window,
                                cx,
                            );
                        }
                    }
                },
            );
            self._repo_sub = Some(subscription);
            self.active_repo = Some((path.clone(), view));
            self.active_inspector = None;
            self._inspector_sub = None;
        }
        self.navigator.update(cx, |nav, cx| {
            nav.set_stack(vec![Route::Folders, Route::Repository(path)], cx);
        });
        self.sync_selection(cx);
    }

    /// Opens or updates the 3rd-pane inspector (version detail, compare, or file history).
    fn open_inspector(
        &mut self,
        record: RepoRecord,
        mode: InspectMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let repo_path = record.path.clone();
        let route = match &mode {
            InspectMode::Version { version_source } => Route::VersionDetail {
                repo: repo_path.clone(),
                version_source: *version_source,
            },
            InspectMode::Compare {
                base_source,
                target_source,
            } => Route::Compare {
                repo: repo_path.clone(),
                base_source: *base_source,
                target_source: *target_source,
            },
            InspectMode::FileHistory { path } => Route::FileHistory {
                repo: repo_path.clone(),
                path: path.clone(),
            },
        };

        let reuse = self
            .active_inspector
            .as_ref()
            .is_some_and(|(p, m, _)| p == &repo_path && m == &mode);
        if !reuse {
            let engine = self.engine.clone();
            let view = cx.new(|cx| InspectorView::new(record, mode.clone(), engine, cx));
            let sub = cx.subscribe_in(
                &view,
                window,
                |shell, view, event: &InspectorEvent, window, cx| {
                    let record = view.read(cx).record().clone();
                    match event {
                        InspectorEvent::OpenFileHistory(path) => {
                            shell.open_inspector(
                                record,
                                InspectMode::FileHistory { path: path.clone() },
                                window,
                                cx,
                            );
                        }
                        InspectorEvent::OpenVersion(version_source) => {
                            shell.open_inspector(
                                record,
                                InspectMode::Version {
                                    version_source: *version_source,
                                },
                                window,
                                cx,
                            );
                        }
                        InspectorEvent::OpenCompare {
                            base_source,
                            target_source,
                        } => {
                            shell.open_inspector(
                                record,
                                InspectMode::Compare {
                                    base_source: *base_source,
                                    target_source: *target_source,
                                },
                                window,
                                cx,
                            );
                        }
                    }
                },
            );
            self._inspector_sub = Some(sub);
            self.active_inspector = Some((repo_path.clone(), mode, view));
        }

        self.navigator.update(cx, |nav, cx| {
            nav.set_stack(
                vec![Route::Folders, Route::Repository(repo_path), route],
                cx,
            );
        });
        cx.notify();
    }

    fn width_of(&self, route: &Route, window_width: Pixels, cx: &App) -> Pixels {
        let key = route.column_key();
        let rem = fiber::prim::rem_size(cx);
        let default = px(route.column_width().0 * f32::from(rem));
        let width = self.column_widths.get(&key).copied().unwrap_or(default);
        let min = px(14.0 * f32::from(rem));
        let max = (window_width * 0.45).max(min);
        width.clamp(min, max)
    }

    fn set_column_width(&mut self, route: &Route, width: Option<Pixels>, cx: &mut Context<Self>) {
        let key = route.column_key();
        match width {
            Some(width) => {
                self.column_widths.insert(key, width);
            }
            None => {
                self.column_widths.remove(&key);
            }
        }
        cx.notify();
    }

    fn render_welcome(&self, page: &Page, cx: &mut Context<Self>) -> AnyElement {
        let scale = cx.scale();
        let colors = cx.colors();
        let count = self.repositories.read(cx).len();
        let add_cmd = repos::add_command(self.repositories.downgrade());

        let content = if count == 0 {
            Empty::new(Lucide::FolderGit2, "Welcome to Tresse")
                .body(
                    "Version and synchronize any folder across your devices with end-to-end \
                     encryption, inspect version diffs, and revert changes safely.",
                )
                .action(add_cmd)
                .into_any_element()
        } else {
            let feature_card = |icon: Lucide, color, title: &'static str, body: &'static str| {
                surface(Surface::Card, cx)
                    .flex_1()
                    .min_w(rems(12.))
                    .p(scale.space_l)
                    .gap(scale.space_s)
                    .child(Tile::new(icon, color).size(TileSize::Medium))
                    .child(Text::title(title))
                    .child(Text::small(body).muted())
            };

            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .p(scale.space_xl)
                .child(
                    column()
                        .max_w(rems(40.))
                        .w_full()
                        .gap(scale.space_xl)
                        .child(
                            column()
                                .items_center()
                                .gap(scale.space_s)
                                .child(
                                    Tile::new(Lucide::FolderGit2, colors.accent)
                                        .size(TileSize::Large),
                                )
                                .child(Text::title("Select a folder to open").center())
                                .child(
                                    Text::body(
                                        "Choose any folder on the left to sync, browse versions, \
                                         inspect file diffs, or revert changes.",
                                    )
                                    .muted()
                                    .center(),
                                ),
                        )
                        .child(
                            row()
                                .w_full()
                                .flex_wrap()
                                .gap(scale.space_m)
                                .child(feature_card(
                                    Lucide::Clock,
                                    colors.accent,
                                    "Version timeline",
                                    "Inspect every snapshot, browse file histories, and compare \
                                     any two versions.",
                                ))
                                .child(feature_card(
                                    Lucide::Undo2,
                                    colors.info,
                                    "Safe CRDT revert",
                                    "Preview diffs before reverting whole versions or individual \
                                     files without erasing history.",
                                )),
                        ),
                )
                .into_any_element()
        };

        Screen::new("welcome", "")
            .page(page)
            .header(false)
            .scrolls(false)
            .content(content)
            .into_any_element()
    }

    fn render_desktop_bar(&self, cx: &mut Context<Self>) -> ButtonGroup {
        let settings_cmd = Command::new("bar-settings", "Settings")
            .icon(Lucide::Settings)
            .action(OpenSettings);

        let add_cmd = Command::new("bar-add-folder", "Add folder")
            .icon(Lucide::Plus)
            .action(AddFolder);

        let Some((repo_path, repo_view)) = &self.active_repo else {
            return ButtonGroup::new("header-bar")
                .command(add_cmd)
                .icon(settings_cmd);
        };

        // Only show repo controls in the desktop rich header when a repo route is active.
        if self.navigator.read(cx).top().repo_path() != Some(repo_path.as_str()) {
            return ButtonGroup::new("header-bar")
                .command(add_cmd)
                .icon(settings_cmd);
        }

        let record = repo_view.read(cx).record().clone();
        let has_remote = repo_view.read(cx).remote().is_some();
        let running = self
            .engine
            .read(cx)
            .status(&record.path)
            .phase
            .is_running();
        let engine = self.engine.clone();
        let repo_weak = repo_view.downgrade();
        let repos_weak = self.repositories.downgrade();

        let sync_cmd = Command::new("hdr-sync", "Sync")
            .icon(Lucide::RefreshCw)
            .action(SyncActive)
            .disabled(running || !has_remote);

        let commit_cmd = Command::new("hdr-commit", "Commit snapshot")
            .icon(Lucide::GitCommitHorizontal)
            .action(CommitActive)
            .disabled(running);

        let apply_cmd = Command::new("hdr-apply", "Apply remote changes")
            .icon(Lucide::ArrowDownToLine)
            .disabled(running)
            .on_trigger({
                let engine = engine.clone();
                let record = record.clone();
                move |_, cx| sync_engine::apply_app(&engine, record.clone(), cx)
            });

        let gc_cmd = Command::new("hdr-gc", "Clean unused storage")
            .icon(Lucide::Sparkles)
            .disabled(running)
            .on_trigger({
                let engine = engine.clone();
                let record = record.clone();
                move |_, cx| sync_engine::gc_app(&engine, record.clone(), cx)
            });

        let split_menu = if has_remote {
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

        let connect_cmd = Command::new("hdr-connect", "Connection…")
            .icon(Lucide::Link2)
            .on_trigger(move |window, cx| {
                let changed = std::rc::Rc::new({
                    let repo_weak = repo_weak.clone();
                    let repos_weak = repos_weak.clone();
                    move |_: &mut Window, cx: &mut App| {
                        repos_weak
                            .update(cx, |r, cx| {
                                r.reload(cx);
                                cx.notify();
                            })
                            .ok();
                        repo_weak.update(cx, |v, cx| v.reload(cx)).ok();
                    }
                });
                connect::open(record.clone(), changed, window, cx);
            });

        let refresh_cmd = Command::new("hdr-refresh", "Refresh")
            .icon(Lucide::RotateCw)
            .action(RefreshActive);

        ButtonGroup::new("header-bar")
            .split(split_menu)
            .icon(connect_cmd)
            .icon(refresh_cmd)
            .icon(add_cmd)
            .icon(settings_cmd)
    }

    fn render_status_bar(&self, cx: &Context<Self>) -> (AnyElement, AnyElement) {
        let colors = cx.colors();
        let scale = cx.scale();
        let folder_count = self.repositories.read(cx).len();
        let active_ops = self.engine.read(cx).active_count();

        let left = if let Some((path, view)) = &self.active_repo
            && self.navigator.read(cx).top().repo_path() == Some(path.as_str())
        {
            let v = view.read(cx);
            let status = self.engine.read(cx).status(path);
            let vers = v.version_count();
            let files = v.file_count();
            let state_text = if status.phase.is_running() {
                status.phase.label().to_string()
            } else if let Some(summary) = status.summary() {
                summary.to_string()
            } else {
                format!(
                    "{vers} {} · {files} {}",
                    if vers == 1 { "version" } else { "versions" },
                    if files == 1 { "file" } else { "files" }
                )
            };
            row()
                .gap(scale.space_s)
                .child(
                    Icon::new(if status.phase.is_running() {
                        Lucide::RefreshCw
                    } else {
                        Lucide::FolderGit2
                    })
                    .xsmall()
                    .text_color(colors.accent),
                )
                .child(Text::small(format!("{} — {state_text}", v.record().name)).muted())
                .into_any_element()
        } else {
            let mut summary = if folder_count == 1 {
                "1 folder".to_string()
            } else {
                format!("{folder_count} folders")
            };
            if active_ops > 0 {
                summary.push_str(&format!(" · {active_ops} syncing"));
            }
            row()
                .gap(scale.space_s)
                .child(Icon::new(Lucide::Folder).xsmall().text_color(colors.muted))
                .child(Text::small(summary).muted())
                .into_any_element()
        };

        let right_text: SharedString = match self.navigator.read(cx).top() {
            Route::VersionDetail { .. } => "Inspecting version · Esc / Alt+Left to go back".into(),
            Route::Compare { .. } => "Comparing versions · Alt+Left to go back".into(),
            Route::FileHistory { path, .. } => format!("History: {path}").into(),
            Route::Repository(path) => path.clone().into(),
            Route::Folders | Route::Welcome => "Ctrl+N Add folder · Ctrl+, Settings".into(),
        };

        let right = Text::small(right_text).muted().truncate().into_any_element();
        (left, right)
    }

    fn header_headline(&self, cx: &Context<Self>) -> (SharedString, SharedString) {
        let count = self.repositories.read(cx).len();
        let top = self.navigator.read(cx).top();
        if let Some(repo_path) = top.repo_path()
            && let Some((active_path, view)) = &self.active_repo
            && active_path == repo_path
        {
            let v = view.read(cx);
            let subtitle = match v.remote() {
                Some(remote) => connect::describe(remote),
                None => format!(
                    "Local · {} {}",
                    v.version_count(),
                    if v.version_count() == 1 {
                        "version"
                    } else {
                        "versions"
                    }
                ),
            };
            return (v.record().name.clone().into(), subtitle.into());
        }
        let subtitle = if count == 1 {
            "1 folder".to_string()
        } else {
            format!("{count} folders")
        };
        ("Tresse".into(), subtitle.into())
    }
}

impl Render for Shell {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (title, subtitle) = self.header_headline(cx);
        let (status_left, status_right) = self.render_status_bar(cx);
        let header_bar = self.render_desktop_bar(cx);

        let frame = AppFrame::new("Tresse GUI")
            .headline(title, subtitle)
            .bar(header_bar)
            .status_bar(status_left, Some(status_right));

        let content = if !self.started {
            frame.into_any_element()
        } else {
            let repositories = self.repositories.clone();
            let active_repo = self.active_repo.clone();
            let active_inspector = self.active_inspector.clone();
            let shell_weak = cx.entity().downgrade();
            let top = self.navigator.read(cx).top().clone();

            let active_version = match &top {
                Route::VersionDetail { version_source, .. } => Some(*version_source),
                _ => None,
            };
            let active_file = match &top {
                Route::FileHistory { path, .. } => Some(path.clone()),
                _ => None,
            };

            let nav = Navigator::new("tresse-nav", &self.navigator, move |route, page, _, cx| {
                match route {
                    Route::Folders => {
                        let count = repositories.read(cx).len();
                        let subtitle = if count == 1 {
                            "1 folder".to_string()
                        } else {
                            format!("{count} folders")
                        };
                        let settings = Command::new("settings", "Settings…")
                            .icon(Lucide::Settings)
                            .overflow()
                            .on_trigger(|window, cx| crate::settings_dialog::open(window, cx));
                        Screen::new("folders", "Folders")
                            .subtitle(subtitle)
                            .page(&page)
                            .root(true)
                            .command(repos::add_command(repositories.downgrade()))
                            .command(settings)
                            .content(repositories.clone())
                            .into_any_element()
                    }
                    Route::Welcome => shell_weak
                        .upgrade()
                        .map(|shell| {
                            shell.update(cx, |shell, cx| shell.render_welcome(&page, cx))
                        })
                        .unwrap_or_else(|| div().into_any_element()),
                    Route::Repository(path) => {
                        if let Some((active_path, view)) = &active_repo
                            && active_path == path
                        {
                            view.update(cx, |view, cx| {
                                view.render_in_page(
                                    &page,
                                    active_version,
                                    active_file.as_deref(),
                                    cx,
                                )
                                .into_any_element()
                            })
                        } else {
                            Screen::new("repo-missing", "Folder")
                                .page(&page)
                                .content(Empty::new(Lucide::FolderOpen, "Select a folder"))
                                .into_any_element()
                        }
                    }
                    Route::VersionDetail { .. }
                    | Route::Compare { .. }
                    | Route::FileHistory { .. } => {
                        if let Some((_, _, inspector)) = &active_inspector {
                            inspector.update(cx, |inspector, cx| {
                                inspector.render_in_page(&page, cx).into_any_element()
                            })
                        } else {
                            Screen::new("inspector-empty", "Inspector")
                                .page(&page)
                                .content(Empty::new(Lucide::FileDiff, "Nothing selected"))
                                .into_any_element()
                        }
                    }
                }
            })
            .resizable(
                {
                    let shell = cx.entity().downgrade();
                    move |route, window_width, cx| {
                        shell
                            .upgrade()
                            .map(|s| s.read(cx).width_of(route, window_width, cx))
                            .unwrap_or_else(|| px(280.))
                    }
                },
                {
                    let shell = cx.entity().downgrade();
                    move |route, width, cx| {
                        let route = route.clone();
                        shell
                            .update(cx, |s, cx| s.set_column_width(&route, width, cx))
                            .ok();
                    }
                },
            );

            frame.child(nav).into_any_element()
        };

        column()
            .size_full()
            .key_context(CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(|_, _: &OpenSettings, window, cx| {
                crate::settings_dialog::open(window, cx)
            }))
            .on_action(cx.listener(|shell, _: &AddFolder, window, cx| {
                let repositories = shell.repositories.clone();
                repositories.update(cx, |repositories, cx| repositories.add(window, cx));
            }))
            .on_action(cx.listener(|shell, _: &SyncActive, _, cx| {
                if let Some((_, view)) = &shell.active_repo {
                    let record = view.read(cx).record().clone();
                    let has_remote = view.read(cx).remote().is_some();
                    if has_remote {
                        sync_engine::sync_app(&shell.engine, record, cx);
                    }
                }
            }))
            .on_action(cx.listener(|shell, _: &CommitActive, _, cx| {
                if let Some((_, view)) = &shell.active_repo {
                    let record = view.read(cx).record().clone();
                    sync_engine::commit_app(&shell.engine, record, cx);
                }
            }))
            .on_action(cx.listener(|shell, _: &RefreshActive, _, cx| {
                shell.repositories.update(cx, |repos, cx| {
                    repos.reload(cx);
                    cx.notify();
                });
                if let Some((_, view)) = &shell.active_repo {
                    view.update(cx, |view, cx| view.reload(cx));
                }
                if let Some((_, _, inspector)) = &shell.active_inspector {
                    inspector.update(cx, |inspector, cx| inspector.load(cx));
                }
            }))
            .on_action(cx.listener(|shell, _: &GoBack, _, cx| {
                shell.navigator.update(cx, |nav, cx| {
                    nav.back(cx);
                });
            }))
            .child(content)
    }
}
