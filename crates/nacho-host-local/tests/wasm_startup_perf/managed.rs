use nacho_contracts::topics;
use nacho_kernel::{BoxFuture, Context, KernelError, Manifest, Payload, PluginInstance};
use serde_json::{Value, json};
use std::sync::{Mutex, OnceLock};

const FIRST: &str = "service.update_provider.first";
const LAST: &str = "service.update_provider.last";

#[derive(Default)]
pub(super) struct Probe {
    pub calls: Mutex<Vec<String>>,
    events: Mutex<Vec<(String, String)>>,
    ctx: OnceLock<Context>,
}

impl Probe {
    async fn verify_live_progress(&self) -> Result<(), KernelError> {
        let ctx = self.ctx.get().unwrap();
        let request = Payload::json(&json!({"slot":"settings.updates"}))?;
        let response = ctx
            .call_service("service.ui.app_updater", "render_ui", request)
            .await?;
        let surface: Value = response.parse_json()?;
        assert!(
            surface.to_string().contains("Updating engine…"),
            "{surface}"
        );
        let request = Payload::json(&json!({"slot":"sidebar_footer"}))?;
        let response = ctx
            .call_service("service.ui.app_updater", "render_ui", request)
            .await?;
        let surface: Value = response.parse_json()?;
        assert!(surface.is_null(), "{surface}");
        let repos = ctx
            .call_service(
                nacho_contracts::services::PLUGIN_REPOS,
                "get_state",
                Payload::empty(),
            )
            .await?;
        assert_eq!(
            repos.parse_json::<Value>()?["update_progress"],
            "Updating engine…"
        );
        Ok(())
    }

    fn list(&self, service: &str) -> Value {
        let calls = self.calls.lock().unwrap();
        let item = |id: &str, category: &str, auto: bool, initial: &str| {
            let checked = calls.contains(&format!("check {id}"));
            json!({
                "id":id, "label":id, "category":category,"target":"fixture",
                "auto_update":auto, "can_apply":checked,
                "status":if checked {"available"} else {initial}
            })
        };
        if service == FIRST {
            return json!([
                item("agent", "Daemon", true, "unchecked"),
                item("optional", "CLI", false, "available"),
                item("custom", "Daemon", true, "pinned"),
                item("offline", "Daemon", true, "unavailable")
            ]);
        }
        json!([
            item("engine", "Runtime", true, "current"),
            item("busy", "Runtime", true, "unchecked")
        ])
    }

    pub fn verify(&self, summary: &str) {
        assert_eq!(
            *self.calls.lock().unwrap(),
            [
                "check engine",
                "apply engine",
                "check busy",
                "apply busy",
                "check agent",
                "apply agent"
            ]
        );
        assert!(
            summary.contains("Updated 2 plugins · Updated engine, agent"),
            "{summary}"
        );
        assert!(summary.contains("busy: active turn"), "{summary}");
        assert!(summary.contains("Settings → Updates"));
        let events = self.events.lock().unwrap();
        let messages = events
            .iter()
            .filter(|(t, _)| t == topics::UPDATES_CHANGED)
            .map(|(_, m)| m.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            messages,
            [
                "Checking managed components…",
                "Checking engine…",
                "Updating engine…",
                "Checking busy…",
                "Updating busy…",
                "Checking agent…",
                "Updating agent…",
                summary
            ]
        );
        assert!(
            events.iter().all(|(t, _)| t != topics::UI_UPDATED),
            "app-updater must not broadcast global UI_UPDATED notices: {events:?}"
        );
    }
}

impl PluginInstance for Probe {
    fn describe(&self) -> Manifest {
        Manifest {
            id: "test.managed".into(),
            version: "1.0.0".into(),
            provides: vec![FIRST.into(), LAST.into()],
            requires: vec![],
        }
    }

    fn mount<'a>(&'a self, ctx: Context, _: Payload) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            ctx.provide_service(FIRST)?;
            ctx.provide_service(LAST)?;
            ctx.subscribe(topics::UPDATES_CHANGED)?;
            ctx.subscribe(topics::UI_UPDATED)?;
            self.ctx.get_or_init(|| ctx);
            Ok(())
        })
    }

    fn on_event<'a>(
        &'a self,
        topic: &'a str,
        data: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            let event: Value = data.parse_json().unwrap_or_default();
            if let Some(message) = event["notice"]["message"].as_str() {
                self.events
                    .lock()
                    .unwrap()
                    .push((topic.into(), message.into()));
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
            let req: Value = input.parse_json()?;
            if method == "list" {
                return Payload::json(&self.list(service));
            }
            let id = req["id"].as_str().unwrap();
            self.calls.lock().unwrap().push(format!("{method} {id}"));
            if (method, id) == ("apply", "engine") {
                self.verify_live_progress().await?;
            }
            let ok = (method, id) != ("apply", "busy");
            Payload::json(&json!({"ok":ok, "message":"active turn"}))
        })
    }
}
