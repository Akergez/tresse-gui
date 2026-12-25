//! Painted diff viewer built strictly from `fiber` primitives (`Surface::Well`,
//! `Text::mono`, `scroll_x`, and `cx.colors()` semantic tones).
//!
//! Tresse's history domain emits flat `DiffSegment`s (`Context`, `Added`,
//! `Removed`). This module splits them into visual lines while preserving
//! inline highlights, computes line counters, and paints each line with crisp
//! Material 3 Expressive washes so additions and deletions read at a glance in
//! both light and dark schemes.

use fiber::prim::{Surface, column, row, scroll_x, surface};
use fiber::{ActiveColors as _, ActivePalette as _, ActiveScale as _, Icon, Pill, Sizable as _, Text};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, ElementId, FontWeight, SharedString, div, rems};
use tresse_client::{DiffSegment, FileDiffView, Highlight, PathStatus};

use crate::ui::{Lucide, status_color, status_icon, status_label};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LineKind {
    Context,
    Added,
    Removed,
    Mixed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DiffLine {
    kind: LineKind,
    spans: Vec<(Highlight, String)>,
}

/// Breaks flat `DiffSegment`s into visual lines while keeping inline highlight
/// runs intact when a single line mixes removed and added text (e.g. a
/// rewritten AST leaf).
fn build_lines(segments: &[DiffSegment]) -> Vec<DiffLine> {
    let mut lines: Vec<Vec<(Highlight, String)>> = vec![Vec::new()];
    for segment in segments {
        let mut rest = segment.text.as_str();
        while let Some(pos) = rest.find('\n') {
            let chunk = &rest[..pos];
            if !chunk.is_empty() {
                push_span(lines.last_mut().unwrap(), segment.highlight, chunk);
            }
            lines.push(Vec::new());
            rest = &rest[pos + 1..];
        }
        if !rest.is_empty() {
            push_span(lines.last_mut().unwrap(), segment.highlight, rest);
        }
    }
    // Drop a trailing empty line caused by a final newline, unless the entire
    // diff had nothing else.
    if lines.len() > 1 && lines.last().is_some_and(Vec::is_empty) {
        lines.pop();
    }

    lines
        .into_iter()
        .map(|spans| {
            let has_added = spans.iter().any(|(h, _)| *h == Highlight::Added);
            let has_removed = spans.iter().any(|(h, _)| *h == Highlight::Removed);
            let has_context = spans.iter().any(|(h, _)| *h == Highlight::Context);
            let kind = match (has_added, has_removed, has_context) {
                (true, false, false) => LineKind::Added,
                (false, true, false) => LineKind::Removed,
                (false, false, _) => LineKind::Context,
                _ => LineKind::Mixed,
            };
            DiffLine { kind, spans }
        })
        .collect()
}

fn push_span(spans: &mut Vec<(Highlight, String)>, highlight: Highlight, text: &str) {
    if let Some((last_h, last_text)) = spans.last_mut()
        && *last_h == highlight
    {
        last_text.push_str(text);
        return;
    }
    spans.push((highlight, text.to_string()));
}

/// Renders a `FileDiffView` with a Material 3 Expressive header strip and
/// painted code well.
pub fn render_diff(
    id: impl Into<ElementId>,
    path: &str,
    diff: &FileDiffView,
    cx: &App,
) -> AnyElement {
    let id = id.into();
    let colors = cx.colors();
    let palette = cx.palette();
    let scale = cx.scale();

    match diff {
        FileDiffView::Untouched => surface(Surface::Outlined, cx)
            .w_full()
            .p(scale.space_l)
            .gap(scale.space_s)
            .child(
                row()
                    .gap(scale.space_s)
                    .child(
                        Icon::new(Lucide::Check)
                            .small()
                            .text_color(colors.muted),
                    )
                    .child(Text::title(path.to_string()).truncate().grow()),
            )
            .child(Text::small("No differences in this file between the compared versions.").muted())
            .into_any_element(),

        FileDiffView::Blob { status } => {
            let color = status_color(*status, cx);
            surface(Surface::Card, cx)
                .w_full()
                .p(scale.space_l)
                .gap(scale.space_s)
                .child(
                    row()
                        .gap(scale.space_s)
                        .child(
                            Icon::new(Lucide::FileArchive)
                                .small()
                                .text_color(color),
                        )
                        .child(Text::title(path.to_string()).truncate().grow())
                        .child(
                            Pill::new(status_label(*status), color)
                                .icon(status_icon(*status)),
                        ),
                )
                .child(
                    Text::small(match status {
                        PathStatus::Added => "Binary or native file added in this version.",
                        PathStatus::Modified => "Binary or native file modified in this version.",
                        PathStatus::Deleted => "Binary or native file removed in this version.",
                    })
                    .muted(),
                )
                .into_any_element()
        }

        FileDiffView::Painted { status, segments } => {
            let lines = build_lines(segments);
            let added_count = lines
                .iter()
                .filter(|line| matches!(line.kind, LineKind::Added | LineKind::Mixed))
                .count();
            let removed_count = lines
                .iter()
                .filter(|line| matches!(line.kind, LineKind::Removed | LineKind::Mixed))
                .count();
            let status_col = status_color(*status, cx);

            let header = row()
                .w_full()
                .px(scale.space_m)
                .py(scale.space_s)
                .gap(scale.space_s)
                .bg(palette.surface_container)
                .rounded_t(scale.radius_container)
                .child(
                    Icon::new(status_icon(*status))
                        .small()
                        .text_color(status_col),
                )
                .child(Text::mono(path.to_string()).strong().truncate().grow())
                .child(Pill::new(status_label(*status), status_col))
                .when(added_count > 0, |r| {
                    r.child(Pill::new(format!("+{added_count}"), colors.success))
                })
                .when(removed_count > 0, |r| {
                    r.child(Pill::new(format!("-{removed_count}"), colors.danger))
                });

            let rendered_lines = column().min_w_full().py(scale.space_xs).children(
                lines.into_iter().enumerate().map(|(index, line)| {
                    let (row_bg, gutter_char, gutter_color) = match line.kind {
                        LineKind::Added => (Some(colors.success.opacity(0.13)), "+", colors.success),
                        LineKind::Removed => (Some(colors.danger.opacity(0.13)), "-", colors.danger),
                        LineKind::Mixed => (Some(colors.info.opacity(0.08)), "~", colors.info),
                        LineKind::Context => (None, " ", colors.muted),
                    };

                    let line_content = if line.spans.is_empty() {
                        div().child(" ").into_any_element()
                    } else {
                        row()
                            .items_baseline()
                            .children(line.spans.into_iter().map(|(highlight, text)| {
                                let (bg, fg) = match highlight {
                                    Highlight::Context => (None, colors.text),
                                    Highlight::Added => (
                                        (line.kind == LineKind::Mixed)
                                            .then(|| colors.success.opacity(0.24)),
                                        colors.success,
                                    ),
                                    Highlight::Removed => (
                                        (line.kind == LineKind::Mixed)
                                            .then(|| colors.danger.opacity(0.24)),
                                        colors.danger,
                                    ),
                                };
                                div()
                                    .flex_none()
                                    .font_family(colors.mono_font.clone())
                                    .text_size(scale.small)
                                    .text_color(fg)
                                    .when_some(bg, |span, bg| {
                                        span.bg(bg).rounded(rems(0.1875)).px(rems(0.125))
                                    })
                                    .child(SharedString::from(text))
                            }))
                            .into_any_element()
                    };

                    row()
                        .min_w_full()
                        .px(scale.space_s)
                        .py(rems(0.0625))
                        .gap(scale.space_s)
                        .when_some(row_bg, |r, bg| r.bg(bg))
                        .child(
                            div()
                                .flex_none()
                                .w(rems(2.25))
                                .text_right()
                                .font_family(colors.mono_font.clone())
                                .text_size(scale.small)
                                .text_color(colors.muted.opacity(0.7))
                                .child(format!("{}", index + 1)),
                        )
                        .child(
                            div()
                                .flex_none()
                                .w(rems(0.875))
                                .text_center()
                                .font_family(colors.mono_font.clone())
                                .text_size(scale.small)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(gutter_color)
                                .child(gutter_char),
                        )
                        .child(line_content)
                }),
            );

            let body = surface(Surface::Well, cx)
                .w_full()
                .rounded_t(rems(0.))
                .rounded_b(scale.radius_container)
                .overflow_hidden()
                .child(scroll_x((id, "diff-x"), cx, rendered_lines));

            column()
                .w_full()
                .rounded(scale.radius_container)
                .overflow_hidden()
                .child(header)
                .child(body)
                .into_any_element()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_segments_into_lines_with_mixed_rewrites() {
        let segments = vec![
            DiffSegment {
                highlight: Highlight::Context,
                text: "alpha\n".into(),
            },
            DiffSegment {
                highlight: Highlight::Removed,
                text: "old".into(),
            },
            DiffSegment {
                highlight: Highlight::Added,
                text: "new".into(),
            },
            DiffSegment {
                highlight: Highlight::Context,
                text: " line\n".into(),
            },
            DiffSegment {
                highlight: Highlight::Added,
                text: "added\n".into(),
            },
        ];
        let lines = build_lines(&segments);
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0].kind, LineKind::Context);
        assert_eq!(lines[1].kind, LineKind::Mixed);
        assert_eq!(lines[1].spans.len(), 3);
        assert_eq!(lines[2].kind, LineKind::Added);
    }
}
