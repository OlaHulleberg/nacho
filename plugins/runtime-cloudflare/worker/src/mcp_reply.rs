use nacho_contracts::tools::InvokeToolRes;
use serde_json::{Value, json};

pub(crate) fn standard_tool_structured(res: &InvokeToolRes, ok: bool) -> Value {
    let mut structured = json!({"ok": ok, "summary": res.summary});
    if let Some(code) = res.exit_code {
        structured["exit_code"] = json!(code);
    }
    if let Some(backend) = &res.backend_used {
        structured["backend_used"] = json!(backend);
    }
    if let Some(pending) = &res.pending {
        structured["pending"] = json!(pending);
    }
    structured
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn omits_absent_fields_and_output() -> Result<(), serde_json::Error> {
        let res = serde_json::from_value(json!({"ok":true,"summary":"done","output":"text"}))?;
        assert_eq!(
            standard_tool_structured(&res, true),
            json!({"ok":true,"summary":"done"})
        );
        Ok(())
    }

    #[test]
    fn preserves_metadata_and_effective_status() -> Result<(), serde_json::Error> {
        let pending = json!({"request_id":"id","summary":"approve","detail":"info"});
        let res = serde_json::from_value(json!({"ok":true,"summary":"cmd","output":"text",
            "pending":pending,"exit_code":7,"backend_used":"container"}))?;
        assert_eq!(
            standard_tool_structured(&res, false),
            json!({"ok":false,"summary":"cmd",
            "pending":pending,"exit_code":7,"backend_used":"container"})
        );
        Ok(())
    }
}
