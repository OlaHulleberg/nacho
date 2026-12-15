use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountStatus {
    #[default]
    SignedOut,
    SigningIn,
    SignedIn,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountScope {
    #[default]
    Workspace,
    Integration,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountProvider {
    pub id: String,
    pub plugin_id: String,
    pub service: String,
    pub label: String,
    pub icon: String,
    #[serde(default)]
    pub scope: AccountScope,
    #[serde(default)]
    pub priority: i32,
    #[serde(default)]
    pub status: AccountStatus,
    #[serde(default)]
    pub identity: Option<String>,
    #[serde(default)]
    pub detail: Option<String>,
    #[serde(default)]
    pub sign_in_action: Option<String>,
    #[serde(default)]
    pub sign_out_action: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisterAccountReq {
    pub provider: AccountProvider,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnregisterAccountReq {
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ListAccountsRes {
    #[serde(default)]
    pub accounts: Vec<AccountProvider>,
    #[serde(default)]
    pub primary_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountCredentialReq {
    pub host: String,
    #[serde(default)]
    pub scopes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountCredentialRes {
    pub scheme: String,
    pub token: String,
    #[serde(default)]
    pub allowed_hosts: Vec<String>,
    #[serde(default)]
    pub identity: Option<String>,
}
