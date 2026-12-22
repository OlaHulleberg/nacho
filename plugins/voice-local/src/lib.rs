mod jobs;
mod model;
mod recognize;
mod settings;
mod ui;

use std::sync::Mutex;

use nacho_contracts::services::{STORAGE, VOICE, VOICE_INTERACTIVE};
use nacho_contracts::ui::{UiActionReq, UiActionRes, UiActionTarget};
use nacho_contracts::voice::{Dictation, VoiceMode, VoiceRequest, VoiceStatus};
use nacho_kernel::{BoxFuture, Context, KernelError, Manifest, Payload, PluginInstance};
use serde_json::{Value, json};

const ID: &str = "nacho.voice-local";
const SURFACE: &str = "nacho.voice-local.settings";

#[derive(Default)]
pub struct VoicePlugin {
    context: Mutex<Option<Context>>,
    jobs: jobs::Jobs,
}

impl PluginInstance for VoicePlugin {
    fn icon(&self) -> Option<&'static str> {
        Some(include_str!("../icon.svg"))
    }

    fn describe(&self) -> Manifest {
        Manifest {
            id: ID.into(),
            version: env!("CARGO_PKG_VERSION").into(),
            provides: vec![VOICE.into()],
            requires: vec![STORAGE.into()],
        }
    }

    fn mount<'a>(&'a self, ctx: Context, _: Payload) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            ctx.provide_service(VOICE)?;
            settings::register(&ctx).await?;
            *self.context.lock().unwrap_or_else(|e| e.into_inner()) = Some(ctx);
            Ok(())
        })
    }

    fn unmount<'a>(&'a self) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            self.jobs.clear();
            let ctx = self
                .context
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take();
            if let Some(ctx) = ctx {
                settings::unregister(&ctx).await;
            }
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
            let ctx = self
                .context
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
                .ok_or_else(|| KernelError::plugin("unavailable", "Voice is disabled"))?;
            match (service, method) {
                (VOICE, "status") => Payload::json(&status(&ctx).await?),
                (VOICE, "mode") => Payload::json(&settings::mode(&ctx).await?),
                (VOICE, "render_ui") => settings::render(&ctx).await,
                (VOICE, "ui_action") => self.action(&ctx, input.parse_json()?).await,
                _ => Err(KernelError::plugin(
                    "unknown_method",
                    "Unknown voice method",
                )),
            }
        })
    }
}

async fn status(ctx: &Context) -> Result<VoiceStatus, KernelError> {
    let mode = settings::mode(ctx).await?;
    let dictation = if mode == VoiceMode::Interactive {
        ctx.call_service(VOICE_INTERACTIVE, "status", Payload::empty())
            .await
            .ok()
            .and_then(|res| res.parse_json::<VoiceStatus>().ok()?.dictation)
    } else {
        Some(Dictation::Local {
            transcribe: UiActionTarget {
                plugin_id: ID.into(),
                service: VOICE.into(),
                action_id: "transcribe".into(),
                payload: Value::Null,
            },
        })
    };
    Ok(VoiceStatus { mode, dictation })
}

impl VoicePlugin {
    async fn action(&self, ctx: &Context, req: UiActionReq) -> Result<Payload, KernelError> {
        let result = match req.action_id.as_str() {
            "set_mode" => {
                settings::save(ctx, req.payload).await?;
                self.jobs.clear();
                Ok(Value::Null)
            }
            "transcribe" => self.request(req.payload),
            _ => Err("Unknown voice action".into()),
        };
        Payload::json(&match result {
            Ok(data) => UiActionRes {
                ok: true,
                data,
                message: None,
            },
            Err(message) => UiActionRes {
                ok: false,
                message: Some(message),
                data: json!({"changed":false}),
            },
        })
    }

    fn request(&self, payload: Value) -> Result<Value, String> {
        let req: VoiceRequest = serde_json::from_value(payload).map_err(|e| e.to_string())?;
        let progress = self.jobs.handle(req)?;
        Ok(json!({"changed": false, "progress": progress}))
    }
}

#[cfg(test)]
mod tests;
