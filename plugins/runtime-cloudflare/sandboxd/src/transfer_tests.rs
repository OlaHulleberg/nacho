use super::*;

async fn import(app: &axum::Router, path: &str, size: u64, body: Body) -> StatusCode {
    let request = Request::post(format!("/import-file?path={path}"))
        .header("x-file-size", size)
        .body(body)
        .unwrap_or_else(|_| unreachable!());
    app.clone()
        .oneshot(request)
        .await
        .unwrap_or_else(|_| unreachable!())
        .status()
}

async fn relay(from: &axum::Router, to: &axum::Router, path: &str, dest: &str) {
    let request = Request::post("/stream-file")
        .header("content-type", "application/json")
        .body(Body::from(json!({"path":path}).to_string()))
        .unwrap_or_else(|_| unreachable!());
    let response = from
        .clone()
        .oneshot(request)
        .await
        .unwrap_or_else(|_| unreachable!());
    assert_eq!(response.status(), StatusCode::OK);
    let size = response.headers()["content-length"]
        .to_str()
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(u64::MAX);
    assert_eq!(
        import(to, dest, size, response.into_body()).await,
        StatusCode::OK
    );
}

#[tokio::test]
async fn isolated_sandboxes_exchange_binary_streams() -> std::io::Result<()> {
    let (a, judge) = new_test_app();
    let (b, worker) = new_test_app();
    let original: Vec<u8> = (0..9_000_053).map(|i| i as u8).collect();
    std::fs::write(a.path().join("workspace/input"), &original)?;
    relay(&judge, &worker, "input", "private/input").await;
    let mut result = std::fs::read(b.path().join("workspace/private/input"))?;
    assert!(result == original);
    result[200_001] ^= 255;
    std::fs::write(b.path().join("workspace/result"), &result)?;
    relay(&worker, &judge, "result", "answers/b").await;
    assert!(std::fs::read(a.path().join("workspace/answers/b"))? == result);
    assert!(std::fs::read(a.path().join("workspace/input"))? == original);
    Ok(())
}

#[tokio::test]
async fn import_is_confined_bounded_and_never_clobbers() -> std::io::Result<()> {
    let (dir, app) = new_test_app();
    let root = dir.path().join("workspace");
    std::os::unix::fs::symlink(dir.path(), root.join("link"))?;
    for path in [
        "link/escape",
        "../escape",
        "%2Fescape",
        "bad%5Cpath",
        ".git/config",
        "a//b",
        "a/../b",
    ] {
        assert!(!import(&app, path, 1, Body::from("x")).await.is_success());
    }
    for size in [0, 2, 512 * 1024 * 1024 + 1] {
        assert!(
            !import(&app, "partial", size, Body::from("x"))
                .await
                .is_success()
        );
    }
    assert_eq!(std::fs::read_dir(&root)?.count(), 1);
    assert!(!dir.path().join("escape").exists());
    assert!(import(&app, "empty", 0, Body::empty()).await.is_success());
    assert_eq!(
        import(&app, "empty", 1, Body::from("x")).await,
        StatusCode::CONFLICT
    );
    assert!(std::fs::read(root.join("empty"))?.is_empty());
    Ok(())
}
