//! The window, and what is in it at each stage of a launch.
//!
//! [`Shell`] is the one view the window holds. It drives a Material 3
//! Expressive multi-pane [`fiber::Navigator`] inside a [`fiber::AppFrame`]:
//! - On desktop (`Medium`/`Expanded`), the folders list, the open repository
//!   workspace (Overview / Versions / Files), and the version/diff/file-history
//!   inspector stand side by side as rounded `surface` panes over `surface_low`,
//!   crowned by a rich 64 px desktop header with a tonal [`fiber::ButtonGroup`]
//!   and a bottom status bar.
//! - On a compact window or phone (`Touch`), the same routes stack with
//!   Material transitions, predictive back, swipe-back, and FABs.

mod actions;
mod open_window;
mod shell_view;
mod window_size;

pub use actions::*;
pub use open_window::open_window;
pub use shell_view::{Shell, Stage};

use gpui_kit::{AnyWindowHandle, App, Entity, Global, KeyBinding};

/// What outlives any one view: the window, once there is one.
#[derive(Default)]
pub struct Session {
    pub window: Option<(AnyWindowHandle, Entity<Shell>)>,
}

impl Global for Session {}

/// Sets up the shortcuts and what happens when the window goes away.
pub fn init(cx: &mut App) {
    cx.set_global(Session::default());

    // Anything reachable only by pointer is reachable only slowly.
    cx.bind_keys([
        KeyBinding::new("ctrl-q", Quit, None),
        KeyBinding::new("ctrl-n", AddFolder, Some(CONTEXT)),
        KeyBinding::new("ctrl-,", OpenSettings, Some(CONTEXT)),
        KeyBinding::new("ctrl-r", RefreshActive, Some(CONTEXT)),
        KeyBinding::new("ctrl-shift-s", SyncActive, Some(CONTEXT)),
        KeyBinding::new("ctrl-shift-c", CommitActive, Some(CONTEXT)),
        KeyBinding::new("alt-left", GoBack, Some(CONTEXT)),
    ]);
    cx.on_action(|_: &Quit, cx| cx.quit());

    // One window is the whole application: nothing runs behind it.
    cx.on_window_closed(|cx, _| {
        let ours = cx
            .try_global::<Session>()
            .and_then(|session| session.window.as_ref().map(|(handle, _)| *handle));
        if ours.is_none_or(|handle| !cx.windows().contains(&handle)) {
            cx.quit();
        }
    })
    .detach();
}

/// The shell of the window, when there is one.
pub fn current(cx: &App) -> Option<Entity<Shell>> {
    cx.try_global::<Session>()
        .and_then(|session| session.window.as_ref().map(|(_, shell)| shell.clone()))
}
