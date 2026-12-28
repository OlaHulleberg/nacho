use rhai::{Dynamic, Engine, Scope};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::host::HostError;

const MAX_PROMPT: usize = 16_384;
const MAX_CODE: usize = 8_192;

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Config {
    pub name: String,
    pub repository: String,
    pub events: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub include_self: bool,
    #[serde(default)]
    pub prompt: Option<String>,
    #[serde(default)]
    pub code: Option<String>,
    #[serde(default)]
    pub max_runs: Option<u64>,
    #[serde(default)]
    pub expires_at_ms: Option<u64>,
}

pub(super) fn invalid(message: impl Into<String>) -> HostError {
    HostError::new("invalid_listener", message)
}

pub(super) use crate::webhook::valid_event;

fn valid_selector(selector: &str) -> bool {
    let (event, action) = selector.split_once('.').unwrap_or((selector, "any"));
    valid_event(event) && valid_event(action) && event != "ping"
}

fn valid_repo(repo: &str) -> bool {
    repo.split_once('/').is_some_and(|(owner, name)| {
        [owner, name].iter().all(|part| {
            (1..=100).contains(&part.len())
                && !matches!(*part, "." | "..")
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        })
    })
}

fn engine() -> Engine {
    let mut engine = Engine::new();
    engine
        .set_max_operations(20_000)
        .set_max_variables(64)
        .set_max_expr_depths(32)
        .set_max_string_size(65_536)
        .set_max_array_size(4096)
        .set_max_map_size(1024)
        .disable_symbol("eval")
        .disable_symbol("print")
        .disable_symbol("debug")
        .on_print(|_| {})
        .on_debug(|_, _, _| {});
    engine
}

impl Config {
    pub(super) fn validate(&self, program: bool) -> Result<(), HostError> {
        if self.name.trim().is_empty() || self.name.len() > 160 || !valid_repo(&self.repository) {
            return Err(invalid("Provide a short name and repository owner/name"));
        }
        if !(1..=100).contains(&self.events.len()) || !self.events.iter().all(|s| valid_selector(s))
        {
            return Err(invalid(
                "Specify GitHub events like push or pull_request.opened",
            ));
        }
        crate::model::validate_limits(self.max_runs, self.expires_at_ms)?;
        if program {
            if self.prompt.is_some()
                || self
                    .code
                    .as_deref()
                    .is_none_or(|s| s.trim().is_empty() || s.len() > crate::program::MAX_CODE_BYTES)
            {
                return Err(invalid("Provide 1–32768 bytes of JavaScript and no prompt"));
            }
            return Ok(());
        }
        if self.prompt.is_none() && self.code.is_none() {
            return Err(invalid("Provide a prompt or code that returns a prompt"));
        }
        if let Some(prompt) = &self.prompt {
            check_prompt(prompt)?;
            render(prompt, "", &Value::Null, "")?;
        }
        if let Some(code) = &self.code {
            if code.trim().is_empty() || code.len() > MAX_CODE {
                return Err(invalid("Expected 1–8192 bytes of Rhai code"));
            }
            let _ = engine()
                .compile(code)
                .map_err(|error| invalid(error.to_string()))?;
        }
        Ok(())
    }

    pub(super) async fn matches(
        &self,
        host: &impl super::Host,
        event: &str,
        payload: &Value,
    ) -> bool {
        let repo = string(&payload["repository"]["full_name"]);
        let action = string(&payload["action"]);
        let qualified = format!("{event}.{action}");
        let merged = event == "pull_request"
            && action == "closed"
            && payload["pull_request"]["merged"] == true;
        if !repo.eq_ignore_ascii_case(&self.repository)
            || !self
                .events
                .iter()
                .any(|e| e == event || e == &qualified || (merged && e == "pull_request.merged"))
        {
            return false;
        }
        let sender = string(&payload["sender"]["login"]);
        if self.include_self || sender.is_empty() {
            return true;
        }
        !host
            .call(super::services::GITHUB, "status", Value::Null)
            .await
            .is_ok_and(|status| {
                status["connected"] == true
                    && sender.eq_ignore_ascii_case(string(&status["account"]))
            })
    }

    pub(super) fn evaluate(
        &self,
        event: &str,
        payload: &Value,
    ) -> Result<Option<String>, HostError> {
        let output = if let Some(code) = &self.code {
            let Some(result) = run(code, event, payload)? else {
                return Ok(None);
            };
            result
        } else {
            String::new()
        };
        let prompt = match &self.prompt {
            Some(template) => render(template, event, payload, &output)?,
            None => output,
        };
        check_prompt(&prompt)?;
        Ok(Some(prompt))
    }
}

fn check_prompt(prompt: &str) -> Result<(), HostError> {
    if prompt.trim().is_empty() || prompt.len() > MAX_PROMPT {
        return Err(invalid("Expected a non-empty prompt up to 16384 bytes"));
    }
    Ok(())
}

fn string(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

fn run(code: &str, event: &str, payload: &Value) -> Result<Option<String>, HostError> {
    let data = rhai::serde::to_dynamic(payload).map_err(|_| invalid("Unsupported payload"))?;
    let mut scope = Scope::new();
    scope.push_constant("event", event.to_owned());
    scope.push_constant("action", string(&payload["action"]).to_owned());
    scope.push_constant("payload", data);
    let result = engine()
        .eval_with_scope::<Dynamic>(&mut scope, code)
        .map_err(|error| invalid(format!("Filter failed at {}", error.position())))?;
    if result.is_unit() || result.as_bool() == Ok(false) {
        return Ok(None);
    }
    if result.as_bool() == Ok(true) {
        return Ok(Some(String::new()));
    }
    let text = result
        .into_string()
        .map_err(|_| invalid("Return false, true or a string"))?;
    Ok((!text.trim().is_empty()).then_some(text))
}

fn render(template: &str, event: &str, payload: &Value, output: &str) -> Result<String, HostError> {
    let number = [
        &payload["number"],
        &payload["issue"]["number"],
        &payload["pull_request"]["number"],
    ]
    .into_iter()
    .find_map(Value::as_u64)
    .map(|n| n.to_string())
    .unwrap_or_default();
    let mut prompt = String::new();
    let mut rest = template;
    while let Some((before, tail)) = rest.split_once("{{") {
        let (key, after) = tail
            .split_once("}}")
            .ok_or_else(|| invalid("Unclosed placeholder"))?;
        let value = match key.trim() {
            "event" => event,
            "action" => string(&payload["action"]),
            "repository" => string(&payload["repository"]["full_name"]),
            "sender" => string(&payload["sender"]["login"]),
            "number" => &number,
            "ref" => string(&payload["ref"]),
            "after" => string(&payload["after"]),
            "output" => output,
            _ => return Err(invalid(format!("Unknown placeholder: {key}"))),
        };
        if prompt.len() + before.len() + value.len() > MAX_PROMPT {
            return Err(invalid("Rendered prompt too long"));
        }
        prompt.push_str(before);
        prompt.push_str(value);
        rest = after;
    }
    prompt.push_str(rest);
    Ok(prompt)
}
