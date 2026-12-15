mod activity;
mod api;
mod generate;
mod host;
mod manifest;
mod models;
mod sanitize;
mod settings;
mod ui;

#[cfg(not(feature = "native"))]
mod guest;
#[cfg(feature = "native")]
mod native;
#[cfg(feature = "native")]
pub use native::ThreadTitlesNativePlugin;
#[cfg(test)]
mod tests;
