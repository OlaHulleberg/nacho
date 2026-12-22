use super::*;

#[cfg(unix)]
#[test]
fn migrates_only_legacy_installs_and_preserves_user_data() -> std::io::Result<()> {
    let status = std::process::Command::new("sh")
        .env_clear()
        .env(
            "INSTALL",
            INSTALL.replace("/usr/local/bin", r#""$HOME/system/bin""#),
        )
        .args(["-ec", include_str!("../tests/migration.sh")])
        .status()?;
    assert!(status.success());
    Ok(())
}
