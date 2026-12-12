use super::*;
use serde_json::json;

fn fixture(categories: &[&str]) -> RepoIndexView {
    let plugins: Vec<_> = categories
        .iter()
        .enumerate()
        .map(|(i, category)| {
            json!({
                "id": format!("community.{i}"),
                "category": category, "name": format!("Library {i}"),
                "version": "0.2.0", "sha256": "abc", "wasm_url": "https://example.org/file.wasm"
            })
        })
        .collect();
    serde_json::from_value(json!({
        "repo": {"name": "Community", "url": "https://example.org/a?b&c", "public_key": "00".repeat(32)},
        "generated_at": "1", "plugins": plugins
    })).unwrap()
}

#[test]
fn renders_signed_store_with_real_picks_and_distinct_registries() {
    let index: RepoIndexView = serde_json::from_str(INDEX_JSON).unwrap();
    let html = render(&index);
    assert!(html.contains(&INDEX_JSON.replace('<', r"\u003c")));
    assert!(html.contains("Runtime Registry"));
    assert!(html.contains("UI Registry"));
    assert!(html.contains(
        "nacho://install?repo=https%3A%2F%2Frepo.nachoapp.dev&amp;id=nacho.github&amp;fp="
    ));
    let picks = Catalog::new(&index, "").picks();
    assert_eq!(picks.matches("<article ").count(), 3);
    for id in ["nacho.github", "nacho.provider.anthropic", "nacho.swarm"] {
        assert!(picks.contains(&format!("data-id=\"{id}\"")));
    }
}

#[test]
fn promotes_top_six_families_by_distinct_id_and_folds_the_rest() {
    let mut index = fixture(&[
        "zz", "ZZ", "zz", "a", "a", "b", "b", "c", "c", "d", "d", "e", "e", "f", "f", "stray",
        "stray",
    ]);
    index.plugins[16].id = index.plugins[15].id.clone();
    let catalog = Catalog::new(&index, "");
    let tabs = catalog.tabs();
    assert_eq!(tabs.matches("<button").count(), 8);
    assert!(tabs.contains("data-v=\"zz\""));
    assert!(tabs.contains("data-v=\"other\""));
    assert!(!tabs.contains("data-v=\"f\""));
    assert!(!tabs.contains("stray"));
    assert_eq!(catalog.results().matches("data-cat=\"other\"").count(), 3);
}

#[test]
fn supports_empty_small_and_partially_curated_repositories() {
    assert!(Catalog::new(&fixture(&[]), "").picks().is_empty());
    let mut index = fixture(&["audio", "audio"]);
    index.plugins[1].id = "nacho.swarm".to_owned();
    let catalog = Catalog::new(&index, "");
    assert!(catalog.tabs().contains("Audio"));
    assert!(!catalog.tabs().contains("Other"));
    assert_eq!(catalog.picks().matches("<article ").count(), 2);
    assert!(catalog.picks().contains("Library 0"));
    assert!(catalog.picks().contains("Swarm"));
}

#[test]
fn duplicate_titles_include_the_exact_plugin_id() {
    let mut index = fixture(&["audio", "audio"]);
    for entry in &mut index.plugins {
        entry.name = "Player".to_owned();
    }
    let results = Catalog::new(&index, "").results();
    assert!(results.contains("Player · community.0"));
    assert!(results.contains("Player · community.1"));
}

#[test]
fn escapes_metadata_and_encodes_the_install_target() {
    let mut index = fixture(&["<a>", "<a>"]);
    index.plugins[0].id = "org/a &x".to_owned();
    index.plugins[0].name = "</script><script>bad()</script>".to_owned();
    index.plugins[0].summary = "A <b> & \"C\"".to_owned();
    let html = render(&index);
    assert!(!html.contains("<script>bad()"));
    assert!(html.contains("A &lt;b&gt; &amp; &quot;C&quot;"));
    assert!(html.contains("#plugin/org%2Fa%20%26x"));
    assert!(html.contains("repo=https%3A%2F%2Fexample.org%2Fa%3Fb%26c&amp;id=org%2Fa%20%26x"));
    assert!(!html.contains(INDEX_JSON));
}

#[test]
fn never_attaches_a_signature_to_modified_metadata() {
    let mut index: RepoIndexView = serde_json::from_str(INDEX_JSON).unwrap();
    index.plugins[0].summary.push_str(" changed");
    let data: serde_json::Value = serde_json::from_str(&client_document(&index)).unwrap();
    assert!(data.get("signature").is_none());
    assert_eq!(data["plugins"][0]["summary"], index.plugins[0].summary);
}

#[test]
fn renders_safe_brand_svg_and_rejects_malicious_svg() {
    let mut index = fixture(&["tools", "tools", "tools", "tools"]);
    index.plugins[0].icon = Some(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path fill="#F38020" d="M0 0h24v24H0z"/></svg>"##
            .to_owned(),
    );
    index.plugins[1].icon = Some(r#"<svg/onload=alert(1)></svg>"#.to_owned());
    index.plugins[2].icon = Some(r#"<svg></svg><img/src=x/onerror=alert(1)><svg></svg>"#.to_owned());
    index.plugins[3].icon = Some(r#"<svg><foreignObject><iframe/></foreignObject></svg>"#.to_owned());
    let results = Catalog::new(&index, "").results();
    assert!(results.contains(r#"class="tile brand""#));
    assert!(!results.contains("onload"));
    assert!(!results.contains("onerror"));
    assert!(!results.contains("foreignObject"));
}
