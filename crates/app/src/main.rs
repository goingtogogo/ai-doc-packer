//! The desktop app (spec §6): the indexed file tree, the agent chat to its right when it is
//! open, and a status bar with model, fallback use, cost and latency.

// GPUI's derive macros write `gpui::…` paths; the Kit asks apps to alias it so they resolve.
extern crate gpui_kit as gpui;

mod agent_panel;
mod app_window;
mod apply_flow;
mod assets;
mod backend;
mod chat;
mod classify_step;
mod consent;
mod dock_icon;
mod file_kind;
mod file_list;
mod finder;
mod folders;
mod follow;
mod footer;
mod indexer;
mod key_field;
mod keymap;
mod library;
mod local_model;
mod meter;
mod pipeline;
mod plan_card;
mod preview;
mod quit_event;
mod rows;
mod selection;
mod settings;
mod settings_view;
mod theme;
mod tree;
mod ui;
mod user_actions;
mod watch;
mod workspace;

use std::time::Instant;

use gpui_kit::component::TitleBar;
use gpui_kit::{App, AppContext as _, TaskExt as _};

use objc2_app_kit::NSWorkspace;

use library::Library;
use workspace::Workspace;

/// The name the menu bar and Settings show. The data folder is `doc_packer_core::app_dir::APP_DIR_NAME`.
pub const APP_NAME: &str = "doc packer";

fn main() {
    let started = Instant::now();

    gpui_kit::application()
        .with_assets(assets::AppAssets)
        .run(move |cx: &mut App| {
            // Must run before any gpui-component element is used.
            gpui_kit::init(cx);
            theme::apply(cx);
            dock_icon::set();
            // GPUI has the switch, but doesn't read the macOS setting itself.
            cx.set_reduce_motion(
                NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion(),
            );
            keymap::bind_keys(cx);
            cx.on_action(|_: &keymap::Quit, cx| cx.quit());
            quit_event::listen(cx);
            cx.set_menus(keymap::menus());

            // macOS keeps an app alive with no windows; for a one-window app, quit instead.
            cx.on_window_closed(|cx, _| cx.quit()).detach();

            // The app draws its own title bar, so search and packs share a row with the traffic lights.
            gpui_kit::open_window(window_options(cx), cx, move |window, cx| {
                let library = cx.new(|cx| Library::new(settings::app_dir(), cx));
                cx.new(|cx| Workspace::new(started, library, window, cx))
            })
            .detach_and_log_err(cx);
        });
}

/// gpui-kit's title bar options, with the traffic lights centred in our taller top bar,
/// and the window opening centred at the tokens' size.
fn window_options(cx: &App) -> gpui_kit::WindowOptions {
    let mut options = TitleBar::window_options();
    let layout = &theme::tokens().layout;
    let size = gpui_kit::size(
        gpui_kit::px(layout.window_width),
        gpui_kit::px(layout.window_height),
    );
    options.window_bounds = Some(gpui_kit::WindowBounds::Windowed(
        gpui_kit::Bounds::centered(None, size, cx),
    ));
    if let Some(titlebar) = options.titlebar.as_mut() {
        // macOS's traffic lights are about 16 px tall.
        let top = (theme::tokens().layout.top_bar_height - 16.0) / 2.0;
        titlebar.traffic_light_position =
            Some(gpui_kit::point(gpui_kit::px(9.0), gpui_kit::px(top)));
    }
    options
}
