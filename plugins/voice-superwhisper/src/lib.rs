use nacho_contracts::services::{VOICE, VOICE_INTERACTIVE};
use nacho_contracts::ui::{UiActionReq, UiActionRes, UiActionTarget};
use nacho_contracts::voice::{Dictation, VoiceMode, VoiceStatus};
use nacho_kernel::{BoxFuture, Context, KernelError, Manifest, Payload, PluginInstance};
use tokio::process::Command;

const LABEL: &str = "SuperWhisper";
const ID: &str = "nacho.voice-superwhisper";

#[derive(Default)]
pub struct VoicePlugin {
    context: std::sync::Mutex<Option<Context>>,
}

fn installed() -> bool {
    if cfg!(target_os = "macos") {
        return std::path::Path::new("/Applications/superwhisper.app").is_dir()
            || std::env::var_os("HOME").is_some_and(|home| {
                std::path::Path::new(&home)
                    .join("Applications/superwhisper.app")
                    .is_dir()
            });
    }
    cfg!(windows)
        && std::process::Command::new("reg.exe")
            .args(["query", r"HKCR\superwhisper\shell\open\command"])
            .output()
            .is_ok_and(|result| result.status.success())
}

fn action(action_id: &str) -> UiActionTarget {
    UiActionTarget {
        service: VOICE_INTERACTIVE.into(),
        plugin_id: ID.into(),
        action_id: action_id.into(),
        payload: Default::default(),
    }
}

fn status(available: bool) -> VoiceStatus {
    VoiceStatus {
        mode: VoiceMode::Interactive,
        dictation: available.then(|| Dictation::Interactive {
            label: LABEL.into(),
            start: action("start"),
            stop: action("stop"),
        }),
    }
}

fn link(action: &str) -> Option<&'static str> {
    match action {
        "start" => Some("superwhisper://record/start"),
        "stop" => Some("superwhisper://record/stop"),
        _ => None,
    }
}

async fn invoke(action: &str) -> Result<Payload, KernelError> {
    let url = link(action).ok_or_else(|| KernelError::plugin("invalid", "Unknown voice action"))?;
    let mut command = if cfg!(target_os = "macos") {
        let mut open = Command::new("/usr/bin/open");
        open.arg("-g");
        open
    } else {
        Command::new("explorer.exe")
    };
    let ok = command
        .arg(url)
        .status()
        .await
        .is_ok_and(|s| cfg!(windows) || s.success());
    Payload::json(&UiActionRes {
        ok,
        message: (!ok).then(|| "Couldn't open Superwhisper. Check the local app.".into()),
        data: Default::default(),
    })
}

impl PluginInstance for VoicePlugin {
    fn icon(&self) -> Option<&'static str> {
        Some(include_str!("../icon.svg"))
    }

    fn describe(&self) -> Manifest {
        Manifest {
            id: ID.into(),
            version: env!("CARGO_PKG_VERSION").into(),
            provides: vec![VOICE_INTERACTIVE.into()],
            requires: Vec::new(),
        }
    }

    fn mount<'a>(&'a self, ctx: Context, _: Payload) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            ctx.provide_service(VOICE_INTERACTIVE)?;
            *self.context.lock().unwrap_or_else(|e| e.into_inner()) = Some(ctx);
            Ok(())
        })
    }

    fn unmount<'a>(&'a self) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            self.context
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take();
            Ok(())
        })
    }

    fn invoke_service<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move {
            match (service, method) {
                (VOICE_INTERACTIVE, "label") => Payload::json(&LABEL),
                (VOICE_INTERACTIVE, "status") => Payload::json(&status(installed())),
                (VOICE_INTERACTIVE, "ui_action") => {
                    let ctx = self
                        .context
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone()
                        .ok_or_else(|| KernelError::plugin("unavailable", "Disabled"))?;
                    let mode = ctx.call_service(VOICE, "mode", Payload::empty()).await?;
                    if mode.parse_json::<VoiceMode>()? != VoiceMode::Interactive || !installed() {
                        return Err(KernelError::plugin("unavailable", "Check Settings → Voice"));
                    }
                    invoke(&input.parse_json::<UiActionReq>()?.action_id).await
                }
                _ => Err(KernelError::plugin("unavailable", "Dictation unavailable")),
            }
        })
    }
}

#[test]
fn interactive_actions_are_fixed_and_optional() {
    assert!(status(false).dictation.is_none());
    let Some(Dictation::Interactive { start, stop, .. }) = status(true).dictation else {
        panic!("missing actions")
    };
    assert_eq!(link(&start.action_id), Some("superwhisper://record/start"));
    assert_eq!(link(&stop.action_id), Some("superwhisper://record/stop"));
    assert!(link("history").is_none());
}
