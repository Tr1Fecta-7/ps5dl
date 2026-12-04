// No console window next to the app on Windows.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod app_icon;
mod assets;
mod settings;
mod theme;

use gpui_kit::component::TitleBar;
use gpui_kit::*;

/// The payload sent to the PS5's ELF loader, built from `src/ps5dl.c`.
pub const PAYLOAD: &[u8] = include_bytes!("../../../ps5dl.elf");

fn main() {
    gpui_kit::application()
        .with_assets(assets::AppAssets)
        .run(|cx: &mut App| {
            gpui_kit::init(cx);
            theme::init(cx);
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();

            let bounds = Bounds::centered(None, size(px(920.), px(780.)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(640.), px(520.))),
                app_id: Some("ps5dl".into()),
                #[cfg(target_os = "linux")]
                icon: app_icon::window_icon(app_icon::is_dark(cx.window_appearance())),
                ..TitleBar::window_options()
            };
            gpui_kit::open_window(options, cx, |window, cx| {
                theme::sync(window, cx);
                app_icon::apply(theme::is_dark(cx));
                window.set_window_title("ps5dl");
                cx.new(|cx| app::Ps5dlApp::new(window, cx))
            })
            .expect("couldn't open the window");
            cx.activate(true);
        });
}
