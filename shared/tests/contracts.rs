use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{from_value, json, to_value};
use thiscord_shared::{
    ApiError, ErrorCode, HealthResponse, HealthStatus, InstanceId, RequestId, Timestamp,
    pagination::{Page, PageCursor, PageRequest, PageSize},
    validation::{ValidationCode, validate_text},
};
use uuid::Uuid;

const ID: &str = "f8f72890-fbae-4e56-9e7b-8038b5c3a094";

#[test]
fn attachments_are_additive_and_empty_sends_remain_legacy_compatible() {
    use thiscord_shared::chat::*;
    let legacy =
        json!({"action":"send","guild_id":ID,"channel_id":ID,"client_id":ID,"content":"hello"});
    let request: ChatRequest = from_value(legacy.clone()).unwrap();
    assert_eq!(to_value(request).unwrap(), legacy);
    let attached = json!({"action":"send","guild_id":ID,"channel_id":ID,"client_id":ID,"content":"","attachment_ids":[ID]});
    assert_eq!(
        to_value(from_value::<ChatRequest>(attached.clone()).unwrap()).unwrap(),
        attached
    );
    let legacy_message = json!({"id":ID,"client_id":ID,"guild_id":ID,"channel_id":ID,"author_id":ID,"username":"test","content":"hello","mentions":[],"created_at":"2026-10-22T12:00:00Z","edited_at":null,"deleted":false,"revision":0,"sequence":1});
    let mut message: ChatMessage = from_value(legacy_message).unwrap();
    assert!(message.attachments.is_empty());
    message.attachments.push(ChatAttachment {
        id: ID.parse().unwrap(),
        filename: "test.png".into(),
        content_type: "image/png".into(),
        size_bytes: 12,
        voice: None,
        spoiler: false,
        image: None,
    });
    let roundtrip: ChatMessage = from_value(to_value(&message).unwrap()).unwrap();
    assert!(roundtrip.attachments == message.attachments);
    assert_eq!(MAX_ATTACHMENT_BYTES, 25 * 1024 * 1024);
    assert_eq!(MAX_MESSAGE_ATTACHMENTS, 4);
}

#[test]
fn diagnostics_distinguish_missing_measurements_from_zero() {
    use thiscord_shared::admin::NetworkMetrics;
    let missing = to_value(NetworkMetrics::default()).unwrap();
    assert!(missing["round_trip_ms"].is_null());
    assert!(missing["microphone_jitter_ms"].is_null());
    let reported = NetworkMetrics {
        round_trip_ms: Some(0.0),
        microphone_jitter_ms: Some(1.25),
        microphone_packets_lost: Some(-1),
        ..Default::default()
    };
    let wire = to_value(reported).unwrap();
    assert_eq!(wire["round_trip_ms"], 0.0);
    let decoded: NetworkMetrics = from_value(wire).unwrap();
    assert_eq!(decoded.microphone_jitter_ms, Some(1.25));
    assert_eq!(decoded.microphone_packets_lost, Some(-1));
}

#[test]
fn speaker_volume_targets_default_to_voice_and_distinguish_shared_audio() {
    use thiscord_shared::audio::SpeakerVolumeTarget;
    let voice: SpeakerVolumeTarget = from_value(json!({"guild_id": ID, "account_id": ID})).unwrap();
    assert!(!voice.shared_audio);
    let screen = SpeakerVolumeTarget {
        shared_audio: true,
        ..voice
    };
    assert_ne!(voice, screen);
    assert_eq!(
        to_value(screen).unwrap(),
        json!({"guild_id": ID, "account_id": ID, "shared_audio": true})
    );
    assert_eq!(
        from_value::<SpeakerVolumeTarget>(to_value(screen).unwrap()).unwrap(),
        screen
    );
}

#[test]
fn screen_commands_are_explicit_and_older_rosters_default_to_no_share() {
    use thiscord_shared::voice::*;
    let event = ClientEvent::Screen {
        quality: None,
        active: true,
        audio: true,
    };
    assert_eq!(
        to_value(event).unwrap(),
        json!({"type":"screen","active":true,"audio":true})
    );
    assert!(from_value::<ClientEvent>(json!({"type":"screen","active":true})).is_err());
    let member: Participant = from_value(json!({"account_id":ID,"username":"member","slot":0,"muted":false,"deafened":false,"can_speak":true})).unwrap();
    assert!(!member.sharing_screen && !member.sharing_audio);
    let offer: ServerEvent =
        from_value(json!({"type":"offer","sdp":"","slot":0,"can_speak":true})).unwrap();
    assert!(matches!(
        offer,
        ServerEvent::Offer {
            screen_video: false,
            ..
        }
    ));
}

#[test]
fn chat_envelopes_and_bounds_are_stable() {
    use thiscord_shared::chat::*;
    let frame = ClientFrame {
        version: SOCKET_VERSION,
        event: ClientEvent::Ping {},
    };
    assert_eq!(
        to_value(frame).unwrap(),
        json!({"version":1,"event":{"type":"ping"}})
    );
    assert!(
        from_value::<ChatRequest>(
            json!({"action":"history","guild_id":ID,"channel_id":ID,"limit":101})
        )
        .is_err()
    );
    assert!(
        from_value::<ClientFrame>(
            json!({"version":1,"event":{"type":"typing","active":true,"admin":true}})
        )
        .is_err()
    );
    assert!(from_value::<ChatRequest>(json!({"action":"send","guild_id":ID,"channel_id":ID,"client_id":"invalid","content":"hello"})).is_err());
}

#[test]
fn chat_session_subscription_contracts_are_additive() {
    use thiscord_shared::chat::*;
    let legacy = from_value::<ClientFrame>(json!({"version":1,"event":{"type":"subscribe","subscription":1,"guild_id":ID,"channel_id":null}})).unwrap();
    assert!(matches!(
        legacy.event,
        ClientEvent::Subscribe {
            voice_roster: false,
            ..
        }
    ));
    let roster = from_value::<ServerFrame>(json!({"version":1,"event":{"type":"update","subscription":1,"event":{"type":"voice_roster","channels":[{"channel_id":ID,"members":[]}]}}})).unwrap();
    assert_eq!(
        to_value(roster).unwrap()["event"]["event"]["channels"][0]["channel_id"],
        ID
    );
    let connect =
        from_value::<ClientFrame>(json!({"version":1,"event":{"type":"connect","token":"test"}}))
            .unwrap();
    assert!(matches!(connect.event, ClientEvent::Connect { .. }));
    let unsubscribe = ClientFrame {
        version: SOCKET_VERSION,
        event: ClientEvent::Subscribe {
            subscription: 7,
            guild_id: None,
            channel_id: None,
            voice_roster: false,
            members: false,
        },
    };
    assert_eq!(
        to_value(unsubscribe).unwrap(),
        json!({"version":1,"event":{"type":"subscribe","subscription":7,"guild_id":null,"channel_id":null}})
    );
    let update = ServerFrame {
        version: SOCKET_VERSION,
        event: ServerEvent::Update {
            subscription: 7,
            event: Box::new(ServerEvent::Unread { channels: vec![] }),
        },
    };
    assert_eq!(
        to_value(update).unwrap()["event"],
        json!({"type":"update","subscription":7,"event":{"type":"unread","channels":[]}})
    );
}

#[test]
fn permission_contracts_reject_unknown_names_and_preserve_scope() {
    use thiscord_shared::{GuildId, RoleId, permissions::*};
    assert_eq!(
        to_value(Permission::ManageRoles).unwrap(),
        json!("manage_roles")
    );
    assert!(from_value::<Permission>(json!("super_admin")).is_err());
    let target = OverrideTarget::Role(ID.parse::<RoleId>().unwrap());
    assert_eq!(to_value(target).unwrap(), json!({"kind":"role","id":ID}));
    assert_eq!(
        to_value(PermissionRequest::Inspect {
            guild_id: ID.parse::<GuildId>().unwrap()
        })
        .unwrap(),
        json!({"action":"inspect","guild_id":ID})
    );
    assert!(
        from_value::<PermissionRequest>(
            json!({"action":"inspect","guild_id":ID,"administrator":true})
        )
        .is_err()
    );
    assert!(from_value::<Permissions>(json!(["manage_roles", "new_unknown_permission"])).is_err());
}

#[test]
fn ids_and_health_keep_their_wire_representations() {
    let id: InstanceId = ID.parse().unwrap();
    assert_eq!(to_value(id).unwrap(), json!(ID));
    assert_eq!(from_value::<InstanceId>(json!(ID)).unwrap(), id);
    assert!(from_value::<RequestId>(json!("not-a-uuid")).is_err());
    assert_eq!(
        to_value(HealthResponse {
            status: HealthStatus::Ok
        })
        .unwrap(),
        json!({"status":"ok"})
    );
}

#[test]
fn errors_are_stable_and_do_not_require_field_details() {
    let error = ApiError {
        code: ErrorCode::ServiceUnavailable,
        message: "Database is not ready".into(),
        request_id: ID.parse().unwrap(),
        fields: vec![],
        reauthenticate: false,
        session: None,
    };
    let wire =
        json!({"code":"service_unavailable","message":"Database is not ready","request_id":ID});
    assert_eq!(to_value(&error).unwrap(), wire);
    assert_eq!(from_value::<ApiError>(wire).unwrap(), error);
}

#[test]
fn timestamps_normalize_offsets_and_reject_naive_dates() {
    let value: Timestamp = from_value(json!("2026-09-27T14:00:00.123456+02:00")).unwrap();
    assert_eq!(
        to_value(value).unwrap(),
        json!("2026-09-27T12:00:00.123456Z")
    );
    assert!(from_value::<Timestamp>(json!("2026-09-27T12:00:00")).is_err());
    assert!(from_value::<Timestamp>(json!("2026-02-30T12:00:00Z")).is_err());
}

#[test]
fn validation_counts_unicode_and_rejects_blank_input() {
    assert!(validate_text("name", "Çağrı", 5).is_ok());
    assert_eq!(
        validate_text("name", " \n\t", 10).unwrap_err().code,
        ValidationCode::Required
    );
    assert_eq!(
        validate_text("name", "Çağrı!", 5).unwrap_err().code,
        ValidationCode::TooLong
    );
}

#[test]
fn pagination_enforces_bounds_even_when_deserializing() {
    assert_eq!(
        from_value::<PageRequest>(json!({})).unwrap().limit.get(),
        50
    );
    for invalid in [
        json!(0),
        json!(101),
        json!(-1),
        json!(65536),
        json!(1.5),
        json!("10"),
    ] {
        assert!(from_value::<PageSize>(invalid).is_err());
    }
    assert_eq!(PageSize::try_from(100).unwrap().get(), 100);
    assert!(from_value::<PageRequest>(json!({"limti":10})).is_err());
    assert_eq!(
        to_value(Page::<u8> {
            items: vec![],
            next_cursor: None
        })
        .unwrap(),
        json!({"items":[],"next_cursor":null})
    );
}

#[test]
fn cursors_round_trip_timestamp_ties_and_reject_bad_tokens() {
    let time: Timestamp = "2026-09-27T12:00:00.123456789Z".parse().unwrap();
    let cursor = PageCursor::new(time, ID.parse().unwrap());
    let wire = to_value(&cursor).unwrap();
    assert_eq!(from_value::<PageCursor>(wire).unwrap(), cursor);
    assert_eq!(cursor.position().0.timestamp_subsec_nanos(), 123456000);
    assert_ne!(cursor, PageCursor::new(time, Uuid::nil()));
    for invalid in [
        "".to_owned(),
        "x".repeat(100_000),
        "!".repeat(34),
        URL_SAFE_NO_PAD.encode([2; 25]),
    ] {
        assert!(from_value::<PageCursor>(json!(invalid)).is_err());
    }
    let mut invalid_time = [0; 25];
    invalid_time[0] = 1;
    invalid_time[1..9].copy_from_slice(&i64::MAX.to_be_bytes());
    assert!(PageCursor::try_from(URL_SAFE_NO_PAD.encode(invalid_time)).is_err());
}
#[test]
fn voice_and_audio_contract_bounds() {
    use thiscord_shared::{
        audio::{AudioSettings, AudioStatus},
        voice::{ClientEvent, ClientFrame},
    };
    let frame = ClientFrame {
        version: 1,
        event: ClientEvent::State {
            muted: true,
            deafened: false,
        },
    };
    assert_eq!(
        to_value(frame).unwrap(),
        json!({"version":1,"event":{"type":"state","muted":true,"deafened":false}})
    );
    assert!(
        from_value::<ClientFrame>(json!({"version":1,"event":{"type":"ping","token":"extra"}}))
            .is_err()
    );
    let mut settings = AudioSettings::default();
    assert!(settings.validate().is_ok());
    for volume in [f32::NAN, f32::INFINITY, -0.1, 2.1] {
        settings.output_volume = volume;
        assert!(settings.validate().is_err());
    }
    assert!(from_value::<AudioSettings>(json!({"password":"must not be here"})).is_err());
    // Additive diagnostics must still accept an older native status envelope.
    let status: AudioStatus = from_value(json!({
        "running": true, "input_level": 0.25, "transmitting": false,
        "message": "Voice audio active", "streams": [],
        "dropped_samples": 0, "underrun_samples": 0
    }))
    .unwrap();
    assert_eq!(status.raw_input_level, 0.0);
    assert_eq!(status.processing_resets, 0);
    assert!(status.echo.is_none());
    assert!(status.recording.is_none());
}

#[test]
fn audio_model_selection_preserves_old_settings_and_rejects_unknown_models() {
    use thiscord_shared::audio::{AudioSettings, NoiseSuppressionModel};
    let old: AudioSettings = from_value(json!({"noise_suppression":true})).unwrap();
    assert!(old.noise_suppression);
    assert_eq!(old.noise_suppression_model, NoiseSuppressionModel::Sonora);
    assert!(!old.neural_echo);
    assert!(old.neural_echo_model.is_none());
    let mut neural: AudioSettings =
        from_value(json!({"neural_echo":true,"neural_echo_model":"/local/ree.tflite"})).unwrap();
    assert!(neural.validate().is_ok());
    assert_eq!(to_value(&neural).unwrap()["neural_echo"], true);
    neural.neural_echo_model = Some("\0invalid".into());
    assert!(neural.validate().is_err());
    let selected: AudioSettings = from_value(json!({
        "noise_suppression":false, "noise_suppression_model":"deep_filter_net3"
    }))
    .unwrap();
    assert_eq!(
        selected.noise_suppression_model,
        NoiseSuppressionModel::DeepFilterNet3
    );
    assert!(!selected.noise_suppression);
    assert_eq!(
        to_value(selected).unwrap()["noise_suppression_model"],
        "deep_filter_net3"
    );
    for (model, name) in [
        (NoiseSuppressionModel::Rnnoise, "rnnoise"),
        (NoiseSuppressionModel::Gtcrn, "gtcrn"),
    ] {
        let selected: AudioSettings = from_value(json!({"noise_suppression_model":name})).unwrap();
        assert_eq!(selected.noise_suppression_model, model);
        assert_eq!(to_value(selected).unwrap()["noise_suppression_model"], name);
    }
    assert!(from_value::<AudioSettings>(json!({"noise_suppression_model":"unknown"})).is_err());
}

#[test]
fn screen_feedback_capabilities_are_opt_in_and_legacy_answers_stay_compatible() {
    use thiscord_shared::voice::*;
    let old: ClientEvent = serde_json::from_str(r#"{"type":"answer","sdp":"test"}"#).unwrap();
    assert!(matches!(
        old,
        ClientEvent::Answer {
            browser_publisher: false,
            remote_audio: false,
            screen_feedback: false,
            screen_subscriptions: false,
            screen_layers: false,
            video_diagnostics: false,
            ..
        }
    ));
    assert_eq!(
        serde_json::to_value(old).unwrap(),
        serde_json::json!({"type":"answer","sdp":"test"})
    );
    let offer: ServerEvent =
        serde_json::from_str(r#"{"type":"offer","sdp":"test","slot":0,"can_speak":true}"#).unwrap();
    assert!(matches!(
        offer,
        ServerEvent::Offer {
            remote_audio: false,
            screen_feedback: false,
            screen_subscriptions: false,
            screen_layers: false,
            video_diagnostics: false,
            ..
        }
    ));
    let event = ClientEvent::ScreenKeyframe {
        kind: thiscord_shared::voice::MediaKind::ScreenVideo,
        slot: 2,
        epoch: 3,
    };
    assert_eq!(
        serde_json::to_value(event).unwrap(),
        serde_json::json!({"type":"screen_keyframe","slot":2,"epoch":3})
    );
}

#[test]
fn screen_view_subscriptions_and_pause_targets_keep_stable_wire_shapes() {
    use thiscord_shared::{screen::Subscription, voice::*};
    let view = Subscription {
        kind: MediaKind::ScreenVideo,
        slot: 2,
        owner: ID.parse().unwrap(),
        epoch: 3,
        bitrate: 2_500_000,
        h264_high: false,
    };
    let value = json!({"type":"screen_views","views":[{"slot":2,"owner":ID,"epoch":3,"bitrate":2_500_000}]});
    assert_eq!(
        to_value(ClientEvent::ScreenViews { views: vec![view] }).unwrap(),
        value
    );
    assert!(
        matches!(from_value::<ClientEvent>(value).unwrap(), ClientEvent::ScreenViews { views } if views == vec![view])
    );
    let pause = json!({"type":"screen_target","epoch":3,"bitrate":0});
    assert_eq!(
        to_value(ServerEvent::ScreenTarget {
            layers: None,
            kind: MediaKind::ScreenVideo,
            epoch: 3,
            bitrate: 0,
            profile: Default::default(),
        })
        .unwrap(),
        pause
    );
    assert!(
        from_value::<ClientEvent>(
            json!({"type":"screen_views","views":[{"slot":2,"owner":ID,"epoch":3}]})
        )
        .is_err()
    );
    assert!(view.valid());
    for bitrate in [0, 199_999, 32_000_001, u32::MAX] {
        assert!(!Subscription { bitrate, ..view }.valid());
    }
}

#[test]
fn layered_screen_contract_is_negotiated_and_legacy_target_defaults_remain_readable() {
    use thiscord_shared::{screen::*, voice::*};
    let answer: ClientEvent =
        from_value(json!({"type":"answer","sdp":"test","screen_layers":true})).unwrap();
    assert!(matches!(
        answer,
        ClientEvent::Answer {
            screen_layers: true,
            ..
        }
    ));
    let old: ServerEvent =
        from_value(json!({"type":"screen_target","epoch":4,"bitrate":500000})).unwrap();
    assert!(matches!(
        old,
        ServerEvent::ScreenTarget { layers: None, .. }
    ));
    let event = ServerEvent::ScreenTarget {
        kind: MediaKind::ScreenVideo,
        epoch: 4,
        bitrate: 200_000,
        profile: Default::default(),
        layers: Some(LayerTargets {
            primary: 5_000_000,
            low: 200_000,
        }),
    };
    assert_eq!(
        to_value(event).unwrap(),
        json!({"type":"screen_target","epoch":4,"bitrate":200000,"layers":{"primary":5000000,"low":200000}})
    );
    let packet = LayerPacket {
        epoch: 4,
        bitrate: 166_666,
    };
    assert_eq!(LayerPacket::parse(&packet.csrc()), Some(packet));
    for csrc in [
        vec![],
        vec![4],
        vec![4, 0],
        vec![4, u32::MAX],
        vec![4, 200_000, 1],
    ] {
        assert_eq!(LayerPacket::parse(&csrc), None);
    }
    let old_key: ServerEvent = from_value(json!({"type":"screen_keyframe","epoch":4})).unwrap();
    assert!(matches!(
        old_key,
        ServerEvent::ScreenKeyframe { layer: None, .. }
    ));
}

#[test]
fn camera_contract_is_independent_and_legacy_rosters_default_off() {
    use thiscord_shared::{screen::Subscription, voice::*};
    let old:Participant=from_value(json!({"account_id":ID,"username":"a","slot":0,"muted":false,"deafened":false,"can_speak":true})).unwrap();
    assert!(!old.camera_active);
    assert_eq!(old.camera_epoch, 0);
    assert!(old.screen_viewers.is_empty() && old.camera_viewers.is_empty());
    let mut audience = old.clone();
    audience.camera_viewers.push(ID.parse().unwrap());
    let value = to_value(&audience).unwrap();
    assert_eq!(value["camera_viewers"], json!([ID]));
    assert!(value.get("screen_viewers").is_none());
    assert_eq!(
        from_value::<Participant>(value).unwrap().camera_viewers,
        audience.camera_viewers
    );
    let camera = Subscription {
        kind: MediaKind::Camera,
        slot: 0,
        owner: ID.parse().unwrap(),
        epoch: 9,
        bitrate: 1_500_000,
        h264_high: false,
    };
    assert!(camera.valid());
    assert_eq!(to_value(camera).unwrap()["kind"], "camera");
    let keyframe = ClientEvent::ScreenKeyframe {
        kind: MediaKind::Camera,
        slot: 0,
        epoch: 9,
    };
    assert_eq!(
        to_value(keyframe).unwrap(),
        json!({"type":"screen_keyframe","kind":"camera","slot":0,"epoch":9})
    );
    assert_eq!(
        to_value(ClientEvent::Camera { active: true }).unwrap(),
        json!({"type":"camera","active":true})
    );
    for kind in [MediaKind::Microphone, MediaKind::SystemAudio] {
        assert!(!Subscription { kind, ..camera }.valid());
    }
}
