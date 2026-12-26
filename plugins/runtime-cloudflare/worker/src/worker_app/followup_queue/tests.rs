use super::*;
use nacho_contracts::agent::{FollowUpApplyRes, FollowUpOp};
use nacho_durable_loop::followups::Target;
use rusqlite::{Connection, params_from_iter};

impl Database for Connection {
    fn exec(&self, query: &str, args: &[&str]) -> Result<Vec<String>> {
        let mut stmt = self.prepare(query).map_err(error)?;
        stmt.query_map(params_from_iter(args), |row| row.get(0))
            .map_err(error)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(error)
    }
}

fn queue() -> FollowupQueue<Connection> {
    let db = Connection::open_in_memory().unwrap();
    db.exec("CREATE TABLE kv(namespace,key,value)", &[])
        .unwrap();
    FollowupQueue::new(db).unwrap()
}
fn apply(q: &mut FollowupQueue<Connection>, op: &str) -> FollowUpApplyRes {
    let mut state = q.state("s").unwrap().clone();
    let result = state
        .apply("s", decode(op).unwrap(), &Target::Other)
        .unwrap();
    state.rev = result.rev;
    q.save("s", state).unwrap();
    q.hot.clear();
    assert_eq!(q.state("s").unwrap().items, result.items);
    result
}
#[test]
fn migrates_once_and_persists_order_and_take() {
    let mut q = queue();
    q.db.exec(
        "INSERT INTO kv VALUES('loop_followups','s',?)",
        &[r#"{"items":[{"id":"a","mode":"hold","content":"legacy"}],"paused":true}"#],
    )
    .unwrap();
    let add = r#"{"op":"add","id":"b","mode":"queue","content":"next"}"#;
    let first = apply(&mut q, add);
    assert!(first.paused);
    assert_eq!(apply(&mut q, add).rev, first.rev);
    let front = apply(&mut q, r#"{"op":"set_mode","id":"b","mode":"interrupt"}"#);
    assert!(!front.paused);
    assert!(front.rev > first.rev);
    assert_eq!(front.items[0].id, "b");
    apply(&mut q, r#"{"op":"move","id":"a","before_id":"b"}"#);
    let taken = apply(&mut q, r#"{"op":"take","id":"a"}"#);
    assert_eq!(taken.removed.unwrap().content, "legacy");
    assert!(
        apply(&mut q, r#"{"op":"remove","id":"b"}"#)
            .items
            .is_empty()
    );
    apply(&mut q, add);
    assert!(apply(&mut q, r#"{"op":"clear"}"#).items.is_empty());
}
#[test]
fn in_flight_claim_survives_reopen() {
    let mut q = queue();
    let mut state = q.state("s").unwrap().clone();
    let op = decode(r#"{"op":"add","id":"a","mode":"steer","content":"go"}"#).unwrap();
    state
        .apply(
            "s",
            op,
            &Target::External {
                service: "ext".into(),
                turn_id: 3,
                vision: true,
            },
        )
        .unwrap();
    q.save("s", state).unwrap();
    q.hot.clear();
    let mut state = q.state("s").unwrap().clone();
    assert_eq!(
        state
            .apply("s", FollowUpOp::Take { id: "a".into() }, &Target::Other)
            .unwrap_err()
            .code,
        "already_sent"
    );
}

#[test]
fn settlement_and_late_delivery_survive_rehydration() {
    use nacho_contracts::agent::{FollowUpDelivery, InputDelivery};
    let mut q = queue();
    let mut state = q.state("s").unwrap().clone();
    let op = decode(r#"{"op":"add","id":"a","mode":"steer","content":"go"}"#).unwrap();
    let target = |turn_id| Target::External {
        service: "ext".into(),
        turn_id,
        vision: true,
    };
    state.apply("s", op, &target(1)).unwrap();
    assert!(state.settle_turn(1));
    assert!(state.runnable());
    assert_eq!(state.items[0].delivery, FollowUpDelivery::Waiting);
    q.save("s", state).unwrap();
    q.hot.clear();
    let mut state = q.state("s").unwrap().clone();
    let mut claimed = state.clone();
    let receipt = InputDelivery {
        session_id: "s".into(),
        id: "a".into(),
        turn_id: 1,
        delivered: true,
    };
    claimed
        .apply(
            "s",
            decode(r#"{"op":"set_mode","id":"a","mode":"steer"}"#).unwrap(),
            &target(2),
        )
        .unwrap();
    assert!(claimed.receipt(&receipt).unwrap().is_none());
    assert_eq!(claimed.in_flight["a"], 2);
    assert!(state.receipt(&receipt).unwrap().is_some());
    q.save("s", state).unwrap();
    q.hot.clear();
    let restored = q.state("s").unwrap();
    assert!(restored.items.is_empty());
    assert_eq!(restored.recorded[0].1.content, "go");
}

#[test]
fn metadata_mutations_leave_media_in_place() {
    let mut q = queue();
    apply(
        &mut q,
        r#"{"op":"add","id":"a","mode":"queue","content":"old"}"#,
    );
    let edited = apply(
        &mut q,
        r#"{"op":"edit","id":"a","content":"new","images":[{"id":"im","name":"img.png","mime_type":"image/png","size_bytes":3,"data_base64":"AAAA"}]}"#,
    );
    apply(
        &mut q,
        r#"{"op":"add","id":"b","mode":"queue","content":"other"}"#,
    );
    q.db.execute_batch("CREATE TRIGGER immutable BEFORE INSERT ON followup_bodies BEGIN SELECT RAISE(ABORT,'body rewritten'); END;").unwrap();
    apply(&mut q, r#"{"op":"move","id":"b","before_id":"a"}"#);
    apply(&mut q, r#"{"op":"set_mode","id":"a","mode":"hold"}"#);
    let taken = apply(&mut q, r#"{"op":"take","id":"a"}"#);
    assert_eq!(taken.removed.unwrap().images, edited.items[0].images);
}
