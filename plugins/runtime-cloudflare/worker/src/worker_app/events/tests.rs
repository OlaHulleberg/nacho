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
        limit: Some(256),
        may_have_children: true,
    }
}

#[test]
fn large_results_are_read_on_demand_without_shortening_the_page() -> Result<(), KernelError> {
    let payload = "a".repeat(1_500_000);
    let rows = (257..=512).map(|seq| {
        let data = if seq <= 259 {
            json!({"kind":"tool_result","payload":{"image":payload}}).to_string()
        } else {
            json!({"kind":"message","payload":seq}).to_string()
        };
        Ok(LogRow { seq, data })
    });
    let mut page = EventPage {
        sql: Sessions,
        poll: poll(),
        rows,
        count: 0,
        done: false,
    };
    let mut body = Vec::new();
    for expected in 1..=3 {
        body.extend(page.chunk()?);
        assert_eq!(page.count, expected);
        assert_eq!(page.rows.size_hint().0, 256 - expected);
        assert!(!page.done);
    }
    body.extend(page.chunk()?);
    assert!(page.done);
    let page: RemoteEventPage = serde_json::from_slice(&body).map_err(serialization)?;
    assert!(page.children.is_empty());
    assert_eq!(page.events.len(), 256);
    for (i, event) in page.events.iter().enumerate() {
        assert_eq!(event.seq, 257 + i as u64);
        assert_eq!(event.session_id, "root");
        if i < 3 {
            assert_eq!(event.payload["image"], payload);
        } else {
            assert_eq!(event.payload, event.seq);
        }
    }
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
        let mut page = EventPage {
            sql: Sessions,
            poll,
            rows,
            count: 0,
            done: false,
        };
        let mut bytes = page.chunk()?;
        assert!(!page.done);
        bytes.extend(page.chunk()?);
        assert!(page.done);
        let result: RemoteEventPage = serde_json::from_slice(&bytes).map_err(serialization)?;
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
