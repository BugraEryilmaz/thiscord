//! Deafen is audio-only: it never stops, blocks or hides screen shares and
//! cameras, in either direction. Server mute keeps retiring them.
use super::*;
use voice::MediaKind;

async fn own(peer: &mut Peer, ready: impl Fn(&voice::Participant) -> bool) -> voice::Participant {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match event(&mut peer.socket).await {
                ServerEvent::Participants { members } => {
                    if let Some(m) = members
                        .into_iter()
                        .find(|m| m.slot == peer.slot && ready(m))
                    {
                        return m;
                    }
                }
                ServerEvent::Revoked {} | ServerEvent::Error { .. } => {
                    panic!("deafen and moderation must retain the connection")
                }
                _ => {}
            }
        }
    })
    .await
    .expect("expected roster state")
}
fn sharing(m: &voice::Participant) -> bool {
    m.sharing_screen && m.sharing_audio && m.camera_active
}
fn watch(viewer: &mut Peer, publisher: &voice::Participant) {
    viewer.views = [MediaKind::ScreenVideo, MediaKind::Camera]
        .map(|kind| thiscord_shared::screen::Subscription {
            kind,
            slot: publisher.slot,
            owner: publisher.account_id,
            epoch: publisher.video_epoch(kind),
            bitrate: 1_500_000,
            h264_high: false,
        })
        .to_vec();
}
async fn share(peer: &mut Peer) {
    send(&mut peer.socket, ClientEvent::Camera { active: true }).await;
    send(
        &mut peer.socket,
        ClientEvent::Screen {
            quality: None,
            active: true,
            audio: true,
        },
    )
    .await;
}
async fn state(peer: &mut Peer, deafened: bool) {
    send(
        &mut peer.socket,
        ClientEvent::State {
            muted: false,
            deafened,
        },
    )
    .await;
    own(peer, |m| m.deafened == deafened).await;
}
/// Screen video, screen audio and camera all reach the viewer.
async fn video_and_audio(source: &mut Peer, viewer: &mut Peer) {
    for kind in 0..3 {
        screen_forwarded(source, viewer, kind).await;
    }
}
/// Screen video and camera reach the viewer; screen audio and microphone do not.
async fn video_only(source: &mut Peer, viewer: &mut Peer) {
    screen_forwarded(source, viewer, 0).await;
    screen_forwarded(source, viewer, 2).await;
    not_forwarded(source, viewer, MediaKind::SystemAudio).await;
    not_forwarded(source, viewer, MediaKind::Microphone).await;
}
async fn not_forwarded(source: &mut Peer, viewer: &mut Peer, kind: MediaKind) {
    send(
        &mut viewer.socket,
        ClientEvent::ScreenViews {
            views: viewer.views.clone(),
        },
    )
    .await;
    still_connected(&mut viewer.socket).await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    while viewer.packets.try_recv().is_ok() {}
    let ssrc = kind.relay_ssrc(source.slot);
    for _ in 0..8 {
        match kind {
            MediaKind::Microphone => source.publish().await,
            MediaKind::ScreenVideo => source.publish_screen(0).await,
            MediaKind::SystemAudio => source.publish_screen(1).await,
            MediaKind::Camera => source.publish_screen(2).await,
        }
        if let Ok(Some(packet)) =
            tokio::time::timeout(Duration::from_millis(40), viewer.packets.recv()).await
        {
            assert_ne!(packet.header.ssrc, ssrc, "{kind:?} must not be forwarded");
        }
    }
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; CI runs with --include-ignored"]
async fn deafen_keeps_screen_and_camera_in_both_directions_but_silences_audio() {
    let db = database();
    let (_, ot) = user(&db, "deafen_owner");
    let (member, mt) = user(&db, "deafen_member");
    let app = api::router(
        Some(db.pool.clone()),
        vec!["http://localhost:1420".parse().unwrap()],
    );
    let mut state_json = command(
        &app,
        &ot,
        json!({"action":"create_guild","name":"Deafen video"}),
        StatusCode::OK,
    )
    .await["state"]
        .clone();
    let guild = state_json["guild"]["id"].clone();
    change(
        &app,
        &ot,
        &mut state_json,
        json!({"action":"add_member","username":"deafen_member"}),
        StatusCode::OK,
    )
    .await;
    change(
        &app,
        &ot,
        &mut state_json,
        json!({"action":"create_channel","name":"voice","kind":"voice"}),
        StatusCode::OK,
    )
    .await;
    let channel = state_json["channels"][0]["id"].clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let serving = tokio::spawn(axum::serve(listener, app.clone()).into_future());
    let mut a = Peer::new(join(addr, &ot, guild.clone(), channel.clone()).await).await;
    let mut b = Peer::new(join(addr, &mt, guild.clone(), channel.clone()).await).await;
    forwarded(&mut a, &mut b).await;
    forwarded(&mut b, &mut a).await;

    // A deafened publisher can start a screen share and a camera.
    state(&mut a, true).await;
    share(&mut a).await;
    share(&mut b).await;
    let pa = own(&mut a, sharing).await;
    let pb = own(&mut b, sharing).await;
    assert!(pa.deafened);
    watch(&mut b, &pa);
    watch(&mut a, &pb);
    // Its screen video, screen audio and camera keep reaching viewers; only its
    // microphone stays silent.
    video_and_audio(&mut a, &mut b).await;
    not_forwarded(&mut a, &mut b, MediaKind::Microphone).await;
    // The deafened viewer keeps watching others but hears none of their audio.
    video_only(&mut b, &mut a).await;
    // Restarting a camera while deafened is allowed and gets a fresh epoch.
    send(&mut a.socket, ClientEvent::Camera { active: false }).await;
    send(&mut a.socket, ClientEvent::Camera { active: true }).await;
    let restarted = own(&mut a, |m| sharing(m) && m.camera_epoch != pa.camera_epoch).await;
    assert!(restarted.deafened && restarted.screen_epoch == pa.screen_epoch);
    watch(&mut b, &restarted);
    screen_forwarded(&mut a, &mut b, 2).await;
    // Undeafening restores screen audio and voices without re-subscribing.
    state(&mut a, false).await;
    video_and_audio(&mut b, &mut a).await;
    forwarded(&mut b, &mut a).await;
    forwarded(&mut a, &mut b).await;

    // Server deafen is audio-only too and does not retire shares.
    change(
        &app,
        &ot,
        &mut state_json,
        json!({"action":"set_server_deafen","account_id":member,"deafened":true}),
        StatusCode::OK,
    )
    .await;
    let deafened = own(&mut b, |m| m.server_deafened).await;
    assert!(sharing(&deafened));
    assert_eq!(deafened.screen_epoch, pb.screen_epoch);
    assert_eq!(deafened.camera_epoch, pb.camera_epoch);
    video_and_audio(&mut b, &mut a).await;
    not_forwarded(&mut b, &mut a, MediaKind::Microphone).await;
    video_only(&mut a, &mut b).await;
    change(
        &app,
        &ot,
        &mut state_json,
        json!({"action":"set_server_deafen","account_id":member,"deafened":false}),
        StatusCode::OK,
    )
    .await;
    let released = own(&mut b, |m| !m.server_deafened).await;
    assert!(sharing(&released));
    video_and_audio(&mut a, &mut b).await;
    forwarded(&mut a, &mut b).await;
    forwarded(&mut b, &mut a).await;

    // Server mute still retires every publication until an explicit restart.
    change(
        &app,
        &ot,
        &mut state_json,
        json!({"action":"set_server_mute","account_id":member,"muted":true}),
        StatusCode::OK,
    )
    .await;
    let muted = own(&mut b, |m| m.server_muted).await;
    assert!(!muted.sharing_screen && !muted.sharing_audio && !muted.camera_active);
    for kind in [
        MediaKind::ScreenVideo,
        MediaKind::SystemAudio,
        MediaKind::Camera,
        MediaKind::Microphone,
    ] {
        not_forwarded(&mut b, &mut a, kind).await;
    }
    // Reception remains available to a server-muted member.
    video_and_audio(&mut a, &mut b).await;
    change(
        &app,
        &ot,
        &mut state_json,
        json!({"action":"set_server_mute","account_id":member,"muted":false}),
        StatusCode::OK,
    )
    .await;
    let unmuted = own(&mut b, |m| !m.server_muted).await;
    assert!(!unmuted.sharing_screen && !unmuted.camera_active);
    share(&mut b).await;
    let again = own(&mut b, sharing).await;
    assert!(again.screen_epoch != pb.screen_epoch && again.camera_epoch != pb.camera_epoch);
    watch(&mut a, &again);
    video_and_audio(&mut b, &mut a).await;

    // Losing Speak still ends the connection of a deafened publisher.
    state(&mut b, true).await;
    change(&app,&ot,&mut state_json,json!({"action":"set_override","channel_id":channel,"target":{"kind":"member","id":member},"allow":[],"deny":["speak"]}),StatusCode::OK).await;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if matches!(event(&mut b.socket).await, ServerEvent::Revoked {}) {
                break;
            }
        }
    })
    .await
    .expect("revoking Speak must still revoke a deafened publisher");
    not_forwarded(&mut b, &mut a, MediaKind::ScreenVideo).await;
    not_forwarded(&mut b, &mut a, MediaKind::Camera).await;
    a.close().await;
    b.close().await;
    serving.abort();
    let _ = serving.await;
}
