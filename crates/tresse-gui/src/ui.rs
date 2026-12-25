//! Small Material 3 Expressive building blocks shared across screens,
//! constructed strictly from `fiber` intents and primitives.

use fiber::prim::{Surface, column, row, surface};
use fiber::{ActiveColors as _, ActivePalette as _, ActiveScale as _, Pill, Text, Tile, TileSize};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, FontWeight, Hsla, SharedString, div, rems};
use tresse_client::{PathChange, PathKind, PathStatus};

/// The whole Lucide catalogue, for icons the system's set does not name.
pub use fiber::Lucide;

/// Semantic colour for a file change status (`Added`, `Modified`, `Deleted`).
pub fn status_color(status: PathStatus, cx: &App) -> Hsla {
    let colors = cx.colors();
    match status {
        PathStatus::Added => colors.success,
        PathStatus::Modified => colors.info,
        PathStatus::Deleted => colors.danger,
    }
}

/// Human-readable label for a file change status.
pub fn status_label(status: PathStatus) -> &'static str {
    match status {
        PathStatus::Added => "Added",
        PathStatus::Modified => "Modified",
        PathStatus::Deleted => "Deleted",
    }
}

/// Icon representing a file change status.
pub fn status_icon(status: PathStatus) -> Lucide {
    match status {
        PathStatus::Added => Lucide::FilePlus,
        PathStatus::Modified => Lucide::FilePen,
        PathStatus::Deleted => Lucide::FileMinus,
    }
}

/// Icon representing a tracked path's storage kind.
pub fn kind_icon(kind: PathKind) -> Lucide {
    match kind {
        PathKind::File => Lucide::FileText,
        PathKind::Blob => Lucide::FileArchive,
        PathKind::Rdx => Lucide::Database,
        PathKind::Dir => Lucide::Folder,
    }
}

/// Human-readable label for a path's storage kind.
pub fn kind_label(kind: PathKind) -> &'static str {
    match kind {
        PathKind::File => "Text",
        PathKind::Blob => "Binary",
        PathKind::Rdx => "RDX",
        PathKind::Dir => "Folder",
    }
}

/// Pill badges summarizing `+added`, `~modified`, `-deleted` counts of a version.
pub fn change_count_pills(
    added: usize,
    modified: usize,
    deleted: usize,
    cx: &App,
) -> Vec<Pill> {
    let colors = cx.colors();
    let mut pills = Vec::new();
    if added > 0 {
        pills.push(Pill::new(format!("+{added}"), colors.success));
    }
    if modified > 0 {
        pills.push(Pill::new(format!("~{modified}"), colors.info));
    }
    if deleted > 0 {
        pills.push(Pill::new(format!("-{deleted}"), colors.danger));
    }
    pills
}

/// One-line summary of the paths touched in a version (e.g. `notes.md, readme.md +2 more`).
pub fn summarize_paths(changes: &[PathChange]) -> String {
    if changes.is_empty() {
        return "No path changes".to_string();
    }
    let preview: Vec<&str> = changes.iter().take(2).map(|c| c.path.as_str()).collect();
    if changes.len() > 2 {
        format!("{} +{} more", preview.join(", "), changes.len() - 2)
    } else {
        preview.join(", ")
    }
}

/// An expressive M3 metric tile card (`Surface::Card`) for repository statistics.
pub fn metric_card(
    icon: Lucide,
    color: Hsla,
    label: impl Into<SharedString>,
    value: impl Into<SharedString>,
    detail: Option<SharedString>,
    cx: &App,
) -> AnyElement {
    let scale = cx.scale();
    let palette = cx.palette();
    surface(Surface::Card, cx)
        .flex_1()
        .min_w(rems(9.5))
        .p(scale.space_l)
        .gap(scale.space_s)
        .child(
            row()
                .gap(scale.space_s)
                .child(Tile::new(icon, color).size(TileSize::Medium))
                .child(
                    column()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .text_size(scale.title)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.on_surface)
                                .truncate()
                                .child(value.into()),
                        )
                        .child(Text::small(label).muted().truncate()),
                ),
        )
        .children(detail.map(|detail| Text::small(detail).muted().truncate()))
        .into_any_element()
}

/// A tonal M3 Expressive card with a title, optional subtitle, and body content.
pub fn card_section(
    title: impl Into<SharedString>,
    subtitle: Option<SharedString>,
    body: impl IntoElement,
    cx: &App,
) -> AnyElement {
    let scale = cx.scale();
    surface(Surface::Card, cx)
        .w_full()
        .p(scale.space_l)
        .gap(scale.space_m)
        .child(
            column()
                .gap(scale.space_xs)
                .child(Text::title(title))
                .children(subtitle.map(|sub| Text::small(sub).muted())),
        )
        .child(body)
        .into_any_element()
}
