use std::sync::Mutex;
use std::time::{Duration, Instant};

use nacho_contracts::providers::{DetectEnvRes, ReadEnvKeyReq, ReadEnvKeyRes};
use nacho_contracts::services;
use nacho_kernel::{BoxFuture, Context, KernelError, Manifest, Payload, PluginInstance};

const PLUGIN_ID: &str = "nacho.host.env-local";
const CACHE_TTL: Duration = Duration::from_secs(10);
const MAX_ENV_VAR_LEN: usize = 128;

pub struct LocalEnvPlugin {
    cache: Mutex<Option<(Instant, DetectEnvRes)>>,
}

impl LocalEnvPlugin {
    pub fn new() -> Self {
        Self {
            cache: Mutex::new(None),
        }
    }

    fn detect_providers(&self) -> Result<Payload, KernelError> {
        if let Some(cached) = self.cached_detect() {
            return Payload::json(&cached);
        }
        let cwd = std::env::current_dir()
            .ok()
            .and_then(|path| path.to_str().map(str::to_owned));
        let res = DetectEnvRes {
            detected: Vec::new(),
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

    fn read_env_key(&self, input: Payload) -> Result<Payload, KernelError> {
        if input.body.is_empty() {
            return Payload::json(&ReadEnvKeyRes { value: None });
        }
        let req: ReadEnvKeyReq = input.parse_json()?;
        let value = read_env_var(&req.env_var);
        Payload::json(&ReadEnvKeyRes { value })
    }
}

fn read_env_var(name: &str) -> Option<String> {
    let trimmed = name.trim();
    if !is_valid_env_var_name(trimmed) {
        return None;
    }
    std::env::var(trimmed)
        .ok()
        .map(|val| val.trim().to_owned())
        .filter(|val| !val.is_empty())
}

fn is_valid_env_var_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_ENV_VAR_LEN
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

impl Default for LocalEnvPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl PluginInstance for LocalEnvPlugin {
    fn icon(&self) -> Option<&'static str> {
        Some(include_str!("icons/env_local.svg"))
    }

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
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move {
            if service != services::ENV {
                return Err(KernelError::ServiceNotFound(service.to_owned()));
            }
            match method {
                "detect_providers" => self.detect_providers(),
                "read_env_key" => self.read_env_key(input),
                other => Err(KernelError::plugin(
                    "unknown_method",
                    format!("unknown env method: {other}"),
                )),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_env_var_names_and_reads_existing_value() {
        assert!(is_valid_env_var_name("HOME"));
        assert!(is_valid_env_var_name("XDG_CONFIG_HOME"));
        assert!(!is_valid_env_var_name(""));
        assert!(!is_valid_env_var_name("BAD=NAME"));
        assert!(!is_valid_env_var_name("BAD NAME"));

        let plugin = LocalEnvPlugin::new();
        let empty = plugin
            .read_env_key(Payload::empty())
            .ok()
            .and_then(|p| p.parse_json::<ReadEnvKeyRes>().ok());
        assert_eq!(empty, Some(ReadEnvKeyRes { value: None }));

        let req = Payload::json(&ReadEnvKeyReq {
            env_var: "PATH".to_owned(),
        })
        .ok();
        let res = req
            .and_then(|p| plugin.read_env_key(p).ok())
            .and_then(|p| p.parse_json::<ReadEnvKeyRes>().ok());
        assert!(res.and_then(|r| r.value).is_some());

        let missing = Payload::json(&ReadEnvKeyReq {
            env_var: "NACHO_DEFINITELY_MISSING_TEST_ENV_KEY_98765".to_owned(),
        })
        .ok()
        .and_then(|p| plugin.read_env_key(p).ok())
        .and_then(|p| p.parse_json::<ReadEnvKeyRes>().ok());
        assert_eq!(missing, Some(ReadEnvKeyRes { value: None }));
    }
}
