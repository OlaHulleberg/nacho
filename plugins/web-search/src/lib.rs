#[cfg(not(feature = "native"))]
mod guest;
mod host;
mod manifest;
#[cfg(feature = "native")]
mod native;

mod api;
mod providers;
mod tool;

#[cfg(feature = "native")]
pub use native::WebSearchNativePlugin;
