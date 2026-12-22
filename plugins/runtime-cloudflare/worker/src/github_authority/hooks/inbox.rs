use super::*;

pub(crate) enum Delivery {
    Complete(u16),
    Forward(webhook::Request),
}

fn expire(db: &Db) -> Result<()> {
    db.exec(
        "DELETE FROM github_hook_inbox WHERE created_ms < ?",
        vec![(service::now_ms() - 86_400_000).into()],
    )
}

fn queue(db: &Db, req: &webhook::Request) -> Result<Delivery> {
    expire(db)?;
    let queued = db.rows(
        "SELECT delivery FROM github_hook_inbox WHERE hook=?",
        vec![req.id.as_str().into()],
    )?;
    if queued.iter().any(|row| row["delivery"] == req.delivery) {
        return Ok(Delivery::Complete(204));
    }
    if queued.len() >= 32 {
        return Ok(Delivery::Complete(429));
    }
    db.exec(
        "INSERT INTO github_hook_inbox(hook,delivery,event,body,created_ms) VALUES(?,?,?,?,?)",
        vec![
            req.id.as_str().into(),
            req.delivery.as_str().into(),
            req.event.as_str().into(),
            req.body.as_str().into(),
            service::now_ms().into(),
        ],
    )?;
    Ok(Delivery::Complete(202))
}

fn current(db: &Db, hook: &Hook) -> Result<bool> {
    let account = db.load()?;
    Ok(account.connected && account.credential_generation == hook.generation && hook.active)
}

pub(crate) fn accept(
    db: &Db,
    route: &str,
    header: impl Fn(&str) -> Option<String>,
    body: Vec<u8>,
) -> Result<Delivery> {
    if body.len() > webhook::MAX_BYTES {
        return Ok(Delivery::Complete(413));
    }
    let Some(hook) = Hook::load(
        db,
        "SELECT record FROM github_managed_hooks WHERE route=?",
        route,
    )?
    else {
        return Ok(Delivery::Complete(404));
    };
    let signature = header("x-hub-signature-256").unwrap_or_default();
    if !nacho_github::webhook::matches_signature(&hook.secret, &signature, &body) {
        return Ok(Delivery::Complete(401));
    }
    let event = header("x-github-event").unwrap_or_default();
    let delivery = header("x-github-delivery").unwrap_or_default();
    if !webhook::valid_event(&event) || !webhook::valid_delivery(&delivery) {
        return Ok(Delivery::Complete(400));
    }
    if event == "ping" {
        return Ok(Delivery::Complete(204));
    }
    if !current(db, &hook)? {
        return Ok(Delivery::Complete(410));
    }
    let Ok(body) = String::from_utf8(body) else {
        return Ok(Delivery::Complete(400));
    };
    let req = webhook::Request {
        session: hook.session,
        id: hook.id,
        delivery,
        event,
        body,
    };
    if hook.device.is_some() {
        queue(db, &req)
    } else {
        Ok(Delivery::Forward(req))
    }
}

pub(crate) fn pull(db: &Db, input: Value, device: &str) -> Result<Value> {
    let id = input["id"].as_str().ok_or_else(invalid)?;
    let hook = Hook::by_id(db, id)?.ok_or_else(conflict)?;
    if hook.device.as_deref() != Some(device)
        || input["session"] != hook.session
        || !current(db, &hook)?
    {
        return Err(conflict());
    }
    expire(db)?;
    if let Some(ack) = input["ack"].as_str() {
        db.exec(
            "DELETE FROM github_hook_inbox WHERE hook=? AND receipt=?",
            vec![id.into(), ack.into()],
        )?;
        return Ok(json!({"ok":true}));
    }
    let rows = db.rows(
        "SELECT CAST(receipt AS TEXT) AS receipt,delivery,event,body
                        FROM github_hook_inbox WHERE hook=? ORDER BY receipt LIMIT 1",
        vec![id.into()],
    )?;
    let Some(row) = rows.first() else {
        return Ok(json!({"request":null}));
    };
    Ok(json!({
        "receipt":row["receipt"],
        "request":{"session":hook.session, "id":id, "delivery":row["delivery"], "event":row["event"], "body":row["body"]}
    }))
}
