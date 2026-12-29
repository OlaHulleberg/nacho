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

