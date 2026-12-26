mod api;
mod host;
mod manifest;
mod math;
mod render;
mod shortcuts;
mod store;
mod updates;

#[cfg(not(feature = "native"))]
mod guest;

#[cfg(feature = "native")]
mod native;

#[cfg(feature = "native")]
pub use native::UsageNativePlugin;

#[cfg(test)]
mod limits_tests;
#[cfg(test)]
mod tests;
