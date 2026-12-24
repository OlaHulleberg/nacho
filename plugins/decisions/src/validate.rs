use std::collections::BTreeSet;

use nacho_contracts::decision::{
    DecisionAction, DecisionInput, DecisionKind, DecisionOption, DecisionRequest, DecisionStep,
};

use crate::host::HostError;

pub(crate) fn validate_request(request: &DecisionRequest) -> Result<(), HostError> {
    require_text("session_id", &request.session_id)?;
    require_text("title", &request.title)?;
    validate_kind(&request.kind)?;
    validate_handler(request)?;
    Ok(())
}

fn validate_handler(request: &DecisionRequest) -> Result<(), HostError> {
    if request.handler.is_none() {
        return Ok(());
    }
    if request.handler.service.as_deref().is_none_or(str::is_empty)
        || request.handler.method.trim().is_empty()
    {
        return Err(HostError::new(
            "invalid_argument",
            "decision handler requires service and method",
        ));
    }
    Ok(())
}

fn validate_kind(kind: &DecisionKind) -> Result<(), HostError> {
    match kind {
        DecisionKind::Approval { actions } => validate_actions(actions),
        DecisionKind::Questionnaire { steps, .. } => validate_steps(steps),
    }
}

fn validate_actions(actions: &[DecisionAction]) -> Result<(), HostError> {
    if actions.is_empty() {
        return Err(HostError::new(
            "invalid_argument",
            "approval decisions require at least one action",
        ));
    }
    let mut ids = BTreeSet::new();
    for action in actions {
        require_text("action.id", &action.id)?;
        require_text("action.label", &action.label)?;
        if let Some(parent) = &action.menu_for
            && (action.ui_action.is_some()
                || !actions.iter().any(|a| {
                    a.id == *parent
                        && a.menu_for.is_none()
                        && a.style == nacho_contracts::decision::DecisionActionStyle::Primary
                }))
        {
            return Err(HostError::new(
                "invalid_argument",
                "Menu actions must resolve a decision and reference a primary button.",
            ));
        }
        if !ids.insert(action.id.as_str()) {
            return Err(HostError::new(
                "invalid_argument",
                format!("duplicate action id `{}`", action.id),
            ));
        }
    }
    Ok(())
}

fn validate_steps(steps: &[DecisionStep]) -> Result<(), HostError> {
    if steps.is_empty() {
        return Err(HostError::new(
            "invalid_argument",
            "questionnaire decisions require at least one step",
        ));
    }
    let mut ids = BTreeSet::new();
    for step in steps {
        require_text("step.id", &step.id)?;
        require_text("step.title", &step.title)?;
        if !ids.insert(step.id.as_str()) {
            return Err(HostError::new(
                "invalid_argument",
                format!("duplicate step id `{}`", step.id),
            ));
        }
        validate_input(&step.input)?;
    }
    Ok(())
}

fn validate_input(input: &DecisionInput) -> Result<(), HostError> {
    match input {
        DecisionInput::SingleChoice { options, .. } => validate_options(options, 1),
        DecisionInput::MultiChoice {
            options, min, max, ..
        } => {
            validate_options(options, 0)?;
            if let (Some(min), Some(max)) = (*min, *max)
                && min > max
            {
                return Err(HostError::new(
                    "invalid_argument",
                    "multichoice min cannot exceed max",
                ));
            }
            if min.is_some_and(|min| min as usize > options.len()) {
                return Err(HostError::new(
                    "invalid_argument",
                    "multichoice min exceeds option count",
                ));
            }
            if *max == Some(0) {
                return Err(HostError::new(
                    "invalid_argument",
                    "multichoice max must be greater than zero",
                ));
            }
            Ok(())
        }
        DecisionInput::Text { .. } => Ok(()),
    }
}

fn validate_options(options: &[DecisionOption], minimum: usize) -> Result<(), HostError> {
    if options.len() < minimum {
        return Err(HostError::new(
            "invalid_argument",
            "choice input requires options",
        ));
    }
    let mut ids = BTreeSet::new();
    for option in options {
        require_text("option.id", &option.id)?;
        require_text("option.label", &option.label)?;
        if !ids.insert(option.id.as_str()) {
            return Err(HostError::new(
                "invalid_argument",
                format!("duplicate option id `{}`", option.id),
            ));
        }
    }
    Ok(())
}

pub(crate) fn require_text(label: &str, value: &str) -> Result<(), HostError> {
    if value.trim().is_empty() {
        return Err(HostError::new(
            "invalid_argument",
            format!("{label} is required"),
        ));
    }
    Ok(())
}
