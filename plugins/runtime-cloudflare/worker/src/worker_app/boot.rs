use super::*;
use worker::send::SendWrapper;
use crate::{kernel_control_cf, stream_cf::CfStreamBridgePlugin};
use llm::LlmNativePlugin;
use nacho_accounts::AccountsNativePlugin;
use nacho_acp_host_boat::AcpHostBoatNativePlugin;
use nacho_acp_remote::AcpRemoteNativePlugin;
use nacho_catalog_models_dev::CatalogModelsDevNativePlugin;
use nacho_codemode::CodeModeNativePlugin;
use nacho_commands::CommandsNativePlugin;
use nacho_decisions::DecisionsNativePlugin;
use nacho_github::GithubNativePlugin;
use nacho_kernel::{BoxFuture, PluginInstance};
use nacho_orchestration::{BackgroundExecutor, OrchestrationNativePlugin};
use nacho_projects::ProjectsNativePlugin;
use nacho_provider_alibaba_token_plan::ProviderAlibabaTokenPlanNativePlugin;
use nacho_provider_anthropic::ProviderAnthropicNativePlugin;
use nacho_provider_deepseek::ProviderDeepseekNativePlugin;
use nacho_provider_gemini::ProviderGeminiNativePlugin;
use nacho_provider_openai::ProviderOpenaiNativePlugin;
use nacho_provider_opencode_go::ProviderOpencodeGoNativePlugin;
use nacho_provider_openrouter::ProviderOpenrouterNativePlugin;
use nacho_providers::ProvidersNativePlugin;
use nacho_sandbox_boat::SandboxBoatNativePlugin;
use nacho_sandbox_cloudflare::SandboxCloudflareNativePlugin;
use nacho_sandbox_registry::SandboxRegistryNativePlugin;
use nacho_swarm::SwarmNativePlugin;
use nacho_tools_core::ToolsCoreNativePlugin;
use nacho_ui_conversation::ConversationNativePlugin;
use nacho_ui_registry::UiRegistryNativePlugin;
use nacho_ui_shell::ShellNativePlugin;
use nacho_ui_sidebar::SidebarNativePlugin;
use nacho_ui_theme_obsidian::ThemeObsidianNativePlugin;
use nacho_ui_workbench::WorkbenchNativePlugin;
use nacho_web_search::WebSearchNativePlugin;
use nacho_web_search_exa::WebSearchExaNativePlugin;
use nacho_web_search_tavily::WebSearchTavilyNativePlugin;
use session_log::SessionLogNativePlugin;

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Role {
    Account,
    Zone,
    Plugin,
    Pool,
    Session,
    Ui,
}

impl Role {
    pub(super) fn of(state: &State, env: &Env) -> Self {
        let id = state.id().to_string();
        let named = |name:&str| {
            env.durable_object(SESSION_BINDING)
                .and_then(|ns| ns.id_from_name(name).map(|object| object.to_string()))
                .is_ok_and(|candidate| candidate == id)
        };
        if named(crate::account::edge::OBJECT) {
            Self::Account
        } else if named(sandbox_cf::SANDBOX_POOL_OBJECT) {
            Self::Pool
        } else if channels_hub::zone(state).is_some_and(|z|named(&format!("zone:{z}"))){
            Self::Zone
        } else if crate::plugin_store::plugin_object(&state.storage().sql())
            .is_some_and(|id| named(&crate::plugin_proxy::object(&id)))
        {
            Self::Plugin
        } else if named(UI_OBJECT) {
            Self::Ui
        } else {
            Self::Session
        }
    }
}

type Plugins = Vec<Arc<dyn PluginInstance>>;

fn provider_plugins() -> Plugins {
    vec![
        Arc::new(ProviderAnthropicNativePlugin::new()),
        Arc::new(ProviderDeepseekNativePlugin::new()),
        Arc::new(ProviderOpenaiNativePlugin::new()),
        Arc::new(ProviderOpenrouterNativePlugin::new()),
        Arc::new(ProviderGeminiNativePlugin::new()),
        Arc::new(ProviderAlibabaTokenPlanNativePlugin::new()),
        Arc::new(ProviderOpencodeGoNativePlugin::new()),
    ]
}

fn ui_plugins() -> Plugins {
    vec![
        Arc::new(UiRegistryNativePlugin::new()),
        Arc::new(AccountsNativePlugin::new()),
        Arc::new(CatalogModelsDevNativePlugin::new()),
        Arc::new(ThemeObsidianNativePlugin::new()),
        Arc::new(ShellNativePlugin::new()),
        Arc::new(nacho_ui_compute::UiComputeNativePlugin::new()),
        Arc::new(nacho_ui_channels::UiChannelsNativePlugin::new()),
        Arc::new(SidebarNativePlugin::new()),
        Arc::new(ConversationNativePlugin::new()),
        Arc::new(WorkbenchNativePlugin::new()),
        Arc::new(nacho_plugin_usage::UsageNativePlugin::new()),
    ]
}

struct WorkerExecutor {
    state: SendWrapper<Arc<State>>,
    kernel: Kernel,
    turns: turns::TurnHost,
}

impl BackgroundExecutor for WorkerExecutor {
    fn spawn(&self, future: BoxFuture<'static, ()>) {
        let state = self.state.clone();
        state.wait_until(future);
    }

    fn sleep_ms(&self, ms: u64) -> BoxFuture<'static, ()> {
        Box::pin(async move {
            worker::Delay::from(std::time::Duration::from_millis(ms)).await;
        })
    }

    fn now_ms(&self) -> u64 {
        js_sys::Date::now() as u64
    }

    fn resume_local_turn(
        &self,
        request: nacho_contracts::agent::ResumeReq,
    ) -> Option<BoxFuture<'static, Result<nacho_contracts::agent::TurnRes, KernelError>>> {
        let turns = self.turns.clone();
        let kernel = self.kernel.clone();
        Some(Box::pin(async move {
            let session_id = request.session_id.clone();
            let payload = Payload::json(&request)?;
            let output = turns
                .run_logical_turn(&kernel, &session_id, "resume", payload)
                .await?;
            output.parse_json()
        }))
    }
    fn run_local_turn(
        &self,
        request: nacho_contracts::agent::RunTurnReq,
    ) -> Option<BoxFuture<'static, Result<nacho_contracts::agent::TurnRes, KernelError>>> {
        let turns = self.turns.clone();
        let kernel = self.kernel.clone();
        Some(Box::pin(async move {
            let session_id = request.session_id.clone();
            let payload = Payload::json(&request)?;
            let output = turns
                .run_logical_turn(&kernel, &session_id, "run_turn", payload)
                .await?;
            output.parse_json()
        }))
    }
}

fn mount_timer(plugins: &mut Plugins, alarms: Arc<alarm::Owner>, restoring: bool) {
    let timer = Arc::new(alarm::TimerPlugin(alarms));
    if restoring {
        plugins.push(timer);
    } else {
        plugins.insert(0, timer);
    }
}

fn compute_plugins() -> Plugins {
    vec![
        Arc::new(SandboxRegistryNativePlugin::new()),
        Arc::new(SandboxCloudflareNativePlugin::new()),
        Arc::new(SandboxBoatNativePlugin::new()),
        Arc::new(AcpRemoteNativePlugin::new()),
        Arc::new(nacho_acp_harness_claude::AcpHarnessClaudePlugin::new()),
        Arc::new(nacho_acp_harness_codex::AcpHarnessCodexPlugin::new()),
        Arc::new(nacho_acp_harness_opencode::AcpHarnessOpencodePlugin::new()),
        Arc::new(nacho_acp_harness_vibe::AcpHarnessVibePlugin::new()),
        Arc::new(nacho_acp_harness_agy::AcpHarnessAgyPlugin::new()),
    ]
}

impl NachoSessionDo {
    fn session_plugins(&self, kernel: &Kernel) -> Plugins {
        let executor: Arc<dyn BackgroundExecutor> = Arc::new(WorkerExecutor {
            state: SendWrapper::new(self.state.clone()),
            kernel: kernel.clone(),
            turns: self.turns.clone(),
        });
        let peers = Arc::new(crate::peer_threads::CfPeerThreads::new(
            self.state.clone(), self.env.clone(), self.origin.clone(),
        ));
        let mut orchestration = OrchestrationNativePlugin::with_executor(executor);
        if self.role() == Role::Session {
            orchestration = orchestration.with_peer_threads(peers.clone());
        }
        let exec = self.exec.get_or_init(|| {
            Arc::new(
                CfExecRouterPlugin::new(
                    self.env.clone(),
                    self.hub.clone(),
                    crate::output_ticket::Tickets::new(&self.state, self.origin.clone()),
                    &self.state,
                    peers,
                )
                .with_gates(self.session_gates.clone()),
            )
        });
        vec![
            exec.clone(),
            Arc::new(CfStreamBridgePlugin::new(kernel.clone(), self.hub.clone())),
            Arc::new(SessionLogNativePlugin::new()),
            Arc::new(LlmNativePlugin::new()),
            Arc::new(CodeModeNativePlugin::new_deferred()),
            Arc::new(ProjectsNativePlugin::new()),
            Arc::new(nacho_permissions::PermissionsNativePlugin::with_authority(
                self.role() == Role::Ui,
            )),
            Arc::new(ToolsCoreNativePlugin::new()),
            Arc::new(WebSearchExaNativePlugin::new()),
            Arc::new(WebSearchTavilyNativePlugin::new()),
            Arc::new(WebSearchNativePlugin::new()),
            Arc::new(CommandsNativePlugin::new()),
            self.turns.engine.clone(),
            self.channels_plugin(false),
            Arc::new(orchestration),
            Arc::new(SwarmNativePlugin::new()),
            Arc::new(ProvidersNativePlugin::new()),
        ]
    }

    fn plugins(&self, kernel: &Kernel, restoring: bool) -> Plugins {
        let sql = self.state.storage().sql();
        let mut plugins = self.base_plugins(kernel);
        match self.role() {
            Role::Pool => {
                plugins.push(Arc::new(AcpHostBoatNativePlugin::new()));
                mount_timer(&mut plugins, self.alarms.clone(), restoring);
            }
            Role::Session => self.session_role_plugins(&mut plugins, sql, restoring),
            Role::Ui => self.ui_role_plugins(&mut plugins, sql),
            Role::Zone=>return plugins,
            Role::Plugin => {
                mount_timer(&mut plugins, self.alarms.clone(), restoring);
                return plugins;
            }
            Role::Account => {}
        }
        if matches!(self.role(), Role::Session | Role::Ui) {
            plugins.push(Arc::new(nacho_agents_md::AgentsMd::default()));
        }
        if self.role() != Role::Pool {
            plugins.push(Arc::new(nacho_thread_titles::ThreadTitlesNativePlugin::new()));
        }
        plugins
    }

    fn kernel_control(&self, kernel: &Kernel) -> Arc<dyn PluginInstance> {
        Arc::new(kernel_control_cf::CfKernelControlPlugin::new(
            kernel.clone(),
            self.dynamic.clone(),
        ))
    }

    fn base_plugins(&self, kernel: &Kernel) -> Plugins {
        let storage =
            DoSqliteStoragePlugin::new(self.state.clone(), self.hub.clone(), self.env.clone());
        let storage = match self.role() {
            Role::Pool => storage.for_pool(),
            Role::Session => storage.for_session(),
            Role::Zone=>return vec![Arc::new(storage),Arc::new(kernel_control_cf::CfKernelControlPlugin::new(kernel.clone(),self.dynamic.clone())),self.channels_plugin(true)],
            Role::Plugin => {
                return vec![
                    Arc::new(storage),
                    Arc::new(CfHttpPlugin::new(self.alarms.clone())),
                    self.kernel_control(kernel),
                ];
            }
            Role::Ui | Role::Account => storage,
        };
        let mut plugins: Plugins = vec![
            Arc::new(storage),
            Arc::new(CfHttpPlugin::new(self.alarms.clone())),
            Arc::new(sandbox_cf::CfContainerBackendPlugin::new(
                &self.state,
                self.env.clone(),
                self.hub.clone(),
                self.session_gates.clone(),
            )),
            self.kernel_control(kernel),
        ];
        if self.role() != Role::Pool {
            let bridge = pool::Bridge::new(
                self.env.clone(),
                self.origin.clone(),
                kernel.clone(),
                self.turns.clone(),
                self.role() == Role::Ui,
            );
            plugins.push(Arc::new(bridge));
            plugins.extend(self.session_plugins(kernel));
            plugins.extend(provider_plugins());
        }
        plugins.extend(compute_plugins());
        plugins
    }

    fn session_role_plugins(
        &self,
        plugins: &mut Plugins,
        sql: worker::SqlStorage,
        restoring: bool,
    ) {
        plugins.push(Arc::new(crate::input_files::FileStore::new(
            self.env.clone(),
            self.state.id().to_string(),
            sql.clone(),
            crate::output_ticket::Tickets::new(&self.state, self.origin.clone()),
        )));
        plugins.extend(ui_plugins());
        plugins.push(Arc::new(DecisionsNativePlugin::new()));
        plugins.push(Arc::new(crate::decisions_bridge::DecisionsBridgePlugin::new(
            self.env.clone(),
            sql.clone(),
        )));
        plugins.push(Arc::new(
            crate::github_authority::plugin::GithubAuthorityPlugin::session(
                self.state.clone(),
                self.env.clone(),
            ),
        ));
        plugins.push(Arc::new(
            crate::git_cf::service::WorkspaceGitPlugin::new(
                self.state.clone(),
                self.env.clone(),
                self.state.id().to_string(),
                self.session_gates.clone(),
            ),
        ));
        plugins.push(Arc::new(GithubNativePlugin::cloud()));
        mount_timer(plugins, self.alarms.clone(), restoring);
        plugins.push(self.automations.clone());
    }

    fn ui_role_plugins(&self, plugins: &mut Plugins, sql: worker::SqlStorage) {
        plugins.push(Arc::new(
            nacho_automations::AutomationsNativePlugin::permissions_only(),
        ));
        plugins.push(Arc::new(
            nacho_plugin_repos::PluginReposNativePlugin::for_startup(),
        ));
        plugins.extend(ui_plugins());
        plugins.push(Arc::new(DecisionsNativePlugin::new()));
        plugins.push(Arc::new(
            crate::github_authority::plugin::GithubAuthorityPlugin::ui(
                sql,
                self.env.clone(),
            ),
        ));
        plugins.push(Arc::new(GithubNativePlugin::cloud()));
        plugins.push(Arc::new(ui_ws::CfUiPushPlugin::new(self.clone())));
    }

    async fn boot_kernel(&self, restoring: bool) -> Result<Kernel, KernelError> {
        if self.role() == Role::Account {
            return Err(KernelError::plugin(
                "account",
                "Account storage has no kernel",
            ));
        }
        let kernel = Kernel::new();
        let plugins = self.plugins(&kernel, restoring);
        let mut pending = matches!(self.role(), Role::Session | Role::Ui | Role::Plugin);
        for plugin in plugins {
            if restoring && pending && plugin.describe().id == alarm::TIMER_ID {
                self.dynamic.reconcile_on_boot(&kernel).await;
                pending = false;
            }
            kernel.register_plugin(plugin, Payload::empty()).await?;
        }
        if pending {
            self.dynamic.reconcile_on_boot(&kernel).await;
        }
        kernel_control_cf::apply_persisted_disabled(&kernel).await;
        if self.role() == Role::Session {
            self.turns.recover_queues(&kernel)?;
        }
        tracing::debug!("cloud kernel booted");
        Ok(kernel)
    }

    pub(super) async fn kernel(&self) -> Result<Kernel, KernelError> {
        self.load_kernel(false).await
    }

    pub(super) async fn load_kernel(&self, restoring: bool) -> Result<Kernel, KernelError> {
        self.restore_origin();
        if let Some(kernel) = self.kernel.get() {
            return Ok(kernel.clone());
        }
        self.boot
            .run(90_000, async {
                if let Some(kernel) = self.kernel.get() {
                    return Ok(kernel.clone());
                }
                let kernel = self.boot_kernel(restoring).await?;
                Ok(self.kernel.get_or_init(|| kernel).clone())
            })
            .await
    }
}
