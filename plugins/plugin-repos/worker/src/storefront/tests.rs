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
