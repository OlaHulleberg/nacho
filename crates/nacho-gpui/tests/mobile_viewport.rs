#![cfg(feature = "mobile")]

#[path = "viewport/mobile.rs"]
mod mobile;

use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext, px, size};
use gpui_component::{Root, input::TextareaState};
use nacho_contracts::{services, ui::UiActionReq};
use nacho_gpui::NachoApp;
use nacho_host_local::{boot_cloud_kernel, client::UiTransport};
use nacho_kernel::Payload;
use serde_json::json;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::runtime::Runtime;

#[path = "viewport/shared.rs"]
mod shared;
use shared::*;

async fn plugins() -> UiTransport {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!("nacho-viewport-{}-{id}", std::process::id()));
    let db = root.join("nacho.sqlite");
    let files = root.join("files");
    let cache = root.join("wasm-cache");
    std::fs::create_dir_all(&files).unwrap();
    std::fs::create_dir_all(&cache).unwrap();
    let (kernel, _rpc) = boot_cloud_kernel(&db, &files, &cache).await.unwrap();
    seed(kernel).await
}
