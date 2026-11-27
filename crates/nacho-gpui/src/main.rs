mod app;
mod client;
mod inspector;
mod sidebar;
mod state;
mod theme;
mod timeline;
mod ui_renderer;

use std::sync::Arc;

use gpui::{
    App, AppContext as _, Bounds, TitlebarOptions, WindowBounds, WindowOptions, px, size,
};
use gpui_component::Root;

use crate::app::NachoApp;
use crate::theme::{NachoThemeMode, apply_gpui_theme};

fn main() {
    let Ok(runtime) = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    else {
        eprintln!("failed to initialize tokio runtime");
        return;
    };
    let runtime = Arc::new(runtime);

    gpui_platform::application()
        .with_assets(gpui_kit_assets::Assets)
        .run(move |cx: &mut App| {
            gpui_component::init(cx);
            apply_gpui_theme(NachoThemeMode::Dark, cx);

            let bounds = Bounds::centered(None, size(px(1360.), px(860.)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("Nacho".into()),
                    ..Default::default()
                }),
                app_id: Some("nacho".to_owned()),
                ..Default::default()
            };

            let rt = Arc::clone(&runtime);
            if let Err(err) = cx.open_window(options, move |window, cx| {
                let view = cx.new(|cx| NachoApp::new(Arc::clone(&rt), window, cx));
                cx.new(|cx| Root::new(view, window, cx))
            }) {
                eprintln!("failed to open Nacho window: {err}");
                cx.quit();
                return;
            }
            cx.activate(true);
        });
}
