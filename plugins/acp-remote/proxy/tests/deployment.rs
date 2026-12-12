#[cfg(target_os = "linux")]
#[test]
fn supervised_proxy_survives_kill_resume_and_failed_activation() -> std::io::Result<()> {
    let result = std::process::Command::new("python3")
        .args([
            "-I",
            "../../acp-host-boat/tests/deployment.py",
            "SupervisorTests",
        ])
        .env("NACHO_E2E_PROXY_BIN", env!("CARGO_BIN_EXE_nacho-acp-proxy"))
        .status()?;
    assert!(result.success());
    Ok(())
}
