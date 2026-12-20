#[cfg(not(feature = "native"))]
mod guest;
mod host;
mod manifest;
#[cfg(feature = "native")]
mod native;

mod api;
mod search;
#[cfg(all(test, feature = "native"))]
mod tests;

#[cfg(feature = "native")]
pub use native::WebSearchTavilyNativePlugin;
