use super::{block_on, mcp_token_count, sample_turn, setup_ephemeral_host};
use crate::{grant, operation, stream};

#[test]
fn stale_streams_cannot_revoke_the_reattached_turns_tools() {
    for late_success in [false, true] {
        let host = setup_ephemeral_host();
        block_on(async {
            let req = sample_turn();
            let sid = &req.session_id;
            let first = grant::acquire(&host, sid, Some("demo-cli")).await.unwrap();
            let (original, _) = operation::claim(&host, &req, &first, None).await.unwrap();
            stream::mint_mcp_binding(
                &host,
                Some("http://localhost"),
                sid,
                None,
                &original.operation_id,
            )
            .await
            .unwrap();
            let pending = operation::pending(&host, &req).await.unwrap();
            let next = grant::acquire(&host, sid, Some("demo-cli")).await.unwrap();
            let (active, attached) = operation::claim(&host, &req, &next, Some(pending))
                .await
                .unwrap();
            assert!(attached);
            assert_eq!(active.operation_id, original.operation_id);
            assert_eq!(mcp_token_count(&host), 1);
            original.finish(&host, sid, late_success).await;
            assert_eq!(operation::active_turn(&host, sid).await, Some(req.turn_id));
            assert_eq!(mcp_token_count(&host), 1);
            active.finish(&host, sid, !late_success).await;
            assert_eq!(operation::active_turn(&host, sid).await, None);
            assert_eq!(mcp_token_count(&host), 0);
            stream::mint_mcp_binding(
                &host,
                Some("http://localhost"),
                sid,
                None,
                &original.operation_id,
            )
            .await
            .unwrap();
            assert_eq!(mcp_token_count(&host), 1);
            original.finish(&host, sid, late_success).await;
            assert_eq!(mcp_token_count(&host), 0);
        });
    }
}

#[test]
fn superseded_operations_still_clean_up_only_their_own_late_bindings() {
    let host = setup_ephemeral_host();
    block_on(async {
        let req = sample_turn();
        let sid = &req.session_id;
        let first = grant::acquire(&host, sid, Some("demo-cli")).await.unwrap();
        let (old, _) = operation::claim(&host, &req, &first, None).await.unwrap();
        let mut next_req = sample_turn();
        next_req.turn_id += 1;
        let next = grant::acquire(&host, sid, Some("demo-cli")).await.unwrap();
        let (active, attached) = operation::claim(&host, &next_req, &next, None)
            .await
            .unwrap();
        assert!(!attached);
        for op in [&old, &active] {
            stream::mint_mcp_binding(&host, Some("http://localhost"), sid, None, &op.operation_id)
                .await
                .unwrap();
        }
        assert_eq!(mcp_token_count(&host), 2);
        old.finish(&host, sid, false).await;
        assert_eq!(
            operation::active_turn(&host, sid).await,
            Some(next_req.turn_id)
        );
        assert_eq!(mcp_token_count(&host), 1);
        active.finish(&host, sid, true).await;
        assert_eq!(mcp_token_count(&host), 0);
    });
}

#[test]
fn a_second_claim_from_the_same_snapshot_cannot_overwrite_the_winning_owner() {
    let host = setup_ephemeral_host();
    block_on(async {
        let req = sample_turn();
        let sid = &req.session_id;
        let first = grant::acquire(&host, sid, Some("demo-cli")).await.unwrap();
        let (old, _) = operation::claim(&host, &req, &first, None).await.unwrap();
        stream::mint_mcp_binding(
            &host,
            Some("http://localhost"),
            sid,
            None,
            &old.operation_id,
        )
        .await
        .unwrap();
        let next = grant::acquire(&host, sid, Some("demo-cli")).await.unwrap();
        let (active, _) = operation::claim(&host, &req, &next, Some(old.clone()))
            .await
            .unwrap();
        let late = grant::acquire(&host, sid, Some("demo-cli")).await.unwrap();
        let stale = operation::claim(&host, &req, &late, Some(old)).await;
        assert!(stale.is_err());
        assert_eq!(mcp_token_count(&host), 1);
        active.finish(&host, sid, true).await;
        assert_eq!(mcp_token_count(&host), 0);
    });
}

#[test]
fn an_older_turn_cannot_revoke_or_overwrite_a_newer_active_operation() {
    let host = setup_ephemeral_host();
    block_on(async {
        let req = sample_turn();
        let sid = &req.session_id;
        let mut current = sample_turn();
        current.turn_id += 1;
        let next = grant::acquire(&host, sid, Some("demo-cli")).await.unwrap();
        let (active, _) = operation::claim(&host, &current, &next, None)
            .await
            .unwrap();
        stream::mint_mcp_binding(
            &host,
            Some("http://localhost"),
            sid,
            None,
            &active.operation_id,
        )
        .await
        .unwrap();
        let delayed = grant::acquire(&host, sid, Some("demo-cli")).await.unwrap();
        let stale = operation::claim(&host, &req, &delayed, None).await;
        assert_eq!(mcp_token_count(&host), 1);
        assert!(stale.is_err());
        assert_eq!(
            operation::active_turn(&host, sid).await,
            Some(current.turn_id)
        );
        active.finish(&host, sid, true).await;
        assert_eq!(mcp_token_count(&host), 0);
    });
}

#[test]
fn resume_without_a_grant_does_not_take_the_live_streams_tools() {
    let host = setup_ephemeral_host();
    block_on(async {
        let req = sample_turn();
        let sid = &req.session_id;
        let first = grant::acquire(&host, sid, Some("demo-cli")).await.unwrap();
        let (owner, _) = operation::claim(&host, &req, &first, None).await.unwrap();
        stream::mint_mcp_binding(
            &host,
            Some("http://localhost"),
            sid,
            None,
            &owner.operation_id,
        )
        .await
        .unwrap();
        *host.ensure_endpoint_error.lock().unwrap() = Some(crate::host::HostError::new(
            "probe_failed",
            "fixture offline",
        ));
        let error = crate::api::dispatch(
            &host,
            nacho_contracts::services::ACP_REMOTE,
            "resume_external_turn",
            serde_json::json!(req),
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, "probe_failed");
        assert_eq!(mcp_token_count(&host), 1);
        assert_eq!(operation::active_turn(&host, sid).await, Some(req.turn_id));
        owner.finish(&host, sid, true).await;
        assert_eq!(mcp_token_count(&host), 0);
    });
}
