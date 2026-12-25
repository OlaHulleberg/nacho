use std::collections::BTreeMap;

use nacho_contracts::agent::{ExternalSteerReq, FollowUpApplyReq, FollowUpMode, FollowUpOp};
use nacho_contracts::decision::{
    DecisionInput, DecisionKind, DecisionRecord, DecisionStatus, DecisionToolBinding,
    ExternalQuestion, QuestionDelivery,
};
use nacho_contracts::services;
use serde::Deserialize;

use crate::host::{Host, HostError, call_json, call_void};
use crate::{ask, resolve};

#[derive(Deserialize)]
pub(crate) struct Input {
    session_id: String,
    event: Event,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Event {
    Question(ExternalQuestion),
    QuestionClosed { id: String, turn_id: u64 },
}

pub(crate) async fn receive(host: &impl Host, input: Input) -> Result<(), HostError> {
    let sid = input.session_id;
    match input.event {
        Event::Question(question) => {
            if !question.id.starts_with("question-") || question.id.len() > 128 {
                return Err(HostError::new("invalid_question", "Invalid question id"));
            }
            ask::external(host, sid, question).await?;
        }
        Event::QuestionClosed { id, turn_id } => {
            if let Some(old) = resolve::load_record(host, &id).await?
                && old.status == DecisionStatus::Pending
                && old.request.session_id == sid
                && old
                    .request
                    .tool
                    .as_ref()
                    .is_some_and(|tool| tool.question.is_some() && tool.turn_id == Some(turn_id))
            {
                let mut closed = old.clone();
                closed.status = DecisionStatus::Cancelled;
                resolve::save_update(host, &old, &closed).await?;
                resolve::emit_record_updated(host, &closed).await;
            }
        }
    }
    Ok(())
}

pub(crate) async fn deliver(
    host: &impl Host,
    record: &DecisionRecord,
    tool: &DecisionToolBinding,
    mode: QuestionDelivery,
) -> Result<(), HostError> {
    match record.status {
        DecisionStatus::Resolved => {}
        DecisionStatus::Cancelled | DecisionStatus::Rejected
            if mode == QuestionDelivery::Blocking =>
        {
            return reply(host, tool, BTreeMap::new()).await;
        }
        _ => return Ok(()),
    }
    let DecisionKind::Questionnaire { steps, .. } = &record.request.kind else {
        return Err(HostError::new(
            "invalid_question",
            "Expected a questionnaire",
        ));
    };
    let mut answers = BTreeMap::new();
    let mut lines = Vec::new();
    for step in steps {
        let answer = record
            .answers
            .iter()
            .find(|a| a.step_id == step.id)
            .ok_or_else(|| HostError::new("missing_answer", "Missing answer"))?;
        let label = match &step.input {
            DecisionInput::SingleChoice { options, .. } => options
                .iter()
                .find(|o| answer.selected.contains(&o.id))
                .map(|o| &o.label),
            _ => None,
        };
        let text = label
            .or(answer.text.as_ref())
            .ok_or_else(|| HostError::new("missing_answer", "Missing answer"))?;
        lines.push(if steps.len() == 1 {
            text.clone()
        } else {
            format!("{}: {text}", step.title)
        });
        answers.insert(step.id.clone(), text.clone());
    }
    match mode {
        QuestionDelivery::FollowUp => {
            let req = FollowUpApplyReq {
                session_id: tool.session_id.clone(),
                op: FollowUpOp::Add {
                    id: Some(record.id.clone()),
                    mode: FollowUpMode::Steer,
                    content: lines.join("\n"),
                    images: Vec::new(),
                    audio: Vec::new(),
                    attachments: Vec::new(),
                },
            };
            call_void(host, services::LOOP, "followups_apply", &req).await
        }
        QuestionDelivery::Blocking => reply(host, tool, answers).await,
    }
}

async fn reply(
    host: &impl Host,
    tool: &DecisionToolBinding,
    answers: BTreeMap<String, String>,
) -> Result<(), HostError> {
    let req = ExternalSteerReq {
        id: tool.call_id.clone(),
        session_id: tool.session_id.clone(),
        turn_id: tool
            .turn_id
            .ok_or_else(|| HostError::new("missing_turn", "Missing turn"))?,
        prompt: String::new(),
        images: Vec::new(),
        answers: Some(answers),
    };
    let res: serde_json::Value = call_json(host, services::ACP_REMOTE, "steer_external_turn", &req).await?;
    if res["accepted"] != true {
        return Err(HostError::new(
            "question_closed",
            "The agent is no longer waiting",
        ));
    }
    Ok(())
}
