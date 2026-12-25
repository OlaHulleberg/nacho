#[path = "protocol.rs"]
mod protocol;

use super::*;
use std::path::Path;
use tokio::process::{Child, Command};
use tokio::time::{Duration, sleep, timeout};

type TestResult<T> = Result<T, Box<dyn Error>>;

const SCRIPT: &str = r#"
cd "$0" || exit 1
echo prompt >> prompts
until test -f execute; do test -d "$0" || exit 1; sleep 0.02; done
echo effect >> effects
echo '{"type":"item.completed","item":{"type":"mcp_tool_call","tool":"append","result":"ok"}}'
until test -f complete; do test -d "$0" || exit 1; sleep 0.02; done
echo '{"type":"item.completed","thread_id":"ext-1","item":{"type":"agent_message","text":"finished"}}'
"#;

fn harness(dir: &Path) -> AcpHarnessProfile {
    let mut cli = pr4_test_harness("");
    cli.id = "receipt-cli".into();
    cli.command = "sh".into();
    cli.update = None;
    cli.launch.base_args = vec!["-c".into(), SCRIPT.into(), dir.display().to_string()];
    cli.launch.jsonl_dialect = nacho_contracts::acp_remote::AcpJsonlDialect::ThreadItemStream;
    cli
}

async fn start_proxy(dir: &Path, addr: SocketAddr) -> TestResult<Child> {
    let child = Command::new(std::env::var("NACHO_TEST_PROXY")?)
        .env("NACHO_ACP_STATE_DIR", dir)
        .env("NACHO_ACP_TOKEN", "fixture")
        .args(["--bind", "127.0.0.1", "--port", &addr.port().to_string()])
        .kill_on_drop(true)
        .spawn()?;
    while TcpStream::connect(addr).await.is_err() {
        sleep(Duration::from_millis(10)).await;
    }
    Ok(child)
}

async fn setup(dir: &Path, addr: SocketAddr) -> TestResult<Kernel> {
    let (kernel, _) = boot_full_kernel(Some(&dir.join("host.db"))).await?;
    kv_put(&kernel, "thread_titles", "settings", json!({"mode":"off"})).await?;
    let cfg = AcpRemoteConfig {
        active_host_id: "http".into(),
        idle_timeout_secs: 300,
        mcp_public_base_url: Some("http://localhost".into()),
        static_http: AcpStaticEndpointConfig {
            endpoint_url: format!("http://{addr}"),
            bearer_token: "fixture".into(),
            extra_headers: BTreeMap::new(),
        },
        custom_harnesses: vec![harness(dir)],
        ..Default::default()
    };
    let _: Value = call_json(&kernel, services::ACP_REMOTE, "set_config", &cfg).await?;
    let _: SessionMeta = call_json(
        &kernel,
        services::SESSION,
        "create_session",
        &json!({"id":"s","title":"s"}),
    )
    .await?;
    Ok(kernel)
}

async fn wait_for(path: PathBuf) {
    while !path.exists() {
        sleep(Duration::from_millis(10)).await;
    }
}

async fn interrupt(
    dir: &Path,
    addr: SocketAddr,
    point: &str,
    listener: Option<TcpListener>,
) -> TestResult<String> {
    let mut host = Command::new(std::env::current_exe()?)
        .args([
            "--ignored",
            "--exact",
            "reattach::real_proxy_sqlite_restart",
            "--nocapture",
        ])
        .env("NACHO_TEST_DB_DIR", dir)
        .env("NACHO_TEST_ADDR", addr.to_string())
        .kill_on_drop(true)
        .spawn()?;
    if point != "accepted" {
        std::fs::write(dir.join("execute"), "")?;
    }
    let _socket = if let Some(listener) = listener {
        Some(listener.accept().await?)
    } else {
        wait_for(dir.join(if point == "accepted" {
            "prompts"
        } else {
            "effects"
        }))
        .await;
        None
    };
    let pid = host.id().ok_or("test host exited")?;
    assert!(
        Command::new("kill")
            .arg("-STOP")
            .arg(pid.to_string())
            .status()
            .await?
            .success()
    );
    let id = inspect(dir, addr, point).await?;
    host.kill().await?;
    Ok(id)
}

async fn inspect(dir: &Path, addr: SocketAddr, point: &str) -> TestResult<String> {
    let db = rusqlite::Connection::open(dir.join("host.db"))?;
    let raw: String = db.query_row(
        "SELECT value FROM kv WHERE namespace='acp_remote' AND key='operation:s'",
        [],
        |row| row.get(0),
    )?;
    let receipt: Value = serde_json::from_str(&raw)?;
    assert_eq!(receipt["phase"], "dispatching");
    assert!(!receipt.to_string().contains("fixture"));
    let id = receipt["operation_id"]
        .as_str()
        .ok_or("missing operation ID")?;
    let url = format!("http://{addr}/v1/operations/{id}");
    let client = reqwest::Client::new();
    if point != "before" {
        assert_eq!(
            client.get(&url).send().await?.status(),
            StatusCode::UNAUTHORIZED
        );
        let status = response_json(client.get(&url).bearer_auth("fixture").send().await?).await?;
        assert_eq!(status["phase"], "running");
    }
    if point == "completed" {
        std::fs::write(dir.join("complete"), "")?;
        loop {
            let status =
                response_json(client.get(&url).bearer_auth("fixture").send().await?).await?;
            if status["phase"] == "terminal" {
                assert_eq!(status["receipt"]["answer"], "finished");
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
    }
    Ok(id.to_owned())
}

async fn resume(dir: &Path, point: &str) -> TestResult<()> {
    let (kernel, _) = boot_full_kernel(Some(&dir.join("host.db"))).await?;
    let observer = Arc::new(TurnEventObserverPlugin::new());
    kernel
        .register_plugin(observer.clone(), Payload::empty())
        .await?;
    let request = json!({"session_id":"s"});
    let call = || call_json::<_, TurnRes>(&kernel, services::LOOP, "resume", &request);
    let (result, ()) = tokio::try_join!(call(), unblock(&kernel, dir, point))?;
    verify_result(&kernel, dir, point, &result).await?;
    assert_eq!(call().await?.phase, result.phase);
    assert_eq!(count_mcp_tokens(&kernel).await?, 0);
    assert_eq!(
        observer
            .take_events()
            .iter()
            .filter(|(t, _)| t == topics::AGENT_DONE)
            .count(),
        1
    );
    Ok(())
}

async fn unblock(kernel: &Kernel, dir: &Path, point: &str) -> TestResult<()> {
    if matches!(point, "accepted" | "executed") {
        loop {
            let receipt = kv_get(kernel, "acp_remote", "operation:s")
                .await?
                .ok_or("missing receipt")?;
            if receipt["owner_epoch"] == 2 {
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
        sleep(Duration::from_millis(100)).await;
        std::fs::write(dir.join("execute"), "")?;
        std::fs::write(dir.join("complete"), "")?;
    }
    Ok(())
}

async fn verify_result(
    kernel: &Kernel,
    dir: &Path,
    point: &str,
    result: &TurnRes,
) -> TestResult<()> {
    if point == "before" {
        assert!(matches!(result.phase, LoopPhase::Failed { .. }));
        assert!(!dir.join("prompts").exists());
        assert!(!dir.join("effects").exists());
    } else {
        assert_eq!(
            result.phase,
            LoopPhase::Completed {
                answer: "finished".into()
            }
        );
        assert_eq!(std::fs::read_to_string(dir.join("prompts"))?, "prompt\n");
        assert_eq!(std::fs::read_to_string(dir.join("effects"))?, "effect\n");
        let ext = kv_get(kernel, "acp_remote", "ext_session:s")
            .await?
            .ok_or("missing external session")?;
        assert_eq!(ext["external_session_id"], "ext-1");
    }
    Ok(())
}

async fn exercise(dir: &Path, point: &str) -> TestResult<()> {
    std::fs::create_dir(dir)?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let (mut proxy, barrier) = if point == "before" {
        (None, Some(listener))
    } else {
        drop(listener);
        (Some(start_proxy(dir, addr).await?), None)
    };
    let id = interrupt(dir, addr, point, barrier).await?;
    if point == "completed" || point == "before" {
        if let Some(child) = &mut proxy {
            child.kill().await?;
        }
        proxy = Some(start_proxy(dir, addr).await?);
    }
    let duplicate = duplicate(dir, point, addr, id).await?;
    resume(dir, point).await?;
    verify_replay(duplicate).await?;
    if let Some(child) = &mut proxy {
        child.kill().await?;
    }
    Ok(())
}

async fn verify_replay(duplicate: Option<reqwest::Response>) -> TestResult<()> {
    if let Some(response) = duplicate {
        let body = response.text().await?;
        assert_eq!(body.matches("\"type\":\"done\"").count(), 1);
        assert!(!body.contains("tool_call"));
    }
    Ok(())
}

async fn duplicate(
    dir: &Path,
    point: &str,
    addr: SocketAddr,
    id: String,
) -> TestResult<Option<reqwest::Response>> {
    if point == "before" {
        return Ok(None);
    }
    let body = json!({"operation_id":id,"session_id":"s","turn_id":1,"prompt":"side effect","harness":harness(dir)});
    let response = reqwest::Client::new()
        .post(format!("http://{addr}/v1/turns/stream"))
        .bearer_auth("fixture")
        .header("content-type", "application/json")
        .body(body.to_string())
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    Ok(Some(response))
}

#[tokio::test]
#[ignore = "set NACHO_TEST_PROXY to the compiled proxy binary"]
async fn real_proxy_sqlite_restart() -> TestResult<()> {
    if let Some(dir) = std::env::var_os("NACHO_TEST_DB_DIR") {
        let kernel = setup(Path::new(&dir), std::env::var("NACHO_TEST_ADDR")?.parse()?).await?;
        let request = json!({"session_id":"s","prompt":"side effect","model_config":{"provider":"acp:receipt-cli","model":"receipt-cli"}});
        let result: TurnRes = call_json(&kernel, services::LOOP, "run_turn", &request).await?;
        return Err(format!("premature completion: {result:?}").into());
    }
    for point in ["before", "accepted", "executed", "completed"] {
        let dir = pr4_temp_db_path();
        let result = timeout(Duration::from_secs(20), exercise(&dir, point)).await;
        std::fs::remove_dir_all(&dir)?;
        result??;
        println!("verified reset at {point}");
    }
    Ok(())
}
