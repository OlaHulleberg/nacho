use crate::catalog::{index_url, synthesize_wasm_index};
use crate::crypto::verify_index;
use crate::manifest::OFFICIAL_REPO_ID;
use crate::model::RepoSource;
use crate::repo_url::{derive_repo_id, is_direct_wasm_url, normalize_repo_url};

const RELEASE_WASM: &str =
    "https://github.com/a/one/releases/download/v1.2.3/nacho_plugin_demo.wasm";

fn resolved_index(input: &str) -> String {
    index_url(&normalize_repo_url(input).unwrap())
}

#[test]
fn github_repositories_resolve_to_raw_main_index() {
    for input in [
        "a/one",
        "github.com/a/one",
        "https://github.com/a/one",
        "http://www.github.com/a/one/",
        "https://github.com/a/one.git",
        "https://github.com/a/one?tab=readme#top",
        "https://github.com/a/one/blob/main/index.json",
        "https://raw.githubusercontent.com/a/one/main/index.json",
    ] {
        assert_eq!(
            resolved_index(input),
            "https://raw.githubusercontent.com/a/one/main/index.json",
            "{input}"
        );
    }
}

#[test]
fn github_branch_and_directory_urls_are_preserved() {
    assert_eq!(
        resolved_index("https://github.com/a/one/tree/master/catalog"),
        "https://raw.githubusercontent.com/a/one/master/catalog/index.json"
    );
}

#[test]
fn other_urls_keep_their_base() {
    for (input, expected) in [
        ("https://example.com/", "https://example.com/index.json"),
        (
            "https://example.com/repo/index.json",
            "https://example.com/repo/index.json",
        ),
        (
            "https://github.com/a/one/releases/latest/download/index.json",
            "https://github.com/a/one/releases/latest/download/index.json",
        ),
    ] {
        assert_eq!(resolved_index(input), expected);
    }
}

#[test]
fn unsupported_addresses_are_rejected() {
    for input in ["", "example", "ftp://example.com", "a/b/c", "bad.owner/repo"] {
        assert_eq!(
            normalize_repo_url(input).unwrap_err().code,
            "invalid_url",
            "{input}"
        );
    }
}

#[test]
fn direct_wasm_urls_are_detected() {
    assert!(is_direct_wasm_url(RELEASE_WASM));
    assert!(is_direct_wasm_url("https://example.com/demo.wasm?download=1"));
    assert!(!is_direct_wasm_url("https://example.com/repo"));
    assert!(!is_direct_wasm_url("https://example.wasm"));
    assert_eq!(normalize_repo_url(RELEASE_WASM).unwrap(), RELEASE_WASM);
    assert_eq!(
        normalize_repo_url("https://github.com/a/one/blob/main/demo.wasm").unwrap(),
        "https://raw.githubusercontent.com/a/one/main/demo.wasm"
    );
}

#[test]
fn direct_wasm_url_becomes_a_single_entry_unsigned_index() {
    let index = synthesize_wasm_index(RELEASE_WASM);
    assert!(verify_index(&index, None, None).is_ok());
    assert!(index.is_unsigned());
    assert_eq!(index.plugins.len(), 1);
    let entry = &index.plugins[0];
    assert_eq!(entry.id, "nacho_plugin_demo");
    assert_eq!(entry.version, "1.2.3");
    assert_eq!(entry.wasm_url, RELEASE_WASM);
    assert_eq!(entry.sha256, "");
    assert_eq!(entry.source_url, "https://github.com/a/one");
    let plain = synthesize_wasm_index("https://example.com/demo.wasm?download=1");
    assert_eq!(plain.plugins[0].id, "demo");
    assert_eq!(plain.plugins[0].version, "0.0.0");
}

#[test]
fn repositories_on_one_host_get_distinct_stable_ids() {
    for (one, two) in [
        ("https://github.com/a/one", "https://github.com/b/two"),
        (
            "https://raw.githubusercontent.com/a/one/main",
            "https://raw.githubusercontent.com/b/two/main",
        ),
    ] {
        let first = derive_repo_id(one, &[]);
        assert_eq!(first, derive_repo_id(one, &[]));
        assert_ne!(first, derive_repo_id(two, &[]));
    }
}

#[test]
fn derived_ids_never_reuse_an_existing_or_official_id() {
    assert_eq!(derive_repo_id("https://example.com", &[]), "example-com");
    let existing = ["https://example.com", "https://example.com/a"].map(|url| RepoSource {
        id: derive_repo_id(url, &[]),
        ..RepoSource::default()
    });
    for url in ["http://example.com", "https://example.com/a"] {
        let id = derive_repo_id(url, &existing);
        assert!(existing.iter().all(|source| source.id != id));
    }
    assert_ne!(
        derive_repo_id("http://nacho-official", &[]),
        OFFICIAL_REPO_ID
    );
}
