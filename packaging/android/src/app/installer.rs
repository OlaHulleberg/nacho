use crate::updater::Installed;
use gpui_mobile::android::jni as bridge;
use jni::{
    EnvUnowned, jni_sig, jni_str,
    objects::{JClass, JString},
};
use std::sync::LazyLock;
use tokio::sync::watch;

static RESULT: LazyLock<watch::Sender<String>> = LazyLock::new(|| watch::channel(String::new()).0);

#[unsafe(export_name = "Java_app_getnacho_android_ApkInstaller_finished")]
extern "system" fn finished(_: EnvUnowned, _: JClass, error: JString) {
    RESULT.send_replace(error.to_string());
}

pub(super) fn installed() -> Option<Installed> {
    let raw = bridge::with_env(|env| {
        let activity = bridge::activity(env)?;
        env.call_method(
            &activity,
            jni_str!("installedApp"),
            jni_sig!("()Ljava/lang/String;"),
            &[],
        )
        .and_then(|value| value.l())
        .map(|value| bridge::get_string(env, &value))
        .map_err(|e| {
            env.exception_clear();
            e.to_string()
        })
    })
    .ok()?;
    let local: Installed = serde_json::from_str(&raw).ok()?;
    local.cleanup();
    Some(local)
}

pub(super) fn allowed() -> Result<bool, String> {
    bridge::with_env(|env| {
        let activity = bridge::activity(env)?;
        env.call_method(&activity, jni_str!("allowInstall"), jni_sig!("()Z"), &[])
            .and_then(|value| value.z())
            .map_err(|e| {
                env.exception_clear();
                e.to_string()
            })
    })
}

pub(super) async fn allowed_async() -> Result<bool, String> {
    tokio::task::spawn_blocking(allowed)
        .await
        .map_err(|e| e.to_string())?
}

fn start_install() -> Result<(), String> {
    bridge::with_env(|env| {
        let activity = bridge::activity(env)?;
        env.call_method(&activity, jni_str!("installUpdate"), jni_sig!("()V"), &[])
            .map(|_| ())
            .map_err(|e| {
                env.exception_clear();
                e.to_string()
            })
    })
}

pub(super) async fn commit(local: &Installed) -> Result<(), String> {
    let mut result = RESULT.subscribe();
    let committed = tokio::task::spawn_blocking(start_install)
        .await
        .map_err(|_| "Could not start installation.")?;
    local.cleanup();
    committed.map_err(|_| "Could not start installation.")?;
    tokio::time::timeout(std::time::Duration::from_secs(300), result.changed())
        .await
        .map_err(|_| "Installation timed out.")?
        .map_err(|_| "Installer unavailable.")?;
    let error = result.borrow().clone();
    if error.is_empty() { Ok(()) } else { Err(error) }
}
