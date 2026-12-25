use super::*;
use nacho_contracts::session::RemoteEventPage;
use serde_json::json;

struct Sessions;

impl FastSql for Sessions {
    fn read_kv_json(&self, _: &str, _: &str) -> Result<Option<Value>, KernelError> {
        unreachable!()
    }

    fn list_kv_json(&self, namespace: &str) -> Result<Vec<(String, Value)>, KernelError> {
        assert_eq!(namespace, "sessions");
        Ok(vec![
            ("root".into(), json!({"id":"root","title":"Root"})),
            (
                "child".into(),
                json!({"id":"child","title":"Child","parent_session_id":"root"}),
            ),
        ])
    }

    fn write_kv_json(&self, _: &str, _: &str, _: &Value) -> Result<(), KernelError> {
        unreachable!()
    }
}

fn poll() -> EventPoll {
    EventPoll {
        session_id: "root".into(),
        child: None,
        after_seq: 256,
        before_seq: None,
        limit: Some(256),
        max_bytes: None,
        may_have_children: true,
    }
}

#[test]
fn large_results_are_capped_by_byte_budget_and_set_has_more() -> Result<(), KernelError> {
    let payload = "a".repeat(1_500_000);
    let rows = (257..=512).map(|seq| {
        let data = if seq <= 259 {
            json!({"kind":"tool_result","payload":{"image":payload}}).to_string()
        } else {
            json!({"kind":"message","payload":seq}).to_string()
        };
        Ok(LogRow { seq, data })
    });
    let mut page = EventPage::new(Sessions, poll(), rows)?;
    let mut body = Vec::new();
    while !page.done {
        body.extend(page.chunk()?);
    }
    let result: RemoteEventPage = serde_json::from_slice(&body).map_err(serialization)?;
    assert!(result.has_more);
    assert!(result.children.is_empty());
    assert_eq!(result.events.len(), 3);
    for (i, event) in result.events.iter().enumerate() {
        assert_eq!(event.seq, 257 + i as u64);
        assert_eq!(event.session_id, "root");
        assert_eq!(event.payload["image"], payload);
    }
    Ok(())
}

#[test]
fn single_event_over_byte_budget_still_makes_progress() -> Result<(), KernelError> {
    let payload = "a".repeat(200_000);
    let rows = [257u64, 258].into_iter().map(|seq| {
        let data = json!({"kind":"tool_result","payload":{"image":payload}}).to_string();
        Ok(LogRow { seq, data })
    });
    let mut poll = poll();
    poll.max_bytes = Some(MIN_PAGE_BYTES);
    let mut page = EventPage::new(Sessions, poll, rows)?;
    let mut body = Vec::new();
    while !page.done {
        body.extend(page.chunk()?);
    }
    let result: RemoteEventPage = serde_json::from_slice(&body).map_err(serialization)?;
    assert!(result.has_more);
    assert_eq!(result.events.len(), 1);
    assert_eq!(result.events[0].seq, 257);
    Ok(())
}

#[test]
fn raw_event_streaming_preserves_escapes_and_fallbacks() -> Result<(), KernelError> {
    let rows = vec![
        Ok(LogRow {
            seq: 1,
            data: r#"{"kind":"quote\"kind","payload":{"nested":[1,true,"a\nb"]}}"#.into(),
        }),
        Ok(LogRow {
            seq: 2,
            data: r#"{"kind":null,"payload":42}"#.into(),
        }),
        Ok(LogRow {
            seq: 3,
            data: r#"{"kind":"no_payload"}"#.into(),
        }),
    ];
    let mut poll = poll();
    poll.session_id = "root\"id".into();
    poll.may_have_children = false;
    let mut page = EventPage::new(Sessions, poll, rows.into_iter())?;
    let mut body = Vec::new();
    while !page.done {
        body.extend(page.chunk()?);
    }
    let result: RemoteEventPage = serde_json::from_slice(&body).map_err(serialization)?;
    assert_eq!(result.events.len(), 3);
    assert_eq!(result.events[0].session_id, "root\"id");
    assert_eq!(result.events[0].kind, "quote\"kind");
    assert_eq!(result.events[0].payload, json!({"nested": [1, true, "a\nb"]}));
    assert_eq!(result.events[1].kind, "");
    assert_eq!(result.events[1].payload, json!(42));
    assert_eq!(result.events[2].kind, "no_payload");
    assert_eq!(result.events[2].payload, Value::Null);
    Ok(())
}

#[test]
fn only_short_root_pages_list_children() -> Result<(), KernelError> {
    for child in [None, Some("child".to_owned())] {
        let mut poll = poll();
        poll.may_have_children = child.is_none();
        poll.child = child;
        let data = json!({"kind":"tool_result","payload":"a".repeat(CHUNK_BYTES)}).to_string();
        let rows = std::iter::once(Ok(LogRow { seq: 257, data }));
        let mut page = EventPage::new(Sessions, poll, rows)?;
        let mut bytes = page.chunk()?;
        assert!(!page.done);
        bytes.extend(page.chunk()?);
        assert!(page.done);
        let result: RemoteEventPage = serde_json::from_slice(&bytes).map_err(serialization)?;
        assert!(!result.has_more);
        assert_eq!(result.events[0].session_id, page.poll.id());
        assert_eq!(
            result.children.len(),
            usize::from(page.poll.may_have_children)
        );
    }
    Ok(())
}

#[test]
fn replay_cursor_stops_at_the_original_tail() -> rusqlite::Result<()> {
    let db = rusqlite::Connection::open_in_memory()?;
    db.execute_batch(
        "CREATE TABLE logs (stream TEXT, seq INTEGER, data TEXT, PRIMARY KEY (stream, seq));
         INSERT INTO logs VALUES ('root',256,'{}'),('root',257,'{}'),('root',258,'{}'),('other',999,'{}');",
    )?;
    let mut query = db.prepare(READ_LOGS)?;
    let mut poll = poll();
    poll.limit = None;
    let mut rows = query.query_map(
        rusqlite::params![poll.id(), poll.after_seq as i64, poll.sql_limit()],
        |row| row.get::<_, i64>(0),
    )?;
    assert_eq!(rows.next().transpose()?, Some(257));
    db.execute("INSERT INTO logs VALUES ('root',259,'{}')", [])?;
    assert_eq!(rows.collect::<rusqlite::Result<Vec<_>>>()?, [258]);
    Ok(())
}

#[test]
fn device_window_is_exclusive_and_root_only() {
    let query = |before_seq, limit| {
        serde_json::from_value(json!({
            "session_id":"root","child":"other","after_seq":1,"before_seq":before_seq,
            "limit":limit,"max_bytes":10000000
        }))
        .unwrap()
    };
    assert!(EventPoll::device_history(query(None, 1)).is_err());
    assert!(EventPoll::device_history(query(Some(u64::MAX), 1)).is_err());
    let poll = EventPoll::device_history(query(Some(7), 500)).unwrap();
    assert_eq!(poll.id(), "root");
    assert!(!poll.may_have_children);
    assert_eq!(poll.limit, Some(128));
    assert_eq!(poll.byte_budget(), 2 * 1024 * 1024);

    let db = rusqlite::Connection::open_in_memory().unwrap();
    db.execute_batch(
        "CREATE TABLE logs (stream TEXT, seq INTEGER, data TEXT, PRIMARY KEY (stream, seq));
         INSERT INTO logs VALUES ('session:root',1,'{}'),('session:root',2,'{}'),
         ('session:root',5,'{}'),('session:root',7,'{}'),('session:other',3,'{}');",
    )
    .unwrap();
    let mut stmt = db.prepare(READ_LOGS_BEFORE).unwrap();
    let rows = stmt
        .query_map(
            (
                format!("session:{}", poll.id()),
                poll.after_seq as i64,
                poll.before_seq.unwrap() as i64,
                poll.sql_limit(),
            ),
            |row| {
                Ok(LogRow {
                    seq: row.get::<_, i64>(0)? as u64,
                    data: row.get(1)?,
                })
            },
        )
        .unwrap();
    let body = build_before_page(&Sessions, &poll, rows.map(|r| Ok(r.unwrap()))).unwrap();
    let result: nacho_contracts::session::GetEventsRes = serde_json::from_slice(&body).unwrap();
    let seqs: Vec<_> = result.events.iter().map(|e| e.seq).collect();
    assert_eq!(seqs, [2, 5]);
    assert!(
        serde_json::from_slice::<Value>(&body)
            .unwrap()
            .get("children")
            .is_none()
    );
}

#[test]
fn before_seq_returns_ascending_byte_bounded_window() -> Result<(), KernelError> {
    let rows = (10u64..=14)
        .rev()
        .map(|seq| Ok(LogRow { seq, data: json!({"kind":"message","payload":seq}).to_string() }));
    let mut p = poll();
    p.after_seq = 0;
    p.before_seq = Some(15);
    p.limit = Some(3);
    p.may_have_children = false;
    let body = build_before_page(&Sessions, &p, rows)?;
    let page: RemoteEventPage = serde_json::from_slice(&body).map_err(serialization)?;
    assert!(page.has_more);
    let seqs: Vec<u64> = page.events.iter().map(|ev| ev.seq).collect();
    assert_eq!(seqs, [12, 13, 14]);
    Ok(())
}
