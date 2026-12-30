use nacho_kernel::PluginInstance;
use std::sync::Arc;

type Plugins = Vec<Arc<dyn PluginInstance>>;

pub(super) fn standard(_desktop: bool, gate: tokio::sync::watch::Receiver<bool>) -> Plugins {
    let mut plugins: Plugins = vec![
        Arc::new(session_log::SessionLogNativePlugin::new()),
        Arc::new(llm::LlmNativePlugin::new()),
        Arc::new(nacho_codemode::CodeModeNativePlugin::new()),
        Arc::new(nacho_projects::ProjectsNativePlugin::new()),
        Arc::new(nacho_permissions::PermissionsNativePlugin::new()),
        Arc::new(nacho_tools_core::ToolsCoreNativePlugin::new()),
        Arc::new(nacho_web_search_exa::WebSearchExaNativePlugin::new()),
        Arc::new(nacho_web_search_tavily::WebSearchTavilyNativePlugin::new()),
        Arc::new(nacho_web_search::WebSearchNativePlugin::new()),
        Arc::new(nacho_commands::CommandsNativePlugin::new()),
        Arc::new(nacho_durable_loop::DurableLoopNativePlugin::new()),
        Arc::new(nacho_channels::ChannelsNativePlugin::new()),
        Arc::new(nacho_orchestration::OrchestrationNativePlugin::new()),
        Arc::new(nacho_automations::AutomationsNativePlugin::new()),
        Arc::new(nacho_swarm::SwarmNativePlugin::new()),
        Arc::new(nacho_ui_registry::UiRegistryNativePlugin::new()),
        Arc::new(nacho_providers::ProvidersNativePlugin::new()),
    ];
    #[cfg(feature = "desktop")]
    if _desktop {
        plugins.push(Arc::new(nacho_voice_superwhisper::VoicePlugin::default()));
    }
    plugins.extend(providers());
    #[cfg(feature = "desktop")]
    if _desktop {
        plugins.push(Arc::new(
            nacho_plugin_devtools::PluginDevtoolsNativePlugin::new(),
        ));
    }
    plugins.push(Arc::new(
        nacho_runtime_registry::RuntimeRegistryNativePlugin::new(),
    ));

    #[cfg(feature = "desktop")]
    if _desktop {
        plugins.push(Arc::new(
            nacho_runtime_local::RuntimeLocalNativePlugin::new(),
        ));
    }
    plugins.push(Arc::new(
        nacho_ui_theme_obsidian::ThemeObsidianNativePlugin::new(),
    ));
    plugins.push(Arc::new(nacho_ui_shell::ShellNativePlugin::new()));

    #[cfg(feature = "desktop")]
    if _desktop {
        plugins.push(Arc::new(nacho_voice_local::VoicePlugin::default()));
    }
    plugins.push(Arc::new(nacho_decisions::DecisionsNativePlugin::new()));
    plugins.push(Arc::new(nacho_github::GithubNativePlugin::new()));
    plugins.push(cloud_runtime(gate));

    add_remote_access(&mut plugins, _desktop);
    plugins.extend(ui(_desktop));
    plugins
}

fn add_remote_access(plugins: &mut Plugins, _desktop: bool) {
    #[cfg(feature = "desktop")]
    if _desktop {
        plugins.push(Arc::new(
            nacho_sandbox_registry::SandboxRegistryNativePlugin::new(),
        ));
        plugins.push(Arc::new(
            nacho_sandbox_cloudflare::SandboxCloudflareNativePlugin::new(),
        ));
        plugins.push(Arc::new(nacho_sandbox_boat::SandboxBoatNativePlugin::new()));
    }
    plugins.push(Arc::new(nacho_acp_remote::AcpRemoteNativePlugin::new()));

    #[cfg(feature = "desktop")]
    if _desktop {
        plugins.push(Arc::new(nacho_acp_host_boat::AcpHostBoatNativePlugin::new()));
        plugins.push(Arc::new(
            nacho_acp_harness_claude::AcpHarnessClaudePlugin::new(),
        ));
        plugins.push(Arc::new(
            nacho_acp_harness_codex::AcpHarnessCodexPlugin::new(),
        ));
        plugins.push(Arc::new(
            nacho_acp_harness_opencode::AcpHarnessOpencodePlugin::new(),
        ));
        plugins.push(Arc::new(nacho_acp_harness_vibe::AcpHarnessVibePlugin::new()));
        plugins.push(Arc::new(nacho_acp_harness_agy::AcpHarnessAgyPlugin::new()));
    }
}

fn providers() -> Plugins {
    vec![
        Arc::new(nacho_catalog_models_dev::CatalogModelsDevNativePlugin::new()),
        Arc::new(nacho_provider_anthropic::ProviderAnthropicNativePlugin::new()),
        Arc::new(nacho_provider_deepseek::ProviderDeepseekNativePlugin::new()),
        Arc::new(nacho_provider_openai::ProviderOpenaiNativePlugin::new()),
        Arc::new(nacho_provider_openrouter::ProviderOpenrouterNativePlugin::new()),
        Arc::new(nacho_provider_gemini::ProviderGeminiNativePlugin::new()),
        Arc::new(nacho_provider_ollama::ProviderOllamaNativePlugin::new()),
        Arc::new(nacho_provider_alibaba_token_plan::ProviderAlibabaTokenPlanNativePlugin::new()),
        Arc::new(nacho_provider_opencode_go::ProviderOpencodeGoNativePlugin::new()),
        Arc::new(nacho_accounts::AccountsNativePlugin::new()),
        Arc::new(nacho_plugin_repos::PluginReposNativePlugin::for_startup()),
    ]
}

fn ui(desktop: bool) -> Plugins {
    vec![
        Arc::new(nacho_agents_md::AgentsMd::default()),
        Arc::new(nacho_thread_titles::ThreadTitlesNativePlugin::new()),
        Arc::new(nacho_ui_compute::UiComputeNativePlugin::new()),
        Arc::new(nacho_ui_onboarding::UiOnboardingNativePlugin::with_startup(
            desktop,
        )),
        Arc::new(nacho_ui_channels::UiChannelsNativePlugin::new()),
        Arc::new(nacho_ui_sidebar::SidebarNativePlugin::new()),
        Arc::new(nacho_ui_conversation::ConversationNativePlugin::new()),
        Arc::new(nacho_ui_workbench::WorkbenchNativePlugin::new()),
        Arc::new(nacho_plugin_usage::UsageNativePlugin::new()),
        Arc::new(nacho_app_updater::AppUpdaterNativePlugin::new()),
    ]
}

pub(super) fn cloud_runtime(gate: tokio::sync::watch::Receiver<bool>) -> Arc<dyn PluginInstance> {
    Arc::new(nacho_runtime_cloudflare::RuntimeCloudflareNativePlugin::with_start_gate(gate))
}
