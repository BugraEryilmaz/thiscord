//! The server's record of recent voice connections (`voice/recent.rs`,
//! `docs/diagnostic-reports.md`) through a real join, reattach and leave.
use super::*;
use thiscord_shared::diagnostics::{ADMIN_CONNECTIONS_PATH, VoiceConnection};

async fn connections(app: &Router, token: &str, expected: StatusCode) -> Value {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(ADMIN_CONNECTIONS_PATH)
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), expected);
    assert_eq!(response.headers()["cache-control"], "no-store");
    serde_json::from_slice(&to_bytes(response.into_body(), 2_000_000).await.unwrap()).unwrap()
}
/// This account's records only: the list is process-global and other voice
/// tests record their own connections concurrently.
async fn records(app: &Router, owner: &str, account: AccountId) -> Vec<VoiceConnection> {
    serde_json::from_value::<Vec<VoiceConnection>>(connections(app, owner, StatusCode::OK).await)
        .unwrap()
        .into_iter()
        .filter(|record| record.account_id == account)
        .collect()
}
/// Exactly one record for `account`, once `ready` holds for it.
async fn record_when(
    app: &Router,
    owner: &str,
    account: AccountId,
    ready: impl Fn(&VoiceConnection) -> bool,
) -> VoiceConnection {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let mut records = records(app, owner, account).await;
            assert_eq!(records.len(), 1, "one media connection, one record");
            if ready(&records[0]) {
                break records.remove(0);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the voice record must reach the expected state")
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; CI runs with --include-ignored"]
async fn recent_connections_follow_a_real_join_reattach_and_leave() {
    let db = database();
    let (_, owner) = user(&db, "recent_owner");
    let (member_id, member) = user(&db, "recent_member");
    permissions::bootstrap_owner(&db.pool, "recent_owner").unwrap();
    let app = api::router(
        Some(db.pool.clone()),
        vec!["http://localhost:1420".parse().unwrap()],
    );
    let mut state = command(
        &app,
        &owner,
        json!({"action":"create_guild","name":"Recent"}),
        StatusCode::OK,
    )
    .await["state"]
        .clone();
    change(
        &app,
        &owner,
        &mut state,
        json!({"action":"add_member","username":"recent_member"}),
        StatusCode::OK,
    )
    .await;
    change(
        &app,
        &owner,
        &mut state,
        json!({"action":"create_channel","name":"voice","kind":"voice"}),
        StatusCode::OK,
    )
    .await;
    let guild = state["guild"]["id"].clone();
    let channel = state["channels"][0]["id"].clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let serving = tokio::spawn(axum::serve(listener, app.clone()).into_future());

    // A person joins through real signaling; the record opens at once and
    // gains its timings when the server's peer connects.
    let mut peer = Peer::new(join(addr, &member, guild.clone(), channel.clone()).await).await;
    let open = record_when(&app, &owner, member_id, |r| r.connected_ms.is_some()).await;
    assert!(open.answer_ms.is_some());
    assert_eq!(open.username, "recent_member");
    assert_eq!(open.ice_restarts, 0);
    assert!(open.ended_at.is_none() && open.end_reason.is_none() && open.end_stage.is_none());
    // Only instance owners and admins see the list.
    let refused = connections(&app, &member, StatusCode::FORBIDDEN).await;
    assert_eq!(refused["code"], "forbidden");

    // The client's TCP leg is cut and it reattaches: the old signaling socket
    // ends with `signaling_reattached`, but the media connection and its
    // record go on, still one record.
    drop(std::mem::replace(&mut peer.socket, open_voice(addr).await));
    tokio::time::sleep(Duration::from_millis(100)).await;
    resume(
        &mut peer.socket,
        &member,
        &guild,
        &channel,
        &peer.resume_token,
        1,
    )
    .await;
    assert!(matches!(
        event(&mut peer.socket).await,
        ServerEvent::Resumed {}
    ));
    still_connected(&mut peer.socket).await;
    let reattached = record_when(&app, &owner, member_id, |_| true).await;
    assert_eq!(reattached.request_id, open.request_id);
    assert!(reattached.ended_at.is_none() && reattached.end_reason.is_none());
    assert_eq!(reattached.connected_ms, open.connected_ms);

    // Leaving closes the record with the reattached socket's real reason.
    send(&mut peer.socket, ClientEvent::Leave {}).await;
    let ended = record_when(&app, &owner, member_id, |r| r.ended_at.is_some()).await;
    assert_eq!(ended.request_id, open.request_id);
    assert_eq!(
        (ended.end_reason.as_deref(), ended.end_stage.as_deref()),
        (Some("client_leave"), Some("active"))
    );
    assert!(ended.ended_at.unwrap() >= ended.started_at);
    peer.close().await;
    serving.abort();
    let _ = serving.await;
}
