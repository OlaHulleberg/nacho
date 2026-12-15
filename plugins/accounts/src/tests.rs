use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Mutex;

use nacho_contracts::accounts::{
    AccountProvider, AccountStatus, ListAccountsRes, RegisterAccountReq, UnregisterAccountReq,
};
use nacho_contracts::services;
use nacho_contracts::storage::{KvGetReq, KvPutReq};
use serde_json::{Value, json};

use crate::api;
use crate::host::{Host, HostError, HostFuture};

#[derive(Default)]
struct FakeHost {
    store: Mutex<BTreeMap<(String, String), Value>>,
}

impl Host for FakeHost {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        let result = match (service, method) {
            (services::STORAGE, "kv_get") => {
                let req: KvGetReq = serde_json::from_value(input)
                    .map_err(|e| HostError::new("decode", e.to_string()))
                    .unwrap_or(KvGetReq {
                        namespace: String::new(),
                        key: String::new(),
                    });
                let val = self
                    .store
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&(req.namespace, req.key))
                    .cloned();
                Ok(json!({ "value": val }))
            }
            (services::STORAGE, "kv_put") => {
                if let Ok(req) = serde_json::from_value::<KvPutReq>(input) {
                    self.store
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert((req.namespace, req.key), req.value);
                }
                Ok(Value::Null)
            }
            _ => Err(HostError::new("unknown", "unknown")),
        };
        Box::pin(async move { result })
    }

    fn emit<'a>(&'a self, _topic: &'a str, _data: Value) -> HostFuture<'a, Result<(), HostError>> {
        Box::pin(async { Ok(()) })
    }
}

fn block_on<F: Future>(future: F) -> F::Output {
    let mut future = std::pin::pin!(future);
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    loop {
        if let std::task::Poll::Ready(value) = future.as_mut().poll(&mut context) {
            return value;
        }
    }
}

#[allow(clippy::expect_used)]
#[test]
fn register_list_and_unregister_accounts() {
    let host = FakeHost::default();
    let provider = AccountProvider {
        id: "cloudflare".to_owned(),
        plugin_id: "nacho.runtime.cloudflare".to_owned(),
        service: "service.runtime.cloudflare".to_owned(),
        label: "Cloudflare".to_owned(),
        icon: "cloud".to_owned(),
        scope: nacho_contracts::accounts::AccountScope::Workspace,
        priority: 100,
        status: AccountStatus::SignedIn,
        identity: Some("user@example.com".to_owned()),
        detail: Some("Workers".to_owned()),
        sign_in_action: Some("sign_in".to_owned()),
        sign_out_action: Some("sign_out".to_owned()),
    };
    let req = RegisterAccountReq { provider };
    block_on(api::dispatch(
        &host,
        services::ACCOUNTS,
        "register",
        serde_json::to_value(req).expect("req"),
    ))
    .expect("register");
    let listed: ListAccountsRes = serde_json::from_value(
        block_on(api::dispatch(&host, services::ACCOUNTS, "list", Value::Null)).expect("list"),
    )
    .expect("decode");
    assert_eq!(listed.accounts.len(), 1);
    assert_eq!(listed.primary_id.as_deref(), Some("cloudflare"));

    let unreg = UnregisterAccountReq {
        id: "cloudflare".to_owned(),
    };
    block_on(api::dispatch(
        &host,
        services::ACCOUNTS,
        "unregister",
        serde_json::to_value(unreg).expect("unreg"),
    ))
    .expect("unregister");
    let after: ListAccountsRes = serde_json::from_value(
        block_on(api::dispatch(&host, services::ACCOUNTS, "list", Value::Null)).expect("list"),
    )
    .expect("decode");
    assert!(after.accounts.is_empty());
}

fn provider_fixture(
    id: &str,
    scope: nacho_contracts::accounts::AccountScope,
    priority: i32,
) -> AccountProvider {
    AccountProvider {
        id: id.to_owned(),
        plugin_id: format!("nacho.{id}"),
        service: format!("service.{id}"),
        label: id.to_owned(),
        icon: "cloud".to_owned(),
        scope,
        priority,
        status: AccountStatus::SignedIn,
        identity: Some(format!("{id}@example.com")),
        detail: None,
        sign_in_action: None,
        sign_out_action: None,
    }
}

#[allow(clippy::expect_used)]
#[test]
fn workspace_accounts_sort_first_and_integration_never_becomes_primary() {
    let host = FakeHost::default();
    let integration = provider_fixture(
        "scm",
        nacho_contracts::accounts::AccountScope::Integration,
        500,
    );
    block_on(api::dispatch(
        &host,
        services::ACCOUNTS,
        "register",
        serde_json::to_value(RegisterAccountReq {
            provider: integration,
        })
        .expect("req"),
    ))
    .expect("register");
    let only_integration: ListAccountsRes = serde_json::from_value(
        block_on(api::dispatch(&host, services::ACCOUNTS, "list", Value::Null)).expect("list"),
    )
    .expect("decode");
    assert_eq!(only_integration.accounts.len(), 1);
    assert_eq!(only_integration.primary_id, None);

    let workspace = provider_fixture(
        "cloud",
        nacho_contracts::accounts::AccountScope::Workspace,
        100,
    );
    block_on(api::dispatch(
        &host,
        services::ACCOUNTS,
        "register",
        serde_json::to_value(RegisterAccountReq {
            provider: workspace,
        })
        .expect("req"),
    ))
    .expect("register");
    let listed: ListAccountsRes = serde_json::from_value(
        block_on(api::dispatch(&host, services::ACCOUNTS, "list", Value::Null)).expect("list"),
    )
    .expect("decode");
    assert_eq!(listed.accounts[0].id, "cloud");
    assert_eq!(listed.accounts[1].id, "scm");
    assert_eq!(listed.primary_id.as_deref(), Some("cloud"));
}
