mod app;
mod assets;
mod atlas;
mod backend;
#[cfg(feature = "desktop")]
mod client;
mod keybindings;
mod layers;
mod lightbox;
mod media;
#[cfg(feature = "desktop")]
mod microphone;
mod remote_image;
mod render_anim;
mod render_canvas;
mod render_chat_list;
mod render_composer;
mod render_content;
mod render_controls;
mod render_dnd;
mod render_hover_card;
mod render_layout;
mod render_timestamp;
mod suggest;
mod theme;
mod titlebar;
mod trackpad;
#[cfg(feature = "host")]
mod transport;
#[cfg(feature = "host")]
pub use transport::{UiTransport, recovery_notice};
mod ui_renderer;
#[cfg(feature = "desktop")]
mod voice;

#[cfg(feature = "desktop")]
mod desktop;
#[cfg(not(feature = "desktop"))]
#[path = "voice/disabled.rs"]
mod voice;

pub use app::{BRAND_LOGO, NachoApp, ui_viewport_for_window};
pub use assets::NachoAssets;
pub use backend::{RefreshError, SavedFile, UiBackend, UiFuture};
#[cfg(feature = "desktop")]
pub use desktop::run;
