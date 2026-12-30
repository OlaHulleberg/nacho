use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::host::HostError;
use crate::schedule::{self, Trigger};

pub(crate) const KIND_SCHEDULE: &str = "schedule";
pub(crate) const KIND_MONITOR: &str = "monitor";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Status {
    Active,
    Paused,
    Done,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum Action {
    Program(crate::timer::Program),
    Prompt {
        prompt: String,
    },
    Code {
        code: String,
        #[serde(default = "default_language")]
        language: String,
        #[serde(default)]
        prompt: Option<String>,
    },
}

fn default_language() -> String {
    "js".to_owned()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Automation {
    #[serde(default = "nacho_contracts::session::default_zone_id")]
    pub zone_id: String,
    pub id: String,
    pub kind: String,
    pub name: String,
    pub target_session_id: String,
    pub trigger: Trigger,
    pub action: Action,
    pub status: Status,
    pub next_run_at_ms: Option<u64>,
    pub max_runs: Option<u64>,
    pub expires_at_ms: Option<u64>,
    pub run_count: u64,
    pub last_run_at_ms: Option<u64>,
    pub last_status: Option<String>,
    pub last_output: Option<String>,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
}

#[derive(Debug, Clone)]
pub(crate) struct CreateInput {
    pub kind: String,
    pub name: String,
    pub target_session_id: Option<String>,
    pub trigger: Trigger,
    pub action: Option<Action>,
    pub prompt: Option<String>,
    pub code: Option<String>,
    pub language: Option<String>,
    pub enabled: bool,
    pub max_runs: Option<u64>,
    pub expires_at_ms: Option<u64>,
}

impl CreateInput {
    pub(crate) fn build(
        self,
        caller_session_id: &str,
        id: String,
        now: u64,
    ) -> Result<Automation, HostError> {
        let name = self.name.trim().to_owned();
        if name.is_empty() {
            return Err(HostError::new("invalid_name", "name must not be empty"));
        }
        let target = self
            .target_session_id
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| caller_session_id.trim().to_owned());
        if target.is_empty() {
            return Err(HostError::new(
                "missing_target",
                "target_session_id is required outside a thread",
            ));
        }
        validate_limits(self.max_runs, self.expires_at_ms)?;
        let action = resolve_action(
            self.kind.as_str(),
            self.action,
            self.prompt,
            self.code,
            self.language,
        )?;
        let next_run_at_ms = schedule::first_run(&self.trigger, now);
        let status = if self.enabled && next_run_at_ms.is_some() {
            Status::Active
        } else if self.enabled {
            Status::Done
        } else {
            Status::Paused
        };
        Ok(Automation {
            zone_id: nacho_contracts::session::default_zone_id(),
            id,
            kind: self.kind,
            name,
            target_session_id: target,
            trigger: self.trigger,
            action,
            status,
            next_run_at_ms,
            max_runs: self.max_runs,
            expires_at_ms: self.expires_at_ms,
            run_count: 0,
            last_run_at_ms: None,
            last_status: None,
            last_output: None,
            created_at_ms: now,
            updated_at_ms: now,
        })
    }
}

fn resolve_action(
    kind: &str,
    explicit: Option<Action>,
    prompt: Option<String>,
    code: Option<String>,
    language: Option<String>,
) -> Result<Action, HostError> {
    if let Some(action) = explicit {
        return validate_action(action);
    }
    let prompt = prompt
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    let code = code
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    match (kind, prompt, code) {
        (KIND_MONITOR, prompt, Some(code)) => Ok(Action::Code {
            code,
            language: language.unwrap_or_else(default_language),
            prompt,
        }),
        (KIND_MONITOR, _, None) => Err(HostError::new(
            "missing_code",
            "monitors require code that prints when the model should be triggered",
        )),
        (_, Some(prompt), Some(code)) => Ok(Action::Code {
            code,
            language: language.unwrap_or_else(default_language),
            prompt: Some(prompt),
        }),
        (_, Some(prompt), None) => Ok(Action::Prompt { prompt }),
        (_, None, Some(code)) => Ok(Action::Code {
            code,
            language: language.unwrap_or_else(default_language),
            prompt: None,
        }),
        (_, None, None) => Err(HostError::new(
            "missing_action",
            "provide prompt or code",
        )),
    }
}

fn validate_action(action: Action) -> Result<Action, HostError> {
    match action {
        Action::Prompt { prompt } if prompt.trim().is_empty() => Err(HostError::new(
            "invalid_prompt",
            "prompt must not be empty",
        )),
        Action::Code { code, .. } if code.trim().is_empty() => Err(HostError::new(
            "invalid_code",
            "code must not be empty",
        )),
        other => Ok(other),
    }
}

pub(crate) fn validate_limits(
    max_runs: Option<u64>,
    expires_at_ms: Option<u64>,
) -> Result<(), HostError> {
    if max_runs == Some(0) {
        return Err(HostError::new(
            "invalid_max_runs",
            "max_runs must be positive",
        ));
    }
    if expires_at_ms == Some(0) {
        return Err(HostError::new(
            "invalid_expires",
            "expires_at_ms must be positive",
        ));
    }
    Ok(())
}

pub(crate) fn bounded_output(text: &str) -> String {
    let cleaned: String = text
        .chars()
        .map(|ch| {
            if ch.is_control() && ch != '\n' && ch != '\t' {
                ' '
            } else {
                ch
            }
        })
        .collect();
    if cleaned.chars().count() <= crate::manifest::MAX_OUTPUT_CHARS {
        return cleaned;
    }
    let truncated: String = cleaned
        .chars()
        .take(crate::manifest::MAX_OUTPUT_CHARS)
        .collect();
    format!("{truncated}…")
}

pub(crate) fn render_prompt(template: Option<&str>, name: &str, output: &str) -> String {
    let Some(template) = template.map(str::trim).filter(|value| !value.is_empty()) else {
        return format!(
            "Monitor \"{name}\" triggered. Output:\n{output}\n\nReview the output and continue as appropriate."
        );
    };
    let mut rendered = String::with_capacity(template.len() + output.len());
    let mut rest = template;
    while let Some(index) = rest.find('{') {
        rendered.push_str(&rest[..index]);
        let tail = &rest[index..];
        let Some((value, token_len)) = template_token(tail, name, output) else {
            rendered.push('{');
            rest = &tail[1..];
            continue;
        };
        rendered.push_str(value);
        rest = &tail[token_len..];
    }
    rendered.push_str(rest);
    rendered
}

fn template_token<'a>(tail: &'a str, name: &'a str, output: &'a str) -> Option<(&'a str, usize)> {
    for (token, value) in [
        ("{{name}}", name),
        ("{{output}}", output),
        ("{name}", name),
        ("{output}", output),
    ] {
        if tail.starts_with(token) {
            return Some((value, token.len()));
        }
    }
    None
}

#[derive(Debug, Clone, serde::Deserialize)]
pub(crate) struct UpdateInput {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub trigger: Option<Trigger>,
    #[serde(default)]
    pub prompt: Option<String>,
    #[serde(default)]
    pub code: Option<String>,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub max_runs: Option<u64>,
    #[serde(default)]
    pub expires_at_ms: Option<u64>,
    #[serde(default)]
    pub target_session_id: Option<String>,
}

pub(crate) fn apply_update(
    current: &mut Automation,
    input: UpdateInput,
    now: u64,
) -> Result<(), HostError> {
    if let Some(name) = input.name {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(HostError::new("invalid_name", "name must not be empty"));
        }
        current.name = trimmed.to_owned();
    }
    if let Some(trigger) = input.trigger {
        let first = schedule::first_run(&trigger, now).ok_or_else(|| {
            HostError::new("invalid_trigger", "trigger never produces a run time")
        })?;
        current.trigger = trigger;
        current.next_run_at_ms = Some(first);
        if current.status == Status::Done {
            current.status = Status::Active;
        }
    }
    apply_action_update(current, input.prompt, input.code, input.language)?;
    if let Some(target) = input.target_session_id {
        if target.trim().is_empty() {
            return Err(HostError::new(
                "invalid_target",
                "target_session_id must not be empty",
            ));
        }
        current.target_session_id = target.trim().to_owned();
    }
    validate_limits(input.max_runs, input.expires_at_ms)?;
    if let Some(max_runs) = input.max_runs {
        current.max_runs = Some(max_runs);
    }
    if let Some(expires) = input.expires_at_ms {
        current.expires_at_ms = Some(expires);
    }
    if let Some(enabled) = input.enabled {
        apply_enabled(current, enabled, now);
    }
    current.updated_at_ms = now;
    Ok(())
}

fn apply_action_update(
    current: &mut Automation,
    prompt: Option<String>,
    code: Option<String>,
    language: Option<String>,
) -> Result<(), HostError> {
    let new_prompt = match prompt {
        Some(value) => Some(validated_text(value, "invalid_prompt", "prompt must not be empty")?),
        None => None,
    };
    let new_code = match code {
        Some(value) => Some(validated_text(value, "invalid_code", "code must not be empty")?),
        None => None,
    };
    let new_language = match language {
        Some(value) => Some(validated_text(
            value,
            "invalid_language",
            "language must not be empty",
        )?),
        None => None,
    };
    if let Some(new_prompt) = new_prompt {
        match &mut current.action {
            Action::Prompt { prompt } | Action::Code { prompt: Some(prompt), .. } => {
                *prompt = new_prompt;
            }
            Action::Code { prompt, .. } => *prompt = Some(new_prompt),
            Action::Program(_) => {
                return Err(HostError::new("invalid_prompt", "Timers never prompt implicitly"));
            }
        }
    }
    if let Some(new_code) = new_code {
        match &mut current.action {
            Action::Code {
                code,
                language,
                ..
            } => {
                *code = new_code;
                if let Some(new_lang) = new_language {
                    *language = new_lang;
                }
            }
            Action::Program(program) => program.code = new_code,
            Action::Prompt { prompt } => {
                let prompt_value = prompt.trim().to_owned();
                current.action = Action::Code {
                    code: new_code,
                    language: new_language.unwrap_or_else(default_language),
                    prompt: (!prompt_value.is_empty()).then_some(prompt_value),
                };
            }
        }
    } else if let Some(language) = new_language
        && let Action::Code {
            language: existing,
            ..
        } = &mut current.action
    {
        *existing = language;
    }
    Ok(())
}

fn validated_text(
    value: String,
    code: &str,
    message: &str,
) -> Result<String, HostError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(HostError::new(code, message));
    }
    Ok(trimmed.to_owned())
}

fn apply_enabled(current: &mut Automation, enabled: bool, now: u64) {
    if !enabled {
        current.status = Status::Paused;
        return;
    }
    if current.next_run_at_ms.is_none() {
        current.next_run_at_ms = schedule::first_run(&current.trigger, now);
    }
    current.status = if current.next_run_at_ms.is_some() {
        Status::Active
    } else {
        Status::Done
    };
}

pub(crate) fn advance_after_run(automation: &mut Automation, now: u64, include_schedule: bool) {
    automation.updated_at_ms = now;
    automation.run_count = automation.run_count.saturating_add(1);
    if !include_schedule {
        return;
    }
    if automation
        .max_runs
        .is_some_and(|limit| automation.run_count >= limit)
    {
        automation.status = Status::Done;
        automation.next_run_at_ms = None;
        return;
    }
    let next = schedule::next_run(&automation.trigger, automation.next_run_at_ms, now);
    let expired = automation.expires_at_ms.is_some_and(|expires| {
        expires <= now || next.is_some_and(|at| at > expires)
    });
    if expired || next.is_none() {
        automation.status = Status::Done;
        automation.next_run_at_ms = None;
        return;
    }
    automation.next_run_at_ms = next;
}

pub(crate) fn resume(automation: &mut Automation, now: u64) {
    if automation.status == Status::Paused {
        automation.status = Status::Active;
        if automation.next_run_at_ms.is_none() {
            automation.next_run_at_ms = schedule::first_run(&automation.trigger, now);
        }
        if automation.next_run_at_ms.is_none() {
            automation.status = Status::Done;
        }
        automation.updated_at_ms = now;
    }
}

pub(crate) fn public_view(automation: &Automation) -> Value {
    serde_json::to_value(automation).unwrap_or(Value::Null)
}
