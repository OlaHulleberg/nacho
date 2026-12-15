use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};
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
        let cwd = resolve_workspace_cwd();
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

fn resolve_workspace_cwd() -> Option<String> {
    let current = std::env::current_dir().ok();
    let owd = std::env::var_os("OWD")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let appimage = std::env::var_os("APPIMAGE").filter(|v| !v.is_empty());
    let appdir = std::env::var_os("APPDIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    resolve_cwd(
        current.as_deref(),
        owd.as_deref(),
        appimage.as_deref(),
        appdir.as_deref(),
    )
}

pub fn resolve_cwd(
    current: Option<&Path>,
    owd: Option<&Path>,
    appimage: Option<&OsStr>,
    appdir: Option<&Path>,
) -> Option<String> {
    let in_appimage = appimage.is_some() || appdir.is_some();
    if in_appimage
        && let Some(origin) = owd
        && origin.is_dir()
        && !is_appimage_mount_path(origin, appdir)
    {
        return origin.to_str().map(str::to_owned);
    }
    let dir = current?;
    if is_appimage_mount_path(dir, appdir) {
        return None;
    }
    dir.to_str().map(str::to_owned)
}

fn is_appimage_mount_path(path: &Path, appdir: Option<&Path>) -> bool {
    if appdir.is_some_and(|dir| !dir.as_os_str().is_empty() && path.starts_with(dir)) {
        return true;
    }
    let mut components = path.components();
    matches!(components.next(), Some(Component::RootDir))
        && matches!(components.next(), Some(Component::Normal(first)) if first == "tmp")
        && matches!(
            components.next(),
            Some(Component::Normal(second)) if second.to_str().is_some_and(|name| name.starts_with(".mount_"))
        )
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

    #[test]
    fn resolve_cwd_prefers_owd_and_blocks_appimage_mount_paths() {
        let mount_usr = Path::new("/tmp/.mount_NachoAbc123/usr");
        let appdir = Path::new("/tmp/.mount_NachoAbc123");
        let real_dir = std::env::temp_dir();

        assert_eq!(
            resolve_cwd(
                Some(mount_usr),
                Some(real_dir.as_path()),
                Some(OsStr::new("/home/user/Nacho.AppImage")),
                Some(appdir),
            ),
            real_dir.to_str().map(str::to_owned)
        );
        assert_eq!(
            resolve_cwd(
                Some(mount_usr),
                None,
                Some(OsStr::new("/home/user/Nacho.AppImage")),
                Some(appdir),
            ),
            None
        );
        assert_eq!(resolve_cwd(Some(mount_usr), None, None, None), None);
        assert_eq!(
            resolve_cwd(Some(real_dir.as_path()), None, None, Some(appdir)),
            real_dir.to_str().map(str::to_owned)
        );
    }
}
