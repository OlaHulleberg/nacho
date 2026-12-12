use crate::{
    Connection,
    host::{Host, HostError},
    http::{boat_json, percent_encode},
    ownership::{matches_scope, valid_id},
};
use serde_json::Value;
use std::collections::HashSet;

fn invalid() -> HostError {
    HostError::new("boat_list", "Invalid or incomplete Boat list page")
}

fn next_path(page: &Value) -> Result<Option<String>, HostError> {
    let meta = page
        .get("pageInfo")
        .or_else(|| page.get("pagination"))
        .unwrap_or(page);
    if !meta.is_object() {
        return Err(invalid());
    }
    if let Some(token) = meta
        .get("nextCursor")
        .or_else(|| meta.get("next_cursor"))
        .filter(|v| !v.is_null())
    {
        let cursor = token
            .as_str()
            .filter(|v| !v.is_empty())
            .ok_or_else(invalid)?;
        return Ok(Some(format!(
            "/sandboxes?cursor={}",
            percent_encode(cursor)
        )));
    }
    if let Some(number) = meta.get("nextPage").filter(|v| !v.is_null()) {
        let number = number.as_u64().filter(|n| *n > 0).ok_or_else(invalid)?;
        return Ok(Some(format!("/sandboxes?page={number}")));
    }
    if let Some(total) = meta.get("totalPages") {
        let current = meta["page"].as_u64().ok_or_else(invalid)?;
        if current < total.as_u64().ok_or_else(invalid)? {
            return Ok(Some(format!("/sandboxes?page={}", current + 1)));
        }
    }
    if meta
        .get("hasMore")
        .or_else(|| meta.get("has_more"))
        .is_some_and(|v| *v != false)
        || meta.get("next").is_some_and(|v| !v.is_null())
    {
        return Err(invalid());
    }
    Ok(None)
}

pub async fn find<H: Host>(
    host: &H,
    cfg: &Connection,
    labels: &Value,
) -> Result<Option<String>, HostError> {
    let mut path = "/sandboxes".to_owned();
    let mut seen = HashSet::new();
    let mut found = None;
    while seen.insert(path.clone()) && seen.len() <= 10000 {
        let page = boat_json(host, cfg, "GET", &path, None).await?;
        if page.get("ok").is_some_and(|ok| *ok != true) {
            return Err(invalid());
        }
        for row in page["sandboxes"].as_array().ok_or_else(invalid)? {
            let id = row["id"]
                .as_str()
                .filter(|id| valid_id(id))
                .ok_or_else(invalid)?;
            if !matches_scope(row, cfg, labels) {
                continue;
            }
            if found.as_deref().is_some_and(|prior| prior != id) {
                return Err(HostError::new(
                    "boat_ambiguous",
                    "Multiple Boat VMs have the same ownership labels",
                ));
            }
            found = Some(id.to_owned());
        }
        let Some(next) = next_path(&page)? else {
            return Ok(found);
        };
        path = next;
    }
    Err(invalid())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn incomplete_or_malformed_cursor_is_not_an_empty_page() {
        for meta in [
            json!({"hasMore":true}),
            json!({"nextCursor":42}),
            json!({"nextCursor":""}),
            json!(null),
        ] {
            assert!(next_path(&json!({"pageInfo":meta})).is_err());
        }
    }

    #[test]
    fn opaque_cursor_cannot_change_the_request_path() -> Result<(), HostError> {
        let next = next_path(&json!({"pageInfo":{"hasMore":true,"nextCursor":"++%&a=?#"}}))?;
        assert_eq!(
            next.as_deref(),
            Some("/sandboxes?cursor=%2B%2B%25%26a%3D%3F%23")
        );
        Ok(())
    }
}
