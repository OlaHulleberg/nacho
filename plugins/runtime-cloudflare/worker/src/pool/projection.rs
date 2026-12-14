use futures_util::future::join;
use nacho_contracts::acp_remote::{AcpRemoteConfig, ListAcpRemoteRes};
use nacho_contracts::sandbox::{
    ListSandboxesRes, SandboxBudgetPolicy, SandboxPoolConfig, SandboxUsageSnapshot,
};
use nacho_contracts::services;
use nacho_kernel::{Kernel, KernelError, Payload};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
#[cfg(target_arch = "wasm32")]
use worker::SqlStorage;

#[cfg(target_arch = "wasm32")]
use super::ledger::{self, ACP, POLICY, read};

#[derive(Debug, PartialEq, Serialize)]
pub(super) struct Projection {
    revision: u64,
    policy: SandboxPoolConfig,
    active_host_id: String,
    idle_timeout_secs: u64,
    disabled_hosts: Vec<String>,
    disabled_harnesses: Vec<String>,
    enabled: Capabilities,
    period: String,
    providers: Vec<Provider>,
    acp_vm: Option<Binding>,
}

#[derive(Debug, PartialEq, Serialize, Default)]
struct Capabilities {
    sandboxes: Vec<String>,
    hosts: Vec<String>,
    harnesses: Vec<String>,
}

#[derive(Debug, PartialEq, Serialize)]
struct Provider {
    id: String,
    budget: SandboxBudgetPolicy,
    usage: SandboxUsageSnapshot,
    eligible: bool,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Binding {
    sandbox_id: String,
    #[serde(default)]
    verified_at_ms: u64,
    archive_after_ms: Option<u64>,
}

struct ProjectionInputs {
    revision: u64,
    policy: SandboxPoolConfig,
    cfg: AcpRemoteConfig,
    sandboxes: ListSandboxesRes,
    acp: ListAcpRemoteRes,
    acp_vm: Option<Binding>,
}

async fn list<T: Default + DeserializeOwned>(
    kernel: &Kernel,
    service: &str,
    input: Payload,
) -> Result<T, KernelError> {
    match kernel.call_service(service, "list", input).await {
        Ok(output) => output.parse_json(),
        Err(KernelError::ServiceNotFound(_)) => Ok(T::default()),
        Err(err) => Err(err),
    }
}

async fn fetch_lists(
    kernel: &Kernel,
    now_ms: Option<u64>,
) -> Result<(ListSandboxesRes, ListAcpRemoteRes), KernelError> {
    let input = Payload::json(&serde_json::json!({"now_ms": now_ms}))?;
    let (sandboxes, acp) = join(
        list::<ListSandboxesRes>(kernel, services::SANDBOXES, input),
        list::<ListAcpRemoteRes>(kernel, services::ACP_REMOTE, Payload::empty()),
    )
    .await;
    Ok((sandboxes?, acp?))
}

#[cfg(target_arch = "wasm32")]
pub(crate) async fn setup(kernel: &Kernel) -> Result<serde_json::Value, KernelError> {
    use nacho_contracts::{acp_remote::AcpAuthState, sandbox::SandboxReadiness};
    let (sandboxes, acp) = fetch_lists(kernel, None).await?;
    let ready = sandboxes.providers.iter().any(|view| {
        view.provider.id == "boat" && view.provider.readiness == SandboxReadiness::Ready
    });
    let signed: Vec<_> = acp
        .auth_statuses
        .into_iter()
        .filter(|status| status.state == AcpAuthState::SignedIn)
        .map(|status| status.harness_id)
        .collect();
    Ok(serde_json::json!({"boat_ready":ready,"signed_in_harnesses":signed}))
}

fn build_projection(inputs: ProjectionInputs) -> Projection {
    let enabled = Capabilities {
        sandboxes: inputs
            .sandboxes
            .providers
            .iter()
            .filter(|p| p.budget.enabled)
            .map(|p| p.provider.id.clone())
            .collect(),
        hosts: inputs
            .acp
            .hosts
            .into_iter()
            .filter(|h| h.enabled)
            .map(|h| h.id)
            .collect(),
        harnesses: inputs
            .acp
            .harnesses
            .into_iter()
            .filter(|h| h.enabled)
            .map(|h| h.id)
            .collect(),
    };
    let providers = inputs
        .sandboxes
        .providers
        .into_iter()
        .map(|view| Provider {
            id: view.provider.id,
            budget: view.budget,
            usage: view.usage,
            eligible: view.eligible,
        })
        .collect();
    Projection {
        revision: inputs.revision,
        policy: inputs.policy,
        active_host_id: inputs.cfg.active_host_id,
        idle_timeout_secs: inputs.cfg.idle_timeout_secs,
        disabled_hosts: inputs.cfg.disabled_hosts,
        disabled_harnesses: inputs.cfg.disabled_harnesses,
        enabled,
        period: inputs.sandboxes.period,
        providers,
        acp_vm: inputs
            .acp_vm
            .filter(|binding| !binding.sandbox_id.trim().is_empty()),
    }
}

#[cfg(target_arch = "wasm32")]
pub(super) async fn snapshot(
    kernel: &Kernel,
    sql: &SqlStorage,
    now_ms: Option<u64>,
) -> Result<Projection, KernelError> {
    let (sandboxes, acp) = fetch_lists(kernel, now_ms).await?;
    let cfg: AcpRemoteConfig = read(sql, ACP)?.unwrap_or_default();
    Ok(build_projection(ProjectionInputs {
        revision: ledger::revision(sql)?,
        policy: read(sql, POLICY)?.unwrap_or_default(),
        cfg,
        sandboxes,
        acp,
        acp_vm: read::<Binding>(sql, ("acp_host_boat", "vm_state"))?,
    }))
}

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::pin::{Pin, pin};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::task::{Context as TaskContext, Poll, Waker};

    use nacho_contracts::sandbox::{SandboxProvider, SandboxProviderView};
    use nacho_kernel::{BoxFuture, Context, Manifest, PluginInstance};
    use serde_json::{Value, json};

    use super::*;

    fn block_on<F: Future>(fut: F) -> F::Output {
        let mut fut = pin!(fut);
        let mut cx = TaskContext::from_waker(Waker::noop());
        for _ in 0..32 {
            if let Poll::Ready(out) = fut.as_mut().poll(&mut cx) {
                return out;
            }
        }
        panic!("future did not resolve concurrently")
    }

    struct WaitForFlag {
        flag: Arc<AtomicBool>,
        yielded: bool,
    }

    impl Future for WaitForFlag {
        type Output = ();

        fn poll(mut self: Pin<&mut Self>, _cx: &mut TaskContext<'_>) -> Poll<()> {
            if self.flag.load(Ordering::SeqCst) {
                Poll::Ready(())
            } else if !self.yielded {
                self.yielded = true;
                Poll::Pending
            } else {
                Poll::Pending
            }
        }
    }

    struct BarrierSandboxPlugin {
        acp_started: Arc<AtomicBool>,
        seen_now_ms: Arc<std::sync::Mutex<Option<u64>>>,
    }

    impl PluginInstance for BarrierSandboxPlugin {
        fn describe(&self) -> Manifest {
            Manifest {
                id: "test.sandboxes".into(),
                version: "0.1.0".into(),
                provides: vec![services::SANDBOXES.into()],
                requires: Vec::new(),
            }
        }

        fn mount<'a>(
            &'a self,
            ctx: Context,
            _: Payload,
        ) -> BoxFuture<'a, Result<(), KernelError>> {
            Box::pin(async move {
                ctx.provide_service(services::SANDBOXES)?;
                Ok(())
            })
        }

        fn invoke_service<'a>(
            &'a self,
            _: &'a str,
            _: &'a str,
            input: Payload,
        ) -> BoxFuture<'a, Result<Payload, KernelError>> {
            Box::pin(async move {
                let req: Value = input.parse_json()?;
                *self.seen_now_ms.lock().unwrap() = req["now_ms"].as_u64();
                WaitForFlag {
                    flag: self.acp_started.clone(),
                    yielded: false,
                }
                .await;
                let res = ListSandboxesRes {
                    period: "2035-01".into(),
                    providers: vec![
                        provider_view("cloudflare", true, true),
                        provider_view("boat", false, false),
                    ],
                    ..Default::default()
                };
                Payload::json(&res)
            })
        }
    }

    struct AcpSignalPlugin {
        acp_started: Arc<AtomicBool>,
    }

    impl PluginInstance for AcpSignalPlugin {
        fn describe(&self) -> Manifest {
            Manifest {
                id: "test.acp".into(),
                version: "0.1.0".into(),
                provides: vec![services::ACP_REMOTE.into()],
                requires: Vec::new(),
            }
        }

        fn mount<'a>(
            &'a self,
            ctx: Context,
            _: Payload,
        ) -> BoxFuture<'a, Result<(), KernelError>> {
            Box::pin(async move {
                ctx.provide_service(services::ACP_REMOTE)?;
                Ok(())
            })
        }

        fn invoke_service<'a>(
            &'a self,
            _: &'a str,
            _: &'a str,
            _: Payload,
        ) -> BoxFuture<'a, Result<Payload, KernelError>> {
            Box::pin(async move {
                self.acp_started.store(true, Ordering::SeqCst);
                Payload::json(&json!({
                    "active_host_id": "boat",
                    "idle_timeout_secs": 180,
                    "hosts": [
                        {
                            "id": "boat",
                            "plugin_id": "test",
                            "service": "test",
                            "label": "Boat",
                            "icon": "",
                            "description": "",
                            "enabled": true
                        },
                        {
                            "id": "http",
                            "plugin_id": "test",
                            "service": "test",
                            "label": "HTTP",
                            "icon": "",
                            "description": "",
                            "enabled": false
                        }
                    ],
                    "harnesses": [
                        { "id": "codex", "label": "Codex", "command": "codex", "enabled": true },
                        { "id": "vibe", "label": "Vibe", "command": "vibe", "enabled": false }
                    ]
                }))
            })
        }
    }

    fn provider_view(id: &str, enabled: bool, eligible: bool) -> SandboxProviderView {
        SandboxProviderView {
            provider: SandboxProvider {
                id: id.into(),
                plugin_id: format!("nacho.sandbox-{id}"),
                service: format!("service.sandbox.{id}"),
                label: id.into(),
                icon: "cloud".into(),
                description: String::new(),
                connection_id: None,
                priority: 10,
                readiness: Default::default(),
                status_detail: None,
                instance_spec: None,
                supports_usage_probe: false,
                default_budget: Default::default(),
                rate_card: Default::default(),
                config_fields: Vec::new(),
                actions: Vec::new(),
            },
            budget: SandboxBudgetPolicy {
                enabled,
                ..Default::default()
            },
            usage: SandboxUsageSnapshot {
                period: "2035-01".into(),
                active_seconds: 12,
                ..Default::default()
            },
            eligible,
            eligibility_reason: None,
        }
    }

    #[test]
    fn concurrent_projection_joins_lists_and_preserves_exact_output() {
        let acp_started = Arc::new(AtomicBool::new(false));
        let seen_now = Arc::new(std::sync::Mutex::new(None));
        let kernel = Kernel::new();
        block_on(kernel.register_plugin(
            Arc::new(BarrierSandboxPlugin {
                acp_started: acp_started.clone(),
                seen_now_ms: seen_now.clone(),
            }),
            Payload::empty(),
        ))
        .unwrap();
        block_on(kernel.register_plugin(Arc::new(AcpSignalPlugin { acp_started }), Payload::empty()))
            .unwrap();

        let (sandboxes, acp) = block_on(fetch_lists(&kernel, Some(1_700_000_000_000))).unwrap();
        assert_eq!(*seen_now.lock().unwrap(), Some(1_700_000_000_000));
        let projection = build_projection(ProjectionInputs {
            revision: 7,
            policy: SandboxPoolConfig::default(),
            cfg: AcpRemoteConfig {
                active_host_id: "boat".into(),
                idle_timeout_secs: 180,
                disabled_hosts: vec!["http".into()],
                disabled_harnesses: vec!["vibe".into()],
                ..Default::default()
            },
            sandboxes,
            acp,
            acp_vm: Some(Binding {
                sandbox_id: "vm-1".into(),
                verified_at_ms: 100,
                archive_after_ms: Some(500),
            }),
        });
        let value = serde_json::to_value(&projection).unwrap();
        assert_eq!(value["revision"], 7);
        assert_eq!(value["period"], "2035-01");
        assert_eq!(value["enabled"]["sandboxes"], json!(["cloudflare"]));
        assert_eq!(value["enabled"]["hosts"], json!(["boat"]));
        assert_eq!(value["enabled"]["harnesses"], json!(["codex"]));
        assert_eq!(value["providers"].as_array().unwrap().len(), 2);
        assert_eq!(value["acp_vm"]["sandbox_id"], "vm-1");

        let blank_vm = build_projection(ProjectionInputs {
            revision: 1,
            policy: SandboxPoolConfig::default(),
            cfg: AcpRemoteConfig::default(),
            sandboxes: ListSandboxesRes::default(),
            acp: ListAcpRemoteRes::default(),
            acp_vm: Some(Binding {
                sandbox_id: "   ".into(),
                verified_at_ms: 0,
                archive_after_ms: None,
            }),
        });
        assert!(blank_vm.acp_vm.is_none());
    }

    #[test]
    fn fetch_lists_degrades_when_services_are_absent() {
        let kernel = Kernel::new();
        let (sandboxes, acp) = block_on(fetch_lists(&kernel, None)).unwrap();
        assert!(sandboxes.providers.is_empty());
        assert!(acp.hosts.is_empty());
        assert!(acp.harnesses.is_empty());
    }
}
