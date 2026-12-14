//! The desktop app (spec §6): the indexed file tree on the left, the agent chat on the
//! right, and a status bar with model, fallback use, cost and latency.

// GPUI's derive macros write `gpui::…` paths; the Kit asks apps to alias it so they resolve.
extern crate gpui_kit as gpui;

mod agent_panel;
mod apply_flow;
mod assets;
mod backend;
mod chat;
mod classify_step;
mod consent;
mod file_kind;
mod file_list;
mod finder;
mod folders;
mod indexer;
mod keymap;
mod library;
mod meter;
mod pipeline;
mod plan_card;
mod quick_look;
mod rows;
mod selection;
mod settings;
mod settings_view;
mod theme;
mod tree;
mod ui;
mod user_actions;
mod workspace;

use std::time::Instant;

use gpui_kit::component::TitleBar;
use gpui_kit::{App, AppContext as _, TaskExt as _};

use workspace::Workspace;

fn main() {
    let started = Instant::now();

    gpui_kit::application()
        .with_assets(assets::AppAssets)
        .run(move |cx: &mut App| {
            // Must run before any gpui-component element is used.
            gpui_kit::init(cx);
            theme::apply(cx);
            keymap::bind_keys(cx);
            cx.on_action(|_: &keymap::Quit, cx| cx.quit());
            cx.set_menus(keymap::menus());

            // macOS keeps an app alive with no windows; for a one-window app, quit instead.
            cx.on_window_closed(|cx, _| cx.quit()).detach();

            // The app draws its own title bar, so search and packs share a row with the traffic lights.
            gpui_kit::open_window(window_options(), cx, move |window, cx| {
                cx.new(|cx| Workspace::new(started, window, cx))
            })
            .detach_and_log_err(cx);
        });
}

/// gpui-kit's title bar options, with the traffic lights centred in our taller top bar.
fn window_options() -> gpui_kit::WindowOptions {
    let mut options = TitleBar::window_options();
    if let Some(titlebar) = options.titlebar.as_mut() {
        // macOS's traffic lights are about 16 px tall.
        let top = (theme::tokens().layout.top_bar_height - 16.0) / 2.0;
        titlebar.traffic_light_position =
            Some(gpui_kit::point(gpui_kit::px(9.0), gpui_kit::px(top)));
    }
    options
}
