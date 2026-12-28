use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256};

const BINARY: &str = "application/octet-stream";
const ASSET: &str = "/repos/octocat/demo/releases/assets/42";

fn connected() -> (FakeHost, Db) {
    let host = FakeHost::new();
    let db = db();
    host.enqueue(200, json!({"login": "octocat"}));
    block_on(service::settings_post(&host, &db, connect_payload(0, 0))).unwrap();
    host.requests.lock().unwrap().clear();
    (host, db)
}

fn request(path: &str, accept: Option<&str>) -> GithubAuthorityApiReq {
    GithubAuthorityApiReq {
        method: "GET".into(),
        relative_path: path.into(),
        accept: accept.map(String::from),
        body: None,
        expected_generation: Some(1),
        expected_policy_revision: Some(0),
    }
}

#[test]
fn pr_accept_selects_json_or_diff() {
    let (host, db) = connected();
    let json = "application/vnd.github+json";
    let diff = "application/vnd.github.v3.diff";
    for (accept, expected) in [
        (None, json),
        (Some(""), json),
        (Some(" "), json),
        (Some(json), json),
        (Some(diff), diff),
    ] {
        let body = if expected == diff {
            "diff --git a/file b/file\n"
        } else {
            r#"{"number":42}"#
        };
        host.enqueue_response(200, BTreeMap::new(), body.into());
        let req = request("/repos/octocat/demo/pulls/42", accept);
        let res = block_on(service::api_request(&host, &db, req)).unwrap();
        assert_eq!(res.body.as_deref(), Some(body));
        assert_eq!(res.body_base64, None);
        let sent = host.requests.lock().unwrap().pop().unwrap();
        assert_eq!(sent["headers"]["accept"], expected);
    }
}

#[test]
fn encoded_refs_must_be_nonempty_subsegments() {
    let (host, db) = connected();
    for path in [
        "/repos/%2Fadmin",
        "/repos%2Forg/private",
        "/repos/org%2Fother/repo",
        "/repos/org/repo%2fadmin",
        "/orgs/x/y/a%2fb",
        "/repos/x%2F%2fy",
        "/repos/a%2F..",
        "/repos/x//y",
    ] {
        assert!(block_on(service::api_request(&host, &db, request(path, None))).is_err());
    }
    assert!(host.requests.lock().unwrap().is_empty());
    host.enqueue(200, json!({}));
    block_on(service::api_request(
        &host,
        &db,
        request("/repos/o/r/branches/release%2F1.0/", None),
    ))
    .unwrap();
}

#[test]
fn invalid_accept_never_reaches_github() {
    let (host, db) = connected();
    for accept in ["text/plain\r\nx: y", &"a".repeat(1025)] {
        let req = request(ASSET, Some(accept));
        let error = block_on(service::api_request(&host, &db, req)).unwrap_err();
        assert_eq!(error.status, 400);
        assert_eq!(error.code, "invalid_request");
    }
    assert!(host.requests.lock().unwrap().is_empty());
}

fn redirect(host: &FakeHost, url: &str) {
    host.enqueue_response(
        302,
        BTreeMap::from([("Location".into(), url.into())]),
        String::new(),
    );
}

fn check_asset(domain: &str, media: &str, bytes: &[u8], digest: &str) {
    let (host, db) = connected();
    let url = format!("https://{domain}/asset?signature=test");
    redirect(&host, &url);
    let headers = BTreeMap::from([
        ("Content-Type".into(), media.into()),
        ("Content-Disposition".into(), "attachment".into()),
        ("Location".into(), url.clone()),
        ("Set-Cookie".into(), "private".into()),
        ("Content-Length".into(), bytes.len().to_string()),
        ("Content-Encoding".into(), "gzip".into()),
        ("x-amz-id".into(), "private".into()),
    ]);
    host.enqueue_response(200, headers, STANDARD.encode(bytes));
    let req = request(ASSET, Some(BINARY));
    let res = block_on(service::api_request(&host, &db, req)).unwrap();
    assert_eq!(res.status, 200);
    assert_eq!(res.headers.len(), 2);
    assert_eq!(res.headers["content-disposition"], "attachment");
    assert_eq!(res.headers["content-type"], media);
    assert_eq!(res.body, None);
    let actual = STANDARD.decode(res.body_base64.unwrap()).unwrap();
    assert_eq!(actual, bytes);
    assert_eq!(STANDARD.encode(Sha256::digest(actual)), digest);
    let calls = host.requests.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(
        calls[0]["headers"]["authorization"],
        "Bearer ghp_test_secret"
    );
    assert_eq!(calls[0]["headers"]["accept"], BINARY);
    assert_eq!(calls[1]["method"], "GET");
    assert_eq!(calls[1]["url"], url);
    assert_eq!(
        calls[1]["headers"],
        json!({"accept": BINARY, "user-agent": "nacho-cloud-github/0.1"})
    );
}

#[test]
fn asset_handoff_preserves_bytes_without_credentials() {
    for domain in [
        "pipelines.actions.githubusercontent.com",
        "productionresultssa123.blob.core.windows.net",
    ] {
        check_asset(
            domain,
            BINARY,
            b"{\"version\":\"1.0\"}\n",
            "5MXipBsqE20O4xL7tW86HDhgjyG3JQNDW4h30DS6j50=",
        );
    }
    check_asset(
        "release-assets.githubusercontent.com",
        BINARY,
        &(0..=255).collect::<Vec<u8>>(),
        "QK/y6dLYki5Hr9RkjmlnSXFYeF+9Hahw5xECZr+USIA=",
    );
    check_asset(
        "objects.githubusercontent.com",
        "application/json",
        b"{\"version\":\"1.0\"}\n",
        "5MXipBsqE20O4xL7tW86HDhgjyG3JQNDW4h30DS6j50=",
    );
}

#[test]
fn direct_json_metadata_fails_but_json_errors_pass_through() {
    let (host, db) = connected();
    let req = request(ASSET, Some(BINARY));
    let headers = BTreeMap::from([("content-type".into(), "application/vnd.github+json".into())]);
    host.enqueue_response(200, headers.clone(), STANDARD.encode("{}"));
    let error = block_on(service::api_request(&host, &db, req.clone())).unwrap_err();
    assert_eq!(error.status, 502);
    assert_eq!(error.code, "github_binary_not_negotiated");
    host.enqueue_response(404, headers, "{}".into());
    let res = block_on(service::api_request(&host, &db, req)).unwrap();
    assert_eq!(res.status, 404);
    assert_eq!(res.body.as_deref(), Some("{}"));
    assert_eq!(res.body_base64, None);
}

#[test]
fn invalid_asset_locations_never_receive_requests() {
    let (host, db) = connected();
    for url in [
        "https://productionresultssa.blob.core.windows.net/file",
        "https://productionresultssa1x.blob.core.windows.net/file",
        "https://objects.githubusercontent.com.example/file",
        "http://objects.githubusercontent.com/file",
        "https://user@objects.githubusercontent.com/file",
        "https://objects.githubusercontent.com:443/file",
        "https://objects.githubusercontent.com/",
        "https://objects.githubusercontent.com/file#fragment",
        "https://objects.githubusercontent.com/a b",
        "https://objects.githubusercontent.com/a\\b",
    ] {
        redirect(&host, url);
        let req = request(ASSET, Some(BINARY));
        let error = block_on(service::api_request(&host, &db, req)).unwrap_err();
        assert_eq!(error.status, 502);
        assert_eq!(error.code, "github_redirect_rejected");
        assert_eq!(host.requests.lock().unwrap().drain(..).count(), 1);
    }
}

#[test]
fn asset_handoff_stops_after_one_hop() {
    for (status, code) in [
        (403, "github_asset_download_failed"),
        (302, "github_redirect_rejected"),
    ] {
        let (host, db) = connected();
        redirect(&host, "https://objects.githubusercontent.com/file");
        host.enqueue(status, json!({}));
        let req = request(ASSET, Some(BINARY));
        let error = block_on(service::api_request(&host, &db, req)).unwrap_err();
        assert_eq!(error.status, 502);
        assert_eq!(error.code, code);
        assert_eq!(host.requests.lock().unwrap().len(), 2);
    }
}
