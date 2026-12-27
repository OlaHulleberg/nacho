use super::*;
use nacho_contracts::github::GithubCloudRepoPolicy;

struct Editor<'a> {
    view: &'a GithubCloudAccountView,
    repo: Option<&'a GithubCloudRepoPolicy>,
    id: String,
}

pub(super) fn group(view: &GithubCloudAccountView) -> UiNode {
    let count = view.repo_policies.len();
    let title = if count == 0 {
        "Repository rules".to_owned()
    } else {
        format!("Repository rules ({count})")
    };
    let mut rows = vec![inset(vec![
        bold(&title),
        text(
            "Override access for specific repositories.",
            TextSize::Xs,
            UiTone::Muted,
        ),
    ])];
    if count == 0 {
        rows.push(inset(vec![text(
            "All repositories use your default access.",
            TextSize::Sm,
            UiTone::Muted,
        )]));
    }
    let prefix = format!(
        "github-rule-{}-{}",
        view.credential_generation, view.policy_revision
    );
    for (index, repo) in view
        .repo_policies
        .iter()
        .map(Some)
        .chain([None])
        .enumerate()
    {
        rows.push(UiNode::Divider);
        let editor = Editor {
            view,
            repo,
            id: format!("{prefix}-{index}"),
        };
        rows.push(inset(vec![editor.render()]));
    }
    section(rows)
}

impl Editor<'_> {
    fn name(&self) -> Option<String> {
        self.repo.map(|r| format!("{}/{}", r.owner, r.repo))
    }

    fn render(&self) -> UiNode {
        let mut children = Vec::new();
        if self.repo.is_none() {
            children.push(self.input("repository", "owner/repository", String::new()));
        }
        children.push(self.branches());
        children.push(self.controls());
        let subtitle = self.repo.map(|r| {
            let mut parts = vec![
                r.access
                    .map(policy::cloud_policy_label)
                    .unwrap_or("Use default")
                    .to_owned(),
            ];
            if !r.protected_branches.is_empty() {
                parts.push(format!("Protected · {}", r.protected_branches.join(", ")));
            }
            if !r.allowed_branch_prefixes.is_empty() {
                parts.push(format!(
                    "Prefixes · {}",
                    r.allowed_branch_prefixes.join(", ")
                ));
            }
            if r.allow_tags {
                parts.push("Tags allowed".to_owned());
            }
            if r.allow_delete {
                parts.push("Deletes allowed".to_owned());
            }
            parts.join(" · ")
        });
        UiNode::Collapsible {
            id: self.id.clone(),
            title: self.name().unwrap_or_else(|| "Add repository".to_owned()),
            subtitle,
            trailing: self.repo.map(|_| "Edit".to_owned()),
            icon: Some(
                if self.repo.is_some() {
                    "git-branch"
                } else {
                    "plus"
                }
                .to_owned(),
            ),
            tone: UiTone::Default,
            default_open: false,
            live: false,
            children: vec![column(10, children)],
        }
    }

    fn input(&self, key: &str, placeholder: &str, value: String) -> UiNode {
        UiNode::TextInput {
            field_id: format!("{}-{key}", self.id),
            placeholder: placeholder.to_owned(),
            value,
            icon: None,
            shortcut_hint: None,
            masked: false,
            service: services::GITHUB.to_owned(),
            plugin_id: ID.to_owned(),
            submit_action: None,
        }
    }

    fn branches(&self) -> UiNode {
        let protected = self
            .repo
            .map(|r| r.protected_branches.join(", "))
            .unwrap_or_default();
        let prefixes = self
            .repo
            .map(|r| r.allowed_branch_prefixes.join(", "))
            .unwrap_or_default();
        column(
            6,
            vec![
                line(vec![
                    grow(vec![
                        text("Protected branches", TextSize::Xs, UiTone::Muted),
                        self.input("protected", "main, release", protected),
                    ]),
                    grow(vec![
                        text("Allowed branch prefixes", TextSize::Xs, UiTone::Muted),
                        self.input("prefixes", "feat/, fix/", prefixes),
                    ]),
                ]),
                text(
                    "Separate names with commas. Saving a rule clears remembered approvals.",
                    TextSize::Xs,
                    UiTone::Muted,
                ),
            ],
        )
    }

    fn controls(&self) -> UiNode {
        let mut children = vec![bold("Save as")];
        for access in [
            GithubCloudWritePolicy::ReadOnly,
            GithubCloudWritePolicy::Ask,
            GithubCloudWritePolicy::FullAccess,
        ] {
            children.push(self.button(Some(access)));
        }
        if self.repo.is_some() {
            children.push(UiNode::Spacer);
            children.push(self.button(None));
        }
        UiNode::Row { gap: 8, children }
    }

    fn button(&self, access: Option<GithubCloudWritePolicy>) -> UiNode {
        let (action, label) = match access {
            Some(level) => ("set_repo_policy", policy::cloud_policy_label(level)),
            None => ("delete_repo_policy", "Remove"),
        };
        let (variant, symbol, tip) = match access {
            Some(value) if Some(value) == self.repo.and_then(|r| r.access) => (
                ButtonVariant::Primary,
                Some("check"),
                "Save branch rules with the current access level",
            ),
            Some(_) => (
                ButtonVariant::Secondary,
                None,
                "Save this rule with the selected access level",
            ),
            None => (
                ButtonVariant::Ghost,
                Some("trash-2"),
                "Remove this rule and use the default access level",
            ),
        };
        let mut field_ids = Vec::new();
        if access.is_some() {
            if self.repo.is_none() {
                field_ids.push(format!("{}-repository", self.id));
            }
            field_ids.extend([
                format!("{}-protected", self.id),
                format!("{}-prefixes", self.id),
            ]);
        }
        UiNode::ActionButton {
            hold_menu: Vec::new(),
            id: format!(
                "{}-{}",
                self.id,
                access.map(|a| a.as_str()).unwrap_or("delete")
            ),
            label: Some(label.to_owned()),
            icon: symbol.map(str::to_owned),
            tooltip: Some(tip.to_owned()),
            variant,
            service: services::GITHUB.to_owned(),
            plugin_id: ID.to_owned(),
            action_id: format!("cloud_{action}"),
            payload: json!({
                "form_id": self.id, "repository": self.name(), "access": access,
                "expected_generation": self.view.credential_generation,
                "expected_policy_revision": self.view.policy_revision
            }),
            field_ids,
            disabled: false,
            loading: false,
        }
    }
}
