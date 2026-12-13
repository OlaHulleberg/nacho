use super::*;
use crate::state::{self, StudioState};
use sync::Health;

fn render(state: &ReposState, tab: &str, query: &str) -> String {
    let view = PluginsViewState {
        tab: tab.into(),
        query: query.into(),
        ..Default::default()
    };
    let nodes = match tab {
        "repos" => repos_section(state),
        "updates" => updates(state),
        _ => browse(&view, state, false),
    };
    serde_json::to_string(&nodes).unwrap()
}

fn repository() -> RepoSourceView {
    RepoSourceView {
        id: "sample".into(),
        enabled: true,
        ..Default::default()
    }
}

fn item() -> CatalogItemView {
    CatalogItemView {
        id: "one".into(),
        name: "Local tools".into(),
        ..Default::default()
    }
}

#[test]
fn current_requires_every_enabled_source_and_a_finished_check() {
    let mut state = ReposState::default();
    assert_eq!(sync::health(&state), Health::NoSource);
    state.sources.push(repository());
    assert_eq!(sync::health(&state), Health::Unchecked);
    for tab in ["discover", "collections", "all", "updates"] {
        let page = render(&state, tab, "");
        assert!(page.contains("Never synced") && page.contains("repos-refresh-all"));
        assert!(!page.contains("0 plugins") && !page.contains("No updates found"));
    }
    state.sources[0].last_synced_at = Some("checked".into());
    assert!(render(&state, "updates", "").contains("No plugins in the catalog"));
    state.catalog.push(item());
    assert!(render(&state, "updates", "").contains("No updates found"));
}

#[test]
fn mixed_sources_preserve_cached_results_and_hide_diagnostics() {
    let mut state = ReposState {
        sources: vec![RepoSourceView {
            last_synced_at: Some("checked".into()),
            ..repository()
        }],
        catalog: vec![item()],
        ..Default::default()
    };
    state.sources.push(RepoSourceView {
        id: "other".into(),
        ..repository()
    });
    assert_eq!(sync::health(&state), Health::Unchecked);
    state.sources[1].last_error = Some("private diagnostic".into());
    assert_eq!(sync::health(&state), Health::Failed);
    state.syncing.push("other".into());
    assert_eq!(sync::health(&state), Health::Syncing);
    assert!(render(&state, "updates", "").contains("Syncing"));
    state.syncing.clear();
    for tab in ["discover", "collections", "all", "updates"] {
        let page = render(&state, tab, "");
        assert!(page.contains("last verified catalog"));
        assert!(!page.contains("private diagnostic") && !page.contains("No updates found"));
    }
    state.sources[1].enabled = false;
    assert_eq!(sync::health(&state), Health::Verified);
    state.sources[0].enabled = false;
    assert_eq!(sync::health(&state), Health::Disabled);
}

#[test]
fn scoped_form_and_single_preference_owner() {
    let state = ReposState {
        sources: vec![repository()],
        catalog: vec![item()],
        add_error: Some("invalid source".into()),
        ..Default::default()
    };
    let sources = render(&state, "repos", "");
    assert!(sources.contains("invalid source"));
    assert!(sources.contains("\"default_open\":false"));
    assert!(sources.find("repo-sync-sample").unwrap() < sources.find("repo-add-submit").unwrap());
    assert!(!sources.contains("set_plugin_auto_update"));
    for tab in ["discover", "collections", "all", "updates"] {
        let page = render(&state, tab, "");
        assert!(!page.contains("invalid source"));
        assert!(
            !page.contains("set_plugin_auto_update") && !page.contains("repos-update-settings")
        );
    }
    let state = ReposState {
        updates_settings: true,
        ..state
    };
    assert!(render(&state, "updates", "").contains("Settings → Updates"));
    assert!(render(&state, "all", "not present").contains("No matching plugins"));
}

#[test]
fn paging_preserves_three_cover_sources_and_one_description() {
    let mut first = Vec::new();
    for scene in 0..3 {
        let UiNode::Box { children, .. } = collections::hero(scene, true, false) else {
            panic!()
        };
        let mut sources = Vec::new();
        for (index, layer) in children[..3].iter().enumerate() {
            let UiNode::Box { style, children } = layer else {
                panic!()
            };
            assert_eq!(style.opacity, Some(if index == scene { 100 } else { 0 }));
            let UiNode::Image {
                id, source, alt, ..
            } = &children[0]
            else {
                panic!()
            };
            assert_eq!(alt.is_some(), index == scene);
            sources.push((id.clone(), source.clone()));
        }
        if scene == 0 {
            first = sources;
        } else {
            assert_eq!(sources, first);
        }
    }
}

struct BannerHost {
    kv: std::sync::Mutex<std::collections::BTreeMap<(String, String), serde_json::Value>>,
    with_repos: bool,
}

impl crate::host::Host for BannerHost {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: serde_json::Value,
    ) -> crate::host::HostFuture<'a, Result<serde_json::Value, crate::host::HostError>> {
        Box::pin(async move {
            let key = || {
                (
                    input["namespace"].as_str().unwrap_or_default().to_owned(),
                    input["key"].as_str().unwrap_or_default().to_owned(),
                )
            };
            match (service, method) {
                (nacho_contracts::services::STORAGE, "kv_get") => Ok(serde_json::json!({
                    "value": self.kv.lock().unwrap().get(&key()).cloned().unwrap_or(serde_json::Value::Null)
                })),
                (nacho_contracts::services::STORAGE, "kv_put") => {
                    self.kv.lock().unwrap().insert(key(), input["value"].clone());
                    Ok(serde_json::Value::Null)
                }
                (nacho_contracts::services::KERNEL_CONTROL, "status") => {
                    Ok(serde_json::json!({ "plugins": [], "plugin_icons": {} }))
                }
                (nacho_contracts::services::PLUGIN_REPOS, "get_state") if self.with_repos => {
                    Ok(serde_json::json!({
                        "sources": [],
                        "catalog": [],
                        "updates": [],
                        "auto_update": false,
                        "action_plugin": "sample.plugin"
                    }))
                }
                _ => Err(crate::host::HostError::new("unavailable", "missing")),
            }
        })
    }

    fn emit<'a>(
        &'a self,
        _: &'a str,
        _: serde_json::Value,
    ) -> crate::host::HostFuture<'a, Result<(), crate::host::HostError>> {
        Box::pin(async { Ok(()) })
    }
}

fn run_future<F: std::future::Future>(future: F) -> F::Output {
    let mut future = std::pin::pin!(future);
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    let std::task::Poll::Ready(out) = future.as_mut().poll(&mut cx) else {
        unreachable!()
    };
    out
}

#[test]
fn customize_shows_action_banners_across_tabs_and_clears_them_on_tab_switch() {
    for (with_repos, tab) in [(true, "discover"), (true, "repos"), (false, "installed")] {
        let host = BannerHost {
            kv: std::sync::Mutex::new(std::collections::BTreeMap::new()),
            with_repos,
        };
        let studio = StudioState {
            active_view: "plugins".into(),
            status_banner: Some("Install failed: digest mismatch".into()),
            ..Default::default()
        };
        run_future(state::save(&host, &studio)).unwrap();
        let view = PluginsViewState {
            tab: tab.into(),
            ..Default::default()
        };
        run_future(state::save_plugins_view(&host, &view)).unwrap();
        let tree =
            serde_json::to_string(&run_future(crate::plugins_page::page(&host, &studio))).unwrap();
        assert!(tree.contains("Install failed: digest mismatch"));
        let req = serde_json::json!({
            "action_id": "set_plugin_tab",
            "surface_id": "plugins",
            "service": crate::manifest::SERVICE,
            "plugin_id": crate::manifest::ID,
            "payload": { "tab": "updates" }
        });
        run_future(crate::api::dispatch(
            &host,
            crate::manifest::SERVICE,
            "ui_action",
            req,
        ))
        .unwrap();
        assert!(run_future(state::load(&host)).unwrap().status_banner.is_none());
    }
}
