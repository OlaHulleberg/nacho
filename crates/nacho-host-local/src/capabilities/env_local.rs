use std::sync::Mutex;
use std::time::{Duration, Instant};

use nacho_contracts::providers::{DetectEnvRes, ReadEnvKeyRes};
use nacho_contracts::services;
use nacho_kernel::{BoxFuture, Context, KernelError, Manifest, Payload, PluginInstance};
use serde_json::Value;

const PLUGIN_ID: &str = "nacho.host.env-local";
const CACHE_TTL: Duration = Duration::from_secs(10);

pub struct LocalEnvPlugin {
    client: reqwest::Client,
    cache: Mutex<Option<(Instant, DetectEnvRes)>>,
}

impl LocalEnvPlugin {
    pub fn new() -> Self {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_millis(250))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            client,
            cache: Mutex::new(None),
        }
    }

    async fn detect_providers(&self) -> Result<Payload, KernelError> {
        if let Some(cached) = self.cached_detect() {
            return Payload::json(&cached);
        }
        let ollama_models = probe_ollama(&self.client).await;
        let cwd = std::env::current_dir()
            .ok()
            .and_then(|path| path.to_str().map(str::to_owned));
        let res = DetectEnvRes {
            detected: Vec::new(),
            ollama_models,
            cwd,
        };
        *self.cache.lock().unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), res.clone()));
        Payload::json(&res)
    }

    fn cached_detect(&self) -> Option<DetectEnvRes> {
        let guard = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        let (ts, res) = guard.as_ref()?;
        (ts.elapsed() < CACHE_TTL).then(|| res.clone())
    }

    fn read_env_key(&self) -> Result<Payload, KernelError> {
        Payload::json(&ReadEnvKeyRes { value: None })
    }
}

impl Default for LocalEnvPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl PluginInstance for LocalEnvPlugin {
    fn describe(&self) -> Manifest {
        Manifest {
            id: PLUGIN_ID.to_owned(),
            version: "0.1.0".to_owned(),
            provides: vec![services::ENV.to_owned()],
            requires: Vec::new(),
        }
    }

    fn mount<'a>(
        &'a self,
        ctx: Context,
        _config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            ctx.provide_service(services::ENV)?;
            Ok(())
        })
    }

    fn invoke_service<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        _input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move {
            if service != services::ENV {
                return Err(KernelError::ServiceNotFound(service.to_owned()));
            }
            match method {
                "detect_providers" => self.detect_providers().await,
                "read_env_key" => self.read_env_key(),
                other => Err(KernelError::plugin(
                    "unknown_method",
                    format!("unknown env method: {other}"),
                )),
            }
        })
    }
}

async fn probe_ollama(client: &reqwest::Client) -> Vec<String> {
    let Ok(resp) = client.get("http://127.0.0.1:11434/api/tags").send().await else {
        return Vec::new();
    };
    if !resp.status().is_success() {
        return Vec::new();
    }
    let Ok(body) = resp.text().await else {
        return Vec::new();
    };
    parse_ollama_tags(&body)
}

pub fn parse_ollama_tags(body: &str) -> Vec<String> {
    let Ok(value) = serde_json::from_str::<Value>(body) else {
        return Vec::new();
    };
    value
        .get("models")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.get("name").and_then(Value::as_str).map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ollama_model_tags() {
        let body = r#"{"models":[{"name":"qwen2.5-coder:14b"},{"name":"llama3.3:latest"}]}"#;
        assert_eq!(
            parse_ollama_tags(body),
            vec!["qwen2.5-coder:14b".to_owned(), "llama3.3:latest".to_owned()]
        );
    }
}
