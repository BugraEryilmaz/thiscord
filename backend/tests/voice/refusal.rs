use super::*;

/// The next event that is not routine call traffic.
async fn final_event(socket: &mut Socket) -> ServerEvent {
    loop {
        match event(socket).await {
            ServerEvent::Participants { .. }
            | ServerEvent::MediaDiagnostics { .. }
            | ServerEvent::ScreenTarget { .. }
            | ServerEvent::Pong {} => {}
            other => return other,
        }
    }
}

/// A microphone delivering audio faster than real time (seen with a stuck
/// Windows capture driver) exceeds the per-track ingress limit. The server must
/// name that cause in a final error, not revoke access or close silently, and a
/// fresh join with a healthy sender must work again.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; CI runs with --include-ignored"]
async fn excess_microphone_rate_is_refused_with_a_final_reason() {
    let db = database();
    let (_, ot) = user(&db, "refusal_owner");
    let (_, mt) = user(&db, "refusal_member");
    permissions::bootstrap_owner(&db.pool, "refusal_owner").unwrap();
    let app = api::router(
        Some(db.pool.clone()),
        vec!["http://localhost:1420".parse().unwrap()],
    );
    let mut state = command(
        &app,
        &ot,
        json!({"action":"create_guild","name":"Refused media"}),
        StatusCode::OK,
    )
    .await["state"]
        .clone();
    let guild = state["guild"]["id"].clone();
    change(
        &app,
        &ot,
        &mut state,
        json!({"action":"add_member","username":"refusal_member"}),
        StatusCode::OK,
    )
    .await;
    change(
        &app,
        &ot,
        &mut state,
        json!({"action":"create_channel","name":"voice","kind":"voice"}),
        StatusCode::OK,
    )
    .await;
    let channel = state["channels"][0]["id"].clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let serving = tokio::spawn(axum::serve(listener, app).into_future());
    let mut flooding = Peer::new(join(addr, &ot, guild.clone(), channel.clone()).await).await;
    let mut listening = Peer::new(join(addr, &mt, guild.clone(), channel.clone()).await).await;
    // Media flows first, so the refusal below is about rate, not setup.
    forwarded(&mut flooding, &mut listening).await;
    // About 4.6x real time, as the failing driver delivered: far above the
    // limit of 100 packets within one rate window.
    for _ in 0..230 {
        flooding.publish().await;
        tokio::time::sleep(Duration::from_millis(4)).await;
    }
    match tokio::time::timeout(Duration::from_secs(5), final_event(&mut flooding.socket))
        .await
        .expect("refused media must be reported promptly")
    {
        ServerEvent::Error { error } => {
            assert_eq!(error.code, thiscord_shared::ErrorCode::BadRequest);
            assert!(error.message.contains("microphone sent audio faster"));
        }
        _ => panic!("expected a refusal error"),
    }
    // The refusal is final: a policy close, which clients never resume.
    let close = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match flooding.socket.next().await {
                Some(Ok(Message::Close(frame))) => break frame.map(|f| u16::from(f.code)),
                None | Some(Err(_)) => break None,
                Some(Ok(_)) => {}
            }
        }
    })
    .await
    .expect("refused connection must close");
    assert_eq!(close, Some(1008));
    still_connected(&mut listening.socket).await;
    flooding.close().await;

    // No penalty survives the connection: a healthy sender rejoins at once.
    let mut rejoined = Peer::new(join(addr, &ot, guild, channel).await).await;
    forwarded(&mut rejoined, &mut listening).await;
    still_connected(&mut rejoined.socket).await;
    rejoined.close().await;
    listening.close().await;
    serving.abort();
}

/// A sender's connection stands still for a while, then everything queued on
/// the way arrives at once. That is neither a reason to end the call nor
/// something to pass on: listeners would hear the call late from then on.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; CI runs with --include-ignored"]
async fn an_interrupted_connection_resumes_live() {
    let db = database();
    let (_, ot) = user(&db, "queue_owner");
    let (_, mt) = user(&db, "queue_member");
    permissions::bootstrap_owner(&db.pool, "queue_owner").unwrap();
    let app = api::router(
        Some(db.pool.clone()),
        vec!["http://localhost:1420".parse().unwrap()],
    );
    let mut state = command(
        &app,
        &ot,
        json!({"action":"create_guild","name":"Interrupted media"}),
        StatusCode::OK,
    )
    .await["state"]
        .clone();
    let guild = state["guild"]["id"].clone();
    for step in [
        json!({"action":"add_member","username":"queue_member"}),
        json!({"action":"create_channel","name":"voice","kind":"voice"}),
    ] {
        change(&app, &ot, &mut state, step, StatusCode::OK).await;
    }
    let channel = state["channels"][0]["id"].clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let serving = tokio::spawn(axum::serve(listener, app).into_future());
    let mut speaking = Peer::new(join(addr, &ot, guild.clone(), channel.clone()).await).await;
    let mut listening = Peer::new(join(addr, &mt, guild, channel).await).await;
    forwarded(&mut speaking, &mut listening).await;
    for _ in 0..25 {
        speaking.publish().await;
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    while listening.packets.try_recv().is_ok() {}
    // Three seconds of speech, more packets than a second may bring.
    tokio::time::sleep(Duration::from_secs(3)).await;
    for _ in 0..150 {
        speaking.publish().await;
    }
    let mut heard = Vec::new();
    while let Ok(Some(packet)) =
        tokio::time::timeout(Duration::from_millis(500), listening.packets.recv()).await
    {
        heard.push(packet.header.timestamp);
    }
    // Enough to recognise the queue, and its live end.
    assert!((4..=20).contains(&heard.len()), "{} passed on", heard.len());
    assert_eq!(heard[heard.len() - 1] - heard[0], 149 * 960);
    still_connected(&mut speaking.socket).await;
    still_connected(&mut listening.socket).await;
    forwarded(&mut speaking, &mut listening).await;
    speaking.close().await;
    listening.close().await;
    serving.abort();
}
