use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallKind {
    AndroidApk,
    AppImage,
    Flatpak,
    MacOsApp,
    WindowsInstaller,
    Standalone,
}

impl InstallKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::AndroidApk => "Android APK",
            Self::AppImage => "AppImage",
            Self::Flatpak => "Flatpak",
            Self::MacOsApp => "macOS App",
            Self::WindowsInstaller => "Windows Installer",
            Self::Standalone => "Standalone Binary",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppEnvironment {
    pub current_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    pub install_kind: InstallKind,
    pub self_update_supported: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub managed_hint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckUpdateReq {
    #[serde(default)]
    pub background: bool,
    pub endpoints: Vec<String>,
    #[serde(default)]
    pub pubkey: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AvailableUpdate {
    pub current_version: String,
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pub_date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    pub target: String,
    pub format: String,
    pub download_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckUpdateRes {
    pub env: AppEnvironment,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update: Option<AvailableUpdate>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallUpdateReq {
    pub endpoints: Vec<String>,
    pub pubkey: String,
    #[serde(default)]
    pub restart: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallUpdateRes {
    pub installed_version: String,
    pub restarted: bool,
    pub message: String,
}
