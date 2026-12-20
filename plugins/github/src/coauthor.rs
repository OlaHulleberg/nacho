use nacho_contracts::github::{GithubConfig, NACHO_COAUTHOR_TRAILER};

pub(crate) fn message_with_coauthor(cfg: &GithubConfig, message: &str) -> String {
    let trimmed = message.trim();
    if !cfg.coauthor_commits || has_coauthor_trailer(trimmed) {
        return trimmed.to_owned();
    }
    format!("{trimmed}\n\n{NACHO_COAUTHOR_TRAILER}")
}

fn has_coauthor_trailer(message: &str) -> bool {
    message
        .lines()
        .any(|line| line.trim().eq_ignore_ascii_case(NACHO_COAUTHOR_TRAILER))
}

#[cfg(test)]
mod tests {
    use super::*;
    use nacho_contracts::github::GithubAuthMode;

    fn config(coauthor_commits: bool) -> GithubConfig {
        GithubConfig {
            token: String::new(),
            auth_mode: GithubAuthMode::Token,
            account: None,
            app_id: None,
            installation_id: None,
            api_base: None,
            credential_generation: None,
            policy_revision: None,
            coauthor_commits,
        }
    }

    #[test]
    fn appends_trailer_by_default_and_deduplicates() {
        let cfg = config(true);
        assert_eq!(
            message_with_coauthor(&cfg, "Update files"),
            format!("Update files\n\n{NACHO_COAUTHOR_TRAILER}")
        );
        let once = message_with_coauthor(&cfg, "Update files");
        assert_eq!(message_with_coauthor(&cfg, &once), once);
    }

    #[test]
    fn omits_trailer_when_disabled() {
        assert_eq!(
            message_with_coauthor(&config(false), "Update files"),
            "Update files"
        );
    }
}
