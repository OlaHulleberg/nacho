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
