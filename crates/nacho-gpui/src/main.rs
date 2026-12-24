mod app;
mod assets;
mod atlas;
mod client;
mod keybindings;
mod lightbox;
mod media;
mod microphone;
mod remote_image;
mod render_anim;
mod render_canvas;
mod render_chat_list;
mod render_composer;
mod render_content;
mod render_controls;
mod render_dnd;
mod render_layout;
mod render_timestamp;
mod suggest;
mod theme;
mod titlebar;
mod trackpad;
mod transport;
mod ui_renderer;
mod voice;

use std::sync::Arc;

use gpui::{
    App, AppContext as _, Bounds, TitlebarOptions, WindowBounds, WindowDecorations, WindowOptions,
    point, px, size,
};
use gpui_component::Root;

use crate::app::NachoApp;
use crate::theme::{NachoThemeMode, apply_gpui_theme};
use crate::transport::parse_launch_args;

fn restore_appimage_cwd() {
    let in_appimage = std::env::var_os("APPIMAGE").is_some_and(|v| !v.is_empty())
        || std::env::var_os("APPDIR").is_some_and(|v| !v.is_empty());
    if !in_appimage {
        return;
    }
    let appdir = std::env::var_os("APPDIR")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from);
    if let Some(owd) = std::env::var_os("OWD")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        && owd.is_dir()
        && appdir.as_deref().is_none_or(|dir| !owd.starts_with(dir))
    {
        let _ = std::env::set_current_dir(&owd);
    }
}

fn main() {
    restore_appimage_cwd();
    nacho_host_local::init_tracing_default();
    let launch_mode = parse_launch_args(std::env::args().skip(1));
    let Ok(runtime) = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    else {
        eprintln!("failed to initialize tokio runtime");
        return;
    };
    let runtime = Arc::new(runtime);

    gpui_platform::application()
        .with_assets(assets::NachoAssets)
        .run(move |cx: &mut App| {
            #[cfg(target_os = "linux")]
            theme::emoji::install(cx.text_system());
            gpui_component::init(cx);
            if std::env::var("NACHO_REDUCE_MOTION")
                .is_ok_and(|v| matches!(v.as_str(), "1" | "true"))
            {
                cx.set_reduce_motion(true);
            }
            apply_gpui_theme(NachoThemeMode::Dark, cx);

            let bounds = Bounds::centered(None, size(px(1360.), px(860.)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_decorations: Some(WindowDecorations::Client),
                titlebar: Some(TitlebarOptions {
                    title: Some("Nacho".into()),
                    appears_transparent: true,
                    traffic_light_position: Some(point(px(12.), px(17.))),
                }),
                app_id: Some("nacho".to_owned()),
                ..Default::default()
            };

            let rt = Arc::clone(&runtime);
            let mode = launch_mode.clone();
            let open = cx.open_window(options, move |window, cx| {
                let view = cx.new(|cx| NachoApp::new(Arc::clone(&rt), mode, window, cx));
                cx.new(|cx| Root::new(view, window, cx))
            });
            cx.spawn(async move |cx| match open.await {
                Ok(_) => cx.update(|cx| {
                    cx.activate(true);
                }),
                Err(err) => {
                    eprintln!("failed to open Nacho window: {err}");
                    cx.update(|cx| cx.quit());
                }
            })
            .detach();
        });
}
