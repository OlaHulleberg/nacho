mod ui;

use nacho_contracts::{
    agent::{SystemPromptPayload, SystemPromptSection},
    services, topics,
    ui::UiActionReq,
};
use nacho_kernel::{
    BoxFuture, Context, InterceptOutcome, KernelError, Manifest, Payload, PluginInstance,
};
use serde_json::{Value, json};
use std::sync::Mutex;

const ID: &str = "nacho.agents-md";
const UI: &str = "service.ui.agents_md";
const SHELL: &str = "service.ui.shell";
const FIELD: &str = "global-agents-md";

#[derive(Default)]
pub struct AgentsMd {
    ctx: Mutex<Option<Context>>,
}

impl AgentsMd {
    fn context(&self) -> Result<Context, KernelError> {
        self.ctx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or_else(|| KernelError::plugin("not_mounted", "AGENTS.md is not mounted"))
    }
}

fn key() -> Value {
    json!({"namespace":"agents_md","key":"document"})
}

async fn read(ctx: &Context) -> Result<String, KernelError> {
    let result = ctx
        .call_service(services::STORAGE, "kv_get", Payload::json(&key())?)
        .await?;
    Ok(result.parse_json::<Value>()?["value"]
        .as_str()
        .unwrap_or_default()
        .to_owned())
}

async fn save(ctx: &Context, req: UiActionReq) -> Result<Payload, KernelError> {
    if req.action_id != "save" {
        return Err(KernelError::plugin("invalid_action", "Unknown action"));
    }
    let text = req.payload["fields"][FIELD]
        .as_str()
        .ok_or_else(|| KernelError::plugin("invalid_input", "Missing AGENTS.md"))?;
    let mut write = key();
    write["value"] = json!(text);
    ctx.call_service(services::STORAGE, "kv_put", Payload::json(&write)?)
        .await?;
    ctx.emit(
        topics::UI_UPDATED,
        Payload::json(&json!({"plugin_id":ID,"kind":"action","action_id":"save"}))?,
    )
    .await?;
    Payload::json(&json!({"ok":true}))
}

fn append(mut prompt: SystemPromptPayload, content: String) -> SystemPromptPayload {
    if !content.trim().is_empty() {
        prompt.sections.push(SystemPromptSection {
            id: ID.into(),
            priority: 100,
            content,
        });
    }
    prompt
}

impl PluginInstance for AgentsMd {
    fn describe(&self) -> Manifest {
        Manifest {
            id: ID.into(),
            version: env!("CARGO_PKG_VERSION").into(),
            provides: vec![UI.into()],
            requires: vec![services::STORAGE.into()],
        }
    }
    fn mount<'a>(&'a self, ctx: Context, _: Payload) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            ctx.provide_service(UI)?;
            ctx.intercept(topics::AGENT_SYSTEM_PROMPT, 20)?;
            *self.ctx.lock().unwrap_or_else(|e| e.into_inner()) = Some(ctx.clone());
            let _ = ui::register(&ctx).await;
            Ok(())
        })
    }
    fn unmount<'a>(&'a self) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            let ctx = self.ctx.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(ctx) = ctx {
                let _ = ctx
                    .call_service(
                        SHELL,
                        "unregister_plugin",
                        Payload::json(&json!({"plugin_id":ID}))?,
                    )
                    .await;
            }
            Ok(())
        })
    }
    fn invoke_service<'a>(
        &'a self,
        _: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move {
            let ctx = self.context()?;
            match method {
                "render_ui" => Payload::json(&ui::surface(read(&ctx).await?)),
                "ui_action" => save(&ctx, input.parse_json()?).await,
                _ => Err(KernelError::plugin(
                    "unknown_method",
                    "Unknown AGENTS.md method",
                )),
            }
        })
    }
    fn on_intercept<'a>(
        &'a self,
        topic: &'a str,
        data: Payload,
    ) -> BoxFuture<'a, Result<InterceptOutcome, KernelError>> {
        Box::pin(async move {
            if topic == topics::AGENT_SYSTEM_PROMPT
                && let Ok(prompt) = data.parse_json()
                && let Ok(ctx) = self.context()
                && let Ok(text) = read(&ctx).await
            {
                return Ok(InterceptOutcome::Pass(Payload::json(&append(
                    prompt, text,
                ))?));
            }
            Ok(InterceptOutcome::Pass(data))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn append_preserves_markdown_and_skips_blank_documents() {
        let prompt = SystemPromptPayload {
            session_id: "s".into(),
            base: "base".into(),
            sections: vec![],
        };
        let prompt = append(prompt, " \n".into());
        assert!(prompt.sections.is_empty());
        let text = "    code\n".repeat(1024);
        let prompt = append(prompt, text.clone());
        assert_eq!(prompt.sections[0].content, text);
        assert_eq!(prompt.base, "base");
    }
}
