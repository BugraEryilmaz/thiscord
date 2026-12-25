use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use diesel::{connection::SimpleConnection, prelude::*, sql_types::Text};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use thiscord_backend::{api, db, permissions};
use thiscord_shared::{AccountId, permissions::*};
use tower::ServiceExt;
use uuid::Uuid;
// Keep tests that intentionally fill process-wide admission budgets isolated.
static TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[path = "chat/admission.rs"]
mod admission;
#[path = "chat/attachments.rs"]
mod attachments;
#[path = "chat/bots.rs"]
mod bots;
#[path = "chat/friends.rs"]
mod friends;
#[path = "chat/groups.rs"]
mod groups;
#[path = "chat/guild_updates.rs"]
mod guild_updates;
#[path = "chat/members.rs"]
mod members;
#[path = "chat/mentions.rs"]
mod mentions;
#[path = "chat/notifications.rs"]
mod notifications;
#[path = "chat/private_safety.rs"]
mod private_safety;
#[path = "chat/resilience.rs"]
mod resilience;
#[path = "chat/rich.rs"]
mod rich;
#[path = "chat/unread.rs"]
mod unread;
#[path = "chat/voice_edits.rs"]
mod voice_edits;

struct Database {
    connection: PgConnection,
    schema: String,
    pool: db::DbPool,
}
impl Drop for Database {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.connection.batch_execute("ROLLBACK").ok();
        }
        // Sockets from the finished test may still be refreshing (member lists,
        // friends snapshots), so the DROP can be chosen as a deadlock victim.
        let drop = format!("DROP SCHEMA {} CASCADE", self.schema);
        for attempt in 1.. {
            match self.connection.batch_execute(&drop) {
                Ok(()) => break,
                Err(error) if attempt < 5 && error.to_string().contains("deadlock detected") => {
                    std::thread::sleep(std::time::Duration::from_millis(200 * attempt));
                }
                Err(error) => panic!("{error:?}"),
            }
        }
    }
}
fn database() -> Database {
    dotenvy::from_path(concat!(env!("CARGO_MANIFEST_DIR"), "/.env")).ok();
    let value = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL required");
    let mut url = url::Url::parse(&value).unwrap();
    assert!(url.path().ends_with("_test"));
    let mut connection = PgConnection::establish(&value).unwrap();
    let schema = format!("chat_test_{}", Uuid::new_v4().simple());
    connection
        .batch_execute(&format!("CREATE SCHEMA {schema}"))
        .unwrap();
    url.query_pairs_mut()
        .append_pair("options", &format!("-csearch_path={schema}"));
    let pool = db::connect_and_migrate(url.as_str()).unwrap();
    Database {
        connection,
        schema,
        pool,
    }
}
fn user(db: &Database, name: &str) -> (AccountId, String) {
    let id = AccountId::from_uuid(Uuid::new_v4());
    let token = URL_SAFE_NO_PAD.encode(Sha256::digest(Uuid::new_v4().as_bytes()));
    let sid = Uuid::new_v4();
    let mut c = db.pool.get().unwrap();
    diesel::sql_query("INSERT INTO accounts(id,username,email,display_name,email_verified) VALUES($1::uuid,$2,$2||'@example.test',$2||' Profile',TRUE)").bind::<Text,_>(id.to_string()).bind::<Text,_>(name).execute(&mut c).unwrap();
    diesel::sql_query("INSERT INTO identities(account_id,provider,subject,password_hash) VALUES($1::uuid,'password',$1,'test-unused-hash')").bind::<Text,_>(id.to_string()).execute(&mut c).unwrap();
    diesel::sql_query("INSERT INTO sessions(id,account_id,device,reauthenticated_at) VALUES($1::uuid,$2::uuid,'test',now())").bind::<Text,_>(sid.to_string()).bind::<Text,_>(id.to_string()).execute(&mut c).unwrap();
    diesel::sql_query(
        "INSERT INTO session_tokens(token_hash,session_id,active) VALUES($1,$2::uuid,TRUE)",
    )
    .bind::<Text, _>(URL_SAFE_NO_PAD.encode(Sha256::digest(token.as_bytes())))
    .bind::<Text, _>(sid.to_string())
    .execute(&mut c)
    .unwrap();
    remember(name, &token);
    (id, token)
}

/// Tokens of accounts created by `user`, so `change` can accept the invitation
/// an `add_member` sends, as the invitee would. Names repeat across tests.
static TOKENS: std::sync::Mutex<Vec<(String, String)>> = std::sync::Mutex::new(Vec::new());
fn remember(name: &str, token: &str) {
    TOKENS
        .lock()
        .unwrap()
        .push((name.to_ascii_lowercase(), token.to_owned()));
}
/// Accepts `username`'s pending invitation to this guild. Tokens are tried
/// newest first: accounts from other tests' schemas fail authentication here.
async fn accept_invitation(app: &Router, guild_id: &Value, username: &str) {
    let username = username.trim().to_ascii_lowercase();
    let tokens: Vec<String> = TOKENS
        .lock()
        .unwrap()
        .iter()
        .rev()
        .filter(|(name, _)| *name == username)
        .map(|(_, token)| token.clone())
        .collect();
    for token in tokens {
        let accept = json!({"action":"accept_guild_invitation","guild_id":guild_id});
        if call(app, PERMISSIONS_PATH, &token, accept)
            .await
            .0
            .is_success()
        {
            return;
        }
    }
    panic!("{username} could not accept an invitation");
}
async fn call(app: &Router, path: &str, token: &str, command: Value) -> (StatusCode, Value) {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(path)
                .header("content-type", "application/json")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::from(command.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    assert_eq!(response.headers()["cache-control"], "no-store");
    let request_id = response.headers()["x-request-id"]
        .to_str()
        .unwrap()
        .to_owned();
    let body: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 2_000_000).await.unwrap()).unwrap();
    if !status.is_success() {
        assert_eq!(body["request_id"], request_id);
    }
    (status, body)
}
async fn command(app: &Router, token: &str, command: Value, expected: StatusCode) -> Value {
    let (status, body) = call(app, PERMISSIONS_PATH, token, command).await;
    assert_eq!(status, expected, "{body}");
    body
}
async fn change(
    app: &Router,
    token: &str,
    state: &mut Value,
    change: Value,
    expected: StatusCode,
) -> Value {
    // `add_member` invites; the fixture accepts at once, as before (add then accept).
    let invitee = (change["action"] == "add_member" && expected.is_success())
        .then(|| change["username"].as_str().unwrap().to_owned());
    let body=command(app,token,json!({"action":"change","guild_id":state["guild"]["id"],"revision":state["guild"]["revision"],"change":change}),expected).await;
    if body["result"] == "state" {
        *state = body["state"].clone();
    }
    if let Some(invitee) = invitee {
        accept_invitation(app, &state["guild"]["id"], &invitee).await;
        // Accepting bumped the revision again: refresh what the actor can inspect,
        // or keep the actor exactly one revision behind, as a plain change would.
        if body["result"] == "state" {
            let inspect = json!({"action":"inspect","guild_id":state["guild"]["id"]});
            let refreshed = command(app, token, inspect, StatusCode::OK).await;
            *state = refreshed["state"].clone();
            return refreshed;
        }
        state["guild"]["revision"] = json!(state["guild"]["revision"].as_i64().unwrap() + 1);
    }
    body
}

use futures_util::{SinkExt, StreamExt};
use thiscord_shared::chat::*;
use tokio_tungstenite::{
    connect_async,
    tungstenite::{Message as WsMessage, client::IntoClientRequest},
};
async fn chat(app: &Router, token: &str, request: Value, expected: StatusCode) -> Value {
    let (status, body) = call(app, CHAT_PATH, token, request).await;
    assert_eq!(status, expected, "{body}");
    body
}
async fn setup(db: &Database) -> (Router, String, String, AccountId, Value, Value) {
    let (_, owner) = user(db, "owner");
    let (guest_id, guest) = user(db, "guest");
    permissions::bootstrap_owner(&db.pool, "owner").unwrap();
    let app = api::router(
        Some(db.pool.clone()),
        vec!["http://localhost:1420".parse().unwrap()],
    );
    let mut state = command(
        &app,
        &owner,
        json!({"action":"create_guild","name":"chat"}),
        StatusCode::OK,
    )
    .await["state"]
        .clone();
    change(
        &app,
        &owner,
        &mut state,
        json!({"action":"add_member","username":"guest"}),
        StatusCode::OK,
    )
    .await;
    change(
        &app,
        &owner,
        &mut state,
        json!({"action":"create_channel","name":"one","kind":"text"}),
        StatusCode::OK,
    )
    .await;
    let channel = state["channels"][0]["id"].clone();
    (app, owner, guest, guest_id, state, channel)
}
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; CI runs with --include-ignored"]
async fn messages_deduplicate_paginate_moderate_and_isolate() {
    let _guard = TEST_LOCK.lock().await;
    let db = database();
    let (app, owner, guest, guest_id, mut state, channel) = setup(&db).await;
    let guild = state["guild"]["id"].clone();
    let client = Uuid::new_v4();
    let request = json!({"action":"send","guild_id":guild,"channel_id":channel,"client_id":client,"content":"Hello @guest <script>alert(1)</script>"});
    let (first, second) = tokio::join!(
        chat(&app, &owner, request.clone(), StatusCode::OK),
        chat(&app, &owner, request.clone(), StatusCode::OK)
    );
    assert_eq!(first["message"]["id"], second["message"]["id"]);
    assert_eq!(first["message"]["mentions"], json!([guest_id]));
    assert_eq!(first["message"]["username"], "owner");
    assert_eq!(first["message"]["display_name"], "owner Profile");
    assert!(
        state["members"]
            .as_array()
            .unwrap()
            .iter()
            .all(|m| m["display_name"].as_str().unwrap().ends_with(" Profile"))
    );
    let id = first["message"]["id"].clone();
    let unread = chat(
        &app,
        &guest,
        json!({"action":"unread","guild_id":guild}),
        StatusCode::OK,
    )
    .await;
    assert_eq!(unread["channels"][0]["count"], 1);
    assert_eq!(unread["channels"][0]["mentions"], 1);
    let edited=chat(&app,&owner,json!({"action":"edit","guild_id":guild,"channel_id":channel,"message_id":id,"revision":0,"content":"edited"}),StatusCode::OK).await;
    assert_eq!(edited["message"]["revision"], 1);
    let unchanged=chat(&app,&owner,json!({"action":"edit","guild_id":guild,"channel_id":channel,"message_id":id,"revision":1,"content":"edited"}),StatusCode::OK).await;
    assert_eq!(unchanged, edited);
    let retry = chat(&app, &owner, request.clone(), StatusCode::OK).await;
    assert_eq!(retry["message"]["content"], "edited");
    chat(&app,&guest,json!({"action":"edit","guild_id":guild,"channel_id":channel,"message_id":id,"revision":1,"content":"takeover"}),StatusCode::FORBIDDEN).await;
    chat(&app,&owner,json!({"action":"edit","guild_id":guild,"channel_id":channel,"message_id":id,"revision":0,"content":"stale"}),StatusCode::CONFLICT).await;
    for content in ["second", "third"] {
        chat(&app,&owner,json!({"action":"send","guild_id":guild,"channel_id":channel,"client_id":Uuid::new_v4(),"content":content}),StatusCode::OK).await;
    }
    let page = chat(
        &app,
        &guest,
        json!({"action":"history","guild_id":guild,"channel_id":channel,"limit":1}),
        StatusCode::OK,
    )
    .await;
    assert_eq!(page["history"]["messages"][0]["content"], "third");
    assert_eq!(
        page["history"]["messages"][0]["display_name"],
        "owner Profile"
    );
    let older=chat(&app,&guest,json!({"action":"history","guild_id":guild,"channel_id":channel,"limit":1,"before":page["history"]["older"]}),StatusCode::OK).await;
    assert_eq!(older["history"]["messages"][0]["content"], "second");
    chat(&app,&guest,json!({"action":"read","guild_id":guild,"channel_id":channel,"through":page["history"]["messages"][0]["sequence"]}),StatusCode::OK).await;
    #[derive(QueryableByName)]
    struct ReadVersion {
        #[diesel(sql_type = Text)]
        version: String,
    }
    let read_version = || {
        diesel::sql_query("SELECT xmin::text AS version FROM channel_reads WHERE channel_id=$1::uuid AND account_id=$2::uuid")
        .bind::<Text, _>(channel.as_str().unwrap())
        .bind::<Text, _>(guest_id.to_string())
        .get_result::<ReadVersion>(&mut db.pool.get().unwrap()).unwrap().version
    };
    let version = read_version();
    // Equal, older and clamped positions must not even rewrite the marker row.
    for through in [
        page["history"]["messages"][0]["sequence"].as_i64().unwrap(),
        0,
        i64::MAX,
    ] {
        chat(
            &app,
            &guest,
            json!({"action":"read","guild_id":guild,"channel_id":channel,"through":through}),
            StatusCode::OK,
        )
        .await;
        assert_eq!(read_version(), version);
    }
    assert_eq!(
        chat(
            &app,
            &guest,
            json!({"action":"unread","guild_id":guild}),
            StatusCode::OK
        )
        .await["channels"],
        json!([])
    );
    change(
        &app,
        &owner,
        &mut state,
        json!({"action":"create_channel","name":"two","kind":"text"}),
        StatusCode::OK,
    )
    .await;
    let other = state["channels"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] != channel)
        .unwrap()["id"]
        .clone();
    chat(
        &app,
        &owner,
        json!({"action":"delete","guild_id":guild,"channel_id":other,"message_id":id,"revision":1}),
        StatusCode::FORBIDDEN,
    )
    .await;
    let deleted=chat(&app,&owner,json!({"action":"delete","guild_id":guild,"channel_id":channel,"message_id":id,"revision":1}),StatusCode::OK).await;
    assert_eq!(deleted["message"]["content"], "");
    assert_eq!(deleted["message"]["deleted"], true);
    assert_eq!(
        chat(&app, &owner, request, StatusCode::OK).await["message"]["deleted"],
        true
    );
    let (_, outsider) = user(&db, "outsider");
    chat(
        &app,
        &outsider,
        json!({"action":"history","guild_id":guild,"channel_id":channel}),
        StatusCode::FORBIDDEN,
    )
    .await;
    chat(&app,&guest,json!({"action":"send","guild_id":guild,"channel_id":channel,"client_id":Uuid::new_v4(),"content":"x".repeat(4001)}),StatusCode::BAD_REQUEST).await;
    change(&app,&owner,&mut state,json!({"action":"set_override","channel_id":channel,"target":{"kind":"member","id":guest_id},"allow":[],"deny":["view_channel"]}),StatusCode::OK).await;
    chat(
        &app,
        &guest,
        json!({"action":"history","guild_id":guild,"channel_id":channel}),
        StatusCode::FORBIDDEN,
    )
    .await;
}
type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;
async fn open_socket(
    address: std::net::SocketAddr,
    token: &str,
    guild: &Value,
    channel: &Value,
) -> Socket {
    let mut request = format!("ws://{address}{SOCKET_PATH}")
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("origin", "http://localhost:1420".parse().unwrap());
    let (mut socket, _) = connect_async(request).await.unwrap();
    socket.send(WsMessage::Text(json!({"version":1,"event":{"type":"authenticate","token":token,"guild_id":guild,"channel_id":channel}}).to_string().into())).await.unwrap();
    socket
}
async fn event(socket: &mut Socket, kind: &str) -> Value {
    tokio::time::timeout(std::time::Duration::from_secs(6), async {
        loop {
            let incoming = socket.next().await.unwrap().unwrap();
            if let WsMessage::Text(text) = incoming {
                let value: Value = serde_json::from_str(&text).unwrap();
                assert_eq!(value["version"], 1);
                if value["event"]["type"] == kind {
                    return value["event"].clone();
                }
            }
        }
    })
    .await
    .expect("socket event timeout")
}
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; CI runs with --include-ignored"]
async fn sockets_authenticate_reconnect_and_revoke() {
    let _guard = TEST_LOCK.lock().await;
    let db = database();
    let (app, owner, guest, guest_id, mut state, channel) = setup(&db).await;
    let guild = state["guild"]["id"].clone();
    change(
        &app,
        &owner,
        &mut state,
        json!({"action":"create_channel","name":"isolated","kind":"text"}),
        StatusCode::OK,
    )
    .await;
    let isolated = state["channels"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] != channel)
        .unwrap()["id"]
        .clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let router = app.clone();
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    let mut forbidden = format!("ws://{address}{SOCKET_PATH}")
        .into_client_request()
        .unwrap();
    forbidden
        .headers_mut()
        .insert("origin", "https://untrusted.example".parse().unwrap());
    assert!(connect_async(forbidden).await.is_err());
    let mut bad = open_socket(address, "bad", &guild, &channel).await;
    event(&mut bad, "error").await;
    drop(bad);
    let mut socket = open_socket(address, &guest, &guild, &channel).await;
    event(&mut socket, "ready").await;
    // Rejected mutations and random credentials must not disconnect valid clients.
    command(
        &app,
        "invalid",
        json!({"action":"change","guild_id":guild,"revision":0,"change":{"action":"delete"}}),
        StatusCode::UNAUTHORIZED,
    )
    .await;
    let mut invalid = open_socket(address, "invalid", &guild, &channel).await;
    event(&mut invalid, "error").await;
    drop(invalid);
    socket
        .send(WsMessage::Text(
            json!({"version":1,"event":{"type":"ping"}})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
    event(&mut socket, "pong").await;
    socket
        .send(WsMessage::Text(
            json!({"version":1,"event":{"type":"typing","active":true}})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
    let presence = event(&mut socket, "presence").await;
    assert_eq!(presence["members"][0]["account_id"], json!(guest_id));
    assert_eq!(presence["members"][0]["display_name"], "guest Profile");
    chat(&app,&owner,json!({"action":"send","guild_id":guild,"channel_id":isolated,"client_id":Uuid::new_v4(),"content":"not for this subscription"}),StatusCode::OK).await;
    chat(&app,&owner,json!({"action":"send","guild_id":guild,"channel_id":channel,"client_id":Uuid::new_v4(),"content":"live"}),StatusCode::OK).await;
    assert_eq!(
        event(&mut socket, "message").await["message"]["content"],
        "live"
    );
    socket.close(None).await.unwrap();
    drop(socket);
    chat(&app,&owner,json!({"action":"send","guild_id":guild,"channel_id":channel,"client_id":Uuid::new_v4(),"content":"while disconnected"}),StatusCode::OK).await;
    let mut socket = open_socket(address, &guest, &guild, &channel).await;
    assert_eq!(
        event(&mut socket, "ready").await["history"]["messages"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    change(
        &app,
        &owner,
        &mut state,
        json!({"action":"remove_member","account_id":guest_id}),
        StatusCode::OK,
    )
    .await;
    event(&mut socket, "revoked").await;
    drop(socket);
    let mut denied = open_socket(address, &guest, &guild, &channel).await;
    event(&mut denied, "error").await;
    drop(denied);
    let mut socket = open_socket(address, &owner, &guild, &channel).await;
    event(&mut socket, "ready").await;
    change(
        &app,
        &owner,
        &mut state,
        json!({"action":"delete_channel","channel_id":channel}),
        StatusCode::OK,
    )
    .await;
    event(&mut socket, "revoked").await;
    drop(socket);
    let mut socket = open_socket(address, &owner, &guild, &isolated).await;
    event(&mut socket, "ready").await;
    for _ in 0..31 {
        let _ = socket
            .send(WsMessage::Text(
                json!({"version":1,"event":{"type":"ping"}})
                    .to_string()
                    .into(),
            ))
            .await;
    }
    assert_eq!(
        event(&mut socket, "error").await["error"]["code"],
        "rate_limited"
    );
    drop(socket);
    let mut socket = open_socket(address, &owner, &guild, &isolated).await;
    event(&mut socket, "ready").await;
    let (status, _) = call(
        &app,
        thiscord_shared::account::ACCOUNT_PATH,
        &owner,
        json!({"action":"logout"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    event(&mut socket, "revoked").await;
    drop(socket);
    server.abort();
}

async fn session_socket(address: std::net::SocketAddr, token: &str) -> Socket {
    session_socket_with(address, token, "").await
}
async fn session_socket_with(address: std::net::SocketAddr, token: &str, query: &str) -> Socket {
    let mut request = format!("ws://{address}{SOCKET_PATH}{query}")
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("origin", "http://localhost:1420".parse().unwrap());
    let (mut socket, _) = connect_async(request).await.unwrap();
    socket
        .send(WsMessage::Text(
            json!({"version":1,"event":{"type":"connect","token":token}})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
    socket
}
async fn subscribe(socket: &mut Socket, serial: u64, guild: Value, channel: Value) -> Value {
    socket.send(WsMessage::Text(json!({"version":1,"event":{"type":"subscribe","subscription":serial,"guild_id":guild,"channel_id":channel}}).to_string().into())).await.unwrap();
    let ready = event(socket, "subscribed").await;
    assert_eq!(ready["subscription"], serial);
    ready
}
async fn pushed(socket: &mut Socket, serial: u64, kind: &str) -> Value {
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            let update = event(socket, "update").await;
            if update["subscription"] == serial && update["event"]["type"] == kind {
                return update["event"].clone();
            }
        }
    })
    .await
    .expect("commit did not push an update")
}
/// Only clients that ask get binary frames, and only for large ones.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; CI runs with --include-ignored"]
async fn large_frames_are_compressed_for_clients_that_ask() {
    use thiscord_shared::frames::{COMPRESSED_QUERY, expand};
    let _guard = TEST_LOCK.lock().await;
    let db = database();
    let (app, owner, guest, _, state, channel) = setup(&db).await;
    let guild = state["guild"]["id"].clone();
    for n in 0..20 {
        chat(&app, &owner, json!({"action":"send","guild_id":guild,"channel_id":channel,"client_id":Uuid::new_v4(),"content":format!("Message {n}")}), StatusCode::OK).await;
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let request = json!({"version":1,"event":{"type":"subscribe","subscription":1,"guild_id":guild,"channel_id":channel}}).to_string();
    let mut plain = session_socket(address, &guest).await;
    let mut asked = session_socket_with(address, &guest, &format!("?{COMPRESSED_QUERY}")).await;
    let mut histories = vec![];
    for (socket, compressed) in [(&mut plain, false), (&mut asked, true)] {
        // Short frames stay text either way.
        event(socket, "authenticated").await;
        socket
            .send(WsMessage::Text(request.clone().into()))
            .await
            .unwrap();
        let frame = socket.next().await.unwrap().unwrap();
        assert_eq!(matches!(frame, WsMessage::Binary(_)), compressed);
        let json = match frame {
            WsMessage::Binary(frame) => {
                let json = expand(&frame).unwrap();
                assert!(frame.len() * 3 < json.len(), "{} bytes", frame.len());
                json
            }
            frame => frame.into_text().unwrap().to_string(),
        };
        let subscribed: Value = serde_json::from_str(&json).unwrap();
        assert_eq!(subscribed["event"]["type"], "subscribed");
        histories.push(subscribed["event"]["history"]["messages"].clone());
    }
    assert_eq!(histories[0], histories[1]);
    assert_eq!(histories[0].as_array().unwrap().len(), 20);
    server.abort();
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; CI runs with --include-ignored"]
async fn session_socket_subscriptions_push_unread_switch_resync_and_revoke() {
    let _guard = TEST_LOCK.lock().await;
    let db = database();
    let (app, owner, guest, guest_id, mut state, channel) = setup(&db).await;
    let guild = state["guild"]["id"].clone();
    change(
        &app,
        &owner,
        &mut state,
        json!({"action":"create_channel","name":"second","kind":"text"}),
        StatusCode::OK,
    )
    .await;
    let second = state["channels"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] != channel)
        .unwrap()["id"]
        .clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let router = app.clone();
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    let mut invalid = session_socket(address, "invalid").await;
    event(&mut invalid, "error").await;
    let mut socket = session_socket(address, &guest).await;
    event(&mut socket, "authenticated").await;
    // Authentication is independent of selecting a guild or channel.
    assert!(subscribe(&mut socket, 1, Value::Null, Value::Null).await["history"].is_null());
    subscribe(&mut socket, 2, guild.clone(), Value::Null).await;
    assert_eq!(
        pushed(&mut socket, 2, "unread").await["channels"],
        json!([])
    );
    let sent = chat(&app, &owner, json!({"action":"send","guild_id":guild,"channel_id":channel,"client_id":Uuid::new_v4(),"content":"push unread"}), StatusCode::OK).await;
    assert_eq!(
        pushed(&mut socket, 2, "unread").await["channels"][0]["count"],
        1
    );
    let ready = subscribe(&mut socket, 3, guild.clone(), channel.clone()).await;
    assert_eq!(ready["history"]["messages"][0]["content"], "push unread");
    pushed(&mut socket, 3, "unread").await;
    chat(&app, &guest, json!({"action":"read","guild_id":guild,"channel_id":channel,"through":sent["message"]["sequence"]}), StatusCode::OK).await;
    assert_eq!(
        pushed(&mut socket, 3, "unread").await["channels"],
        json!([])
    );
    // Reuse the same transport for another channel; the old channel's body
    // must never arrive under the new subscription ID.
    subscribe(&mut socket, 4, guild.clone(), second.clone()).await;
    pushed(&mut socket, 4, "unread").await;
    chat(&app, &owner, json!({"action":"send","guild_id":guild,"channel_id":channel,"client_id":Uuid::new_v4(),"content":"old channel"}), StatusCode::OK).await;
    chat(&app, &owner, json!({"action":"send","guild_id":guild,"channel_id":second,"client_id":Uuid::new_v4(),"content":"new channel"}), StatusCode::OK).await;
    assert_eq!(
        pushed(&mut socket, 4, "message").await["message"]["content"],
        "new channel"
    );
    socket.close(None).await.unwrap();
    let mut socket = session_socket(address, &guest).await;
    event(&mut socket, "authenticated").await;
    assert_eq!(
        subscribe(&mut socket, 1, guild.clone(), second.clone()).await["history"]["messages"][0]["content"],
        "new channel"
    );
    change(
        &app,
        &owner,
        &mut state,
        json!({"action":"remove_member","account_id":guest_id}),
        StatusCode::OK,
    )
    .await;
    event(&mut socket, "revoked").await;
    let mut denied = session_socket(address, &guest).await;
    event(&mut denied, "authenticated").await;
    denied.send(WsMessage::Text(json!({"version":1,"event":{"type":"subscribe","subscription":1,"guild_id":guild,"channel_id":second}}).to_string().into())).await.unwrap();
    assert_eq!(
        pushed(&mut denied, 1, "error").await["error"]["code"],
        "forbidden"
    );
    drop(denied);
    drop(socket);
    drop(invalid);
    server.abort();
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; CI runs with --include-ignored"]
async fn shared_fanout_keeps_per_account_reactions_and_closes_on_access_changes() {
    let _guard = TEST_LOCK.lock().await;
    let db = database();
    let (app, owner, guest, guest_id, mut state, channel) = setup(&db).await;
    let guild = state["guild"]["id"].clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let router = app.clone();
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    let mut sockets = Vec::new();
    for token in [&guest, &owner] {
        let mut socket = session_socket(address, token).await;
        event(&mut socket, "authenticated").await;
        subscribe(&mut socket, 1, guild.clone(), channel.clone()).await;
        sockets.push(socket);
    }
    // Both subscribers of the channel get every message, in order, whether it
    // came from the channel's shared read or a private one.
    let mut last = Value::Null;
    for n in 0..4 {
        let content = format!("fanout {n}");
        last = chat(&app, &owner, json!({"action":"send","guild_id":guild,"channel_id":channel,"client_id":Uuid::new_v4(),"content":content}), StatusCode::OK).await["message"].clone();
        for socket in &mut sockets {
            assert_eq!(
                pushed(socket, 1, "message").await["message"]["content"],
                content
            );
        }
    }
    // Reaction state is per account, so a reacted message is never served from
    // the shared read: only the reactor sees its own reaction as `mine`.
    chat(&app, &guest, json!({"action":"react","guild_id":guild,"channel_id":channel,"message_id":last["id"],"emoji":"👍","present":true}), StatusCode::OK).await;
    for (socket, mine) in sockets.iter_mut().zip([true, false]) {
        let reacted = pushed(socket, 1, "message").await;
        assert_eq!(reacted["message"]["reactions"][0]["count"], 1);
        assert_eq!(reacted["message"]["reactions"][0]["mine"], mine);
    }
    // A channel permission change inside the reuse window closes the guest's
    // delivery before commit; later messages never reach it.
    change(&app,&owner,&mut state,json!({"action":"set_override","channel_id":channel,"target":{"kind":"member","id":guest_id},"allow":[],"deny":["view_channel"]}),StatusCode::OK).await;
    event(&mut sockets[0], "revoked").await;
    chat(&app, &owner, json!({"action":"send","guild_id":guild,"channel_id":channel,"client_id":Uuid::new_v4(),"content":"after revoke"}), StatusCode::OK).await;
    let after = tokio::time::timeout(std::time::Duration::from_millis(500), async {
        while let Some(Ok(frame)) = sockets[0].next().await {
            if let WsMessage::Text(text) = frame
                && text.contains("after revoke")
            {
                return true;
            }
        }
        false
    })
    .await;
    assert!(
        !matches!(after, Ok(true)),
        "revoked socket received a later message"
    );
    drop(sockets);
    server.abort();
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; CI runs with --include-ignored"]
async fn session_expiry_inside_the_reuse_window_revokes_within_the_recheck() {
    let _guard = TEST_LOCK.lock().await;
    let db = database();
    let (app, owner, guest, guest_id, state, channel) = setup(&db).await;
    let guild = state["guild"]["id"].clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let router = app.clone();
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    let mut socket = session_socket(address, &guest).await;
    event(&mut socket, "authenticated").await;
    subscribe(&mut socket, 1, guild.clone(), channel.clone()).await;
    chat(&app, &owner, json!({"action":"send","guild_id":guild,"channel_id":channel,"client_id":Uuid::new_v4(),"content":"granted"}), StatusCode::OK).await;
    assert_eq!(
        pushed(&mut socket, 1, "message").await["message"]["content"],
        "granted"
    );
    // Expiry is time-based: no access commit closes the grant's epochs, so the
    // ten-second maintenance check is what ends delivery.
    diesel::sql_query("UPDATE sessions SET expires_at=now() WHERE account_id=$1::uuid")
        .bind::<Text, _>(guest_id.to_string())
        .execute(&mut db.pool.get().unwrap())
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(12), async {
        loop {
            let text = match socket.next().await {
                Some(Ok(WsMessage::Text(text))) => text,
                Some(_) => continue,
                None => panic!("socket closed without revocation"),
            };
            if serde_json::from_str::<Value>(&text).unwrap()["event"]["type"] == "revoked" {
                break;
            }
        }
    })
    .await
    .expect("an expired session must stop delivery within the recheck");
    server.abort();
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; CI runs with --include-ignored"]
async fn timeout_revokes_chat_and_expiry_refreshes_composer_permissions() {
    let _guard = TEST_LOCK.lock().await;
    let db = database();
    let (app, owner, guest, guest_id, mut state, channel) = setup(&db).await;
    let guild = state["guild"]["id"].clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(axum::serve(listener, app.clone()).into_future());
    let mut socket = session_socket(address, &guest).await;
    event(&mut socket, "authenticated").await;
    subscribe(&mut socket, 1, guild.clone(), channel.clone()).await;
    change(
        &app,
        &owner,
        &mut state,
        json!({"action":"timeout_member","account_id":guest_id,"duration_seconds":60}),
        StatusCode::OK,
    )
    .await;
    event(&mut socket, "revoked").await;
    let mut socket = session_socket(address, &guest).await;
    event(&mut socket, "authenticated").await;
    let ready = subscribe(&mut socket, 1, guild.clone(), channel.clone()).await;
    assert!(
        !ready["permissions"]
            .as_array()
            .unwrap()
            .contains(&json!("send_messages"))
    );
    assert!(
        ready["permissions"]
            .as_array()
            .unwrap()
            .contains(&json!("read_history"))
    );
    diesel::sql_query("UPDATE guild_moderation SET timeout_until=now()-interval '1 second' WHERE guild_id=$1::uuid AND account_id=$2::uuid").bind::<Text,_>(guild.as_str().unwrap()).bind::<Text,_>(guest_id.to_string()).execute(&mut db.pool.get().unwrap()).unwrap();
    // No mutation notification: the normal maintenance tick must detect expiry.
    tokio::time::timeout(std::time::Duration::from_secs(12), async {
        loop {
            let incoming = socket.next().await.unwrap().unwrap();
            if let WsMessage::Text(text) = incoming {
                let value: Value = serde_json::from_str(&text).unwrap();
                if value["event"]["type"] == "revoked" {
                    break;
                }
            }
        }
    })
    .await
    .expect("timeout expiry did not refresh the socket");
    let mut socket = session_socket(address, &guest).await;
    event(&mut socket, "authenticated").await;
    let ready = subscribe(&mut socket, 1, guild, channel).await;
    assert!(
        ready["permissions"]
            .as_array()
            .unwrap()
            .contains(&json!("send_messages"))
    );
    socket.close(None).await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; CI runs with --include-ignored"]
async fn authorization_readers_share_locks_and_activity_is_coalesced() {
    let _guard = TEST_LOCK.lock().await;
    let db = database();
    let (app, _, guest, guest_id, state, channel) = setup(&db).await;
    let guild = state["guild"]["id"].clone();
    let history = json!({"action":"history","guild_id":guild,"channel_id":channel});
    let mut reader = db.pool.get().unwrap();
    reader.batch_execute("BEGIN").unwrap();
    diesel::sql_query("SELECT id FROM accounts WHERE id=$1::uuid FOR SHARE")
        .bind::<Text, _>(guest_id.to_string())
        .execute(&mut reader)
        .unwrap();
    diesel::sql_query("SELECT id FROM sessions WHERE account_id=$1::uuid FOR SHARE")
        .bind::<Text, _>(guest_id.to_string())
        .execute(&mut reader)
        .unwrap();
    diesel::sql_query("SELECT id FROM guilds WHERE id=$1::uuid FOR SHARE")
        .bind::<Text, _>(guild.as_str().unwrap())
        .execute(&mut reader)
        .unwrap();
    diesel::sql_query("SELECT id FROM channels WHERE id=$1::uuid FOR SHARE")
        .bind::<Text, _>(channel.as_str().unwrap())
        .execute(&mut reader)
        .unwrap();
    // These requests fail with lock_timeout if any routine check still takes
    // FOR UPDATE or writes last_seen_at. Same-session readers must coexist.
    let (a, b) = tokio::join!(
        chat(&app, &guest, history.clone(), StatusCode::OK),
        chat(&app, &guest, history.clone(), StatusCode::OK),
    );
    assert_eq!(a, b);
    command(
        &app,
        &guest,
        json!({"action":"view_guild","guild_id":guild}),
        StatusCode::OK,
    )
    .await;
    reader.batch_execute("ROLLBACK").unwrap();

    #[derive(QueryableByName)]
    struct Activity {
        #[diesel(sql_type = diesel::sql_types::Bool)]
        fresh: bool,
        #[diesel(sql_type = Text)]
        seen: String,
    }
    diesel::sql_query(
        "UPDATE sessions SET last_seen_at=now()-interval '6 minutes' WHERE account_id=$1::uuid",
    )
    .bind::<Text, _>(guest_id.to_string())
    .execute(&mut reader)
    .unwrap();
    chat(&app, &guest, history.clone(), StatusCode::OK).await;
    let activity = |c: &mut PgConnection| {
        diesel::sql_query("SELECT last_seen_at>now()-interval '1 minute' AS fresh,last_seen_at::text AS seen FROM sessions WHERE account_id=$1::uuid").bind::<Text,_>(guest_id.to_string()).get_result::<Activity>(c).unwrap()
    };
    let first = activity(&mut reader);
    assert!(first.fresh);
    chat(&app, &guest, history.clone(), StatusCode::OK).await;
    assert_eq!(first.seen, activity(&mut reader).seen);
    diesel::sql_query(
        "UPDATE sessions SET last_seen_at=now()-interval '8 days' WHERE account_id=$1::uuid",
    )
    .bind::<Text, _>(guest_id.to_string())
    .execute(&mut reader)
    .unwrap();
    chat(&app, &guest, history.clone(), StatusCode::UNAUTHORIZED).await;

    diesel::sql_query("UPDATE sessions SET last_seen_at=now() WHERE account_id=$1::uuid")
        .bind::<Text, _>(guest_id.to_string())
        .execute(&mut reader)
        .unwrap();
    reader.batch_execute("BEGIN").unwrap();
    diesel::sql_query("UPDATE sessions SET revoked=TRUE WHERE account_id=$1::uuid")
        .bind::<Text, _>(guest_id.to_string())
        .execute(&mut reader)
        .unwrap();
    // The optimistic authentication lookup can still see the old committed row;
    // the action's shared session lock must wait and reject the committed revoke.
    let request = call(&app, CHAT_PATH, &guest, history);
    tokio::pin!(request);
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(100), &mut request)
            .await
            .is_err()
    );
    reader.batch_execute("COMMIT").unwrap();
    assert_eq!(request.await.0, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; CI runs with --include-ignored"]
async fn channel_writes_serialize_without_blocking_other_channels() {
    let _guard = TEST_LOCK.lock().await;
    let db = database();
    let (app, owner, guest, _, mut state, first) = setup(&db).await;
    change(
        &app,
        &owner,
        &mut state,
        json!({"action":"create_channel","name":"two","kind":"text"}),
        StatusCode::OK,
    )
    .await;
    let second = state["channels"]
        .as_array()
        .unwrap()
        .iter()
        .find(|ch| ch["id"] != first)
        .unwrap()["id"]
        .clone();
    let guild = state["guild"]["id"].clone();
    let mut writer = db.pool.get().unwrap();
    writer.batch_execute("BEGIN").unwrap();
    diesel::sql_query("SELECT id FROM guilds WHERE id=$1::uuid FOR SHARE")
        .bind::<Text, _>(guild.as_str().unwrap())
        .execute(&mut writer)
        .unwrap();
    diesel::sql_query("SELECT id FROM channels WHERE id=$1::uuid FOR UPDATE")
        .bind::<Text, _>(first.as_str().unwrap())
        .execute(&mut writer)
        .unwrap();
    let sent = chat(&app, &guest, json!({"action":"send","guild_id":guild,"channel_id":second,"client_id":Uuid::new_v4(),"content":"independent channel"}), StatusCode::OK).await;
    chat(
        &app,
        &guest,
        json!({"action":"history","guild_id":guild,"channel_id":second}),
        StatusCode::OK,
    )
    .await;
    writer.batch_execute("ROLLBACK").unwrap();
    let id = sent["message"]["id"].clone();
    let edit = json!({"action":"edit","guild_id":guild,"channel_id":second,"message_id":id,"revision":sent["message"]["revision"],"content":"concurrent edit"});
    let (a, b) = tokio::join!(
        call(&app, CHAT_PATH, &guest, edit.clone()),
        call(&app, CHAT_PATH, &guest, edit)
    );
    assert!(
        (a.0 == StatusCode::OK && b.0 == StatusCode::CONFLICT)
            || (b.0 == StatusCode::OK && a.0 == StatusCode::CONFLICT)
    );
    let client = Uuid::new_v4();
    let send = |channel: &Value| json!({"action":"send","guild_id":guild,"channel_id":channel,"client_id":client,"content":"same key in different channels"});
    let (a, b) = tokio::join!(
        call(&app, CHAT_PATH, &guest, send(&first)),
        call(&app, CHAT_PATH, &guest, send(&second))
    );
    assert!(
        (a.0 == StatusCode::OK && b.0 == StatusCode::CONFLICT)
            || (b.0 == StatusCode::OK && a.0 == StatusCode::CONFLICT)
    );

    // A permission writer excludes readers until commit, after which the waiting
    // reader must evaluate the new grants, not a snapshot taken before the lock.
    writer.batch_execute("BEGIN").unwrap();
    diesel::sql_query("SELECT id FROM guilds WHERE id=$1::uuid FOR UPDATE")
        .bind::<Text, _>(guild.as_str().unwrap())
        .execute(&mut writer)
        .unwrap();
    diesel::sql_query(
        "UPDATE guild_roles SET permissions='[]' WHERE guild_id=$1::uuid AND everyone",
    )
    .bind::<Text, _>(guild.as_str().unwrap())
    .execute(&mut writer)
    .unwrap();
    let request = call(
        &app,
        CHAT_PATH,
        &guest,
        json!({"action":"history","guild_id":guild,"channel_id":second}),
    );
    tokio::pin!(request);
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(100), &mut request)
            .await
            .is_err()
    );
    writer.batch_execute("COMMIT").unwrap();
    assert_eq!(request.await.0, StatusCode::FORBIDDEN);
}

// Hold a real row lock and observe PostgreSQL's waiter list instead of relying
// on a sleep to guess whether a request reached its critical section.
async fn wait_for_blocked(c: &mut PgConnection, expected: i32) {
    #[derive(QueryableByName)]
    struct Count {
        #[diesel(sql_type = diesel::sql_types::Integer)]
        count: i32,
    }
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            let row: Count = diesel::sql_query("WITH RECURSIVE blocked(pid) AS (SELECT pg_backend_pid() UNION SELECT a.pid FROM pg_stat_activity a JOIN blocked b ON b.pid = ANY(pg_blocking_pids(a.pid))) SELECT (count(*)-1)::integer AS count FROM blocked").get_result(c).unwrap();
            if row.count >= expected { break; }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }).await.expect("requests did not reach the held row lock");
}
fn prepare_blocking_test(db: &mut Database) {
    let mut connections: Vec<_> = (0..5).map(|_| db.pool.get().unwrap()).collect();
    for c in &mut connections {
        c.batch_execute("SET lock_timeout = '10s'; SET statement_timeout = '15s'")
            .unwrap();
    }
    db.connection
        .batch_execute(&format!("SET search_path = {}", db.schema))
        .unwrap();
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; CI runs with --include-ignored"]
async fn blocked_account_work_is_bounded_and_cancelled_logout_still_revokes() {
    use std::time::Duration;
    use thiscord_shared::account::ACCOUNT_PATH;
    let _guard = TEST_LOCK.lock().await;
    let mut db = database();
    let (app, owner, guest, _, state, channel) = setup(&db).await;
    prepare_blocking_test(&mut db);
    let guild = state["guild"]["id"].clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(axum::serve(listener, app.clone()).into_future());
    let mut owner_socket = session_socket(address, &owner).await;
    event(&mut owner_socket, "authenticated").await;
    let mut guest_socket = session_socket(address, &guest).await;
    event(&mut guest_socket, "authenticated").await;
    subscribe(&mut guest_socket, 1, guild.clone(), channel.clone()).await;
    db.connection
        .batch_execute("BEGIN; SELECT id FROM accounts WHERE username='owner' FOR UPDATE")
        .unwrap();
    let app_copy = app.clone();
    let token = owner.clone();
    let logout = tokio::spawn(async move {
        call(&app_copy, ACCOUNT_PATH, &token, json!({"action":"logout"})).await
    });
    wait_for_blocked(&mut db.connection, 1).await;
    tokio::time::timeout(Duration::from_secs(2), async {
        assert_eq!(call(&app, ACCOUNT_PATH, &guest, json!({"action":"current"})).await.0, StatusCode::OK);
        command(&app, &guest, json!({"action":"view_guild","guild_id":guild}), StatusCode::OK).await;
        chat(&app, &guest, json!({"action":"send","guild_id":guild,"channel_id":channel,"client_id":Uuid::new_v4(),"content":"unrelated account remains live"}), StatusCode::OK).await;
        assert_eq!(pushed(&mut guest_socket, 1, "message").await["message"]["content"], "unrelated account remains live");
    }).await.expect("an account mutation blocked unrelated HTTP or socket delivery");
    // All four local account workers wait on the same account; excess requests
    // must fail admission immediately rather than joining an unbounded queue.
    let mut waiting = Vec::new();
    for _ in 0..3 {
        let app = app.clone();
        let token = owner.clone();
        waiting.push(tokio::spawn(async move {
            call(&app, ACCOUNT_PATH, &token, json!({"action":"current"})).await
        }));
    }
    wait_for_blocked(&mut db.connection, 4).await;
    let limited = tokio::time::timeout(
        Duration::from_millis(500),
        call(&app, ACCOUNT_PATH, &guest, json!({"action":"current"})),
    )
    .await
    .expect("admission waited behind row locks");
    assert_eq!(limited.0, StatusCode::TOO_MANY_REQUESTS);
    logout.abort();
    let _ = logout.await;
    db.connection.batch_execute("COMMIT").unwrap();
    event(&mut owner_socket, "revoked").await;
    for task in waiting {
        let _ = task.await.unwrap();
    }
    chat(&app, &guest, json!({"action":"send","guild_id":guild,"channel_id":channel,"client_id":Uuid::new_v4(),"content":"unrelated socket survives commit"}), StatusCode::OK).await;
    assert_eq!(
        pushed(&mut guest_socket, 1, "message").await["message"]["content"],
        "unrelated socket survives commit"
    );
    owner_socket.close(None).await.ok();
    guest_socket.close(None).await.ok();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; CI runs with --include-ignored"]
async fn blocked_guild_change_preserves_other_guild_delivery_before_and_after_commit() {
    use std::time::Duration;
    let _guard = TEST_LOCK.lock().await;
    let mut db = database();
    let (app, owner, guest, _, state, channel) = setup(&db).await;
    prepare_blocking_test(&mut db);
    let other = command(
        &app,
        &owner,
        json!({"action":"create_guild","name":"other"}),
        StatusCode::OK,
    )
    .await["state"]
        .clone();
    let guild = state["guild"]["id"].clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(axum::serve(listener, app.clone()).into_future());
    let mut socket = session_socket(address, &guest).await;
    event(&mut socket, "authenticated").await;
    subscribe(&mut socket, 1, guild.clone(), channel.clone()).await;
    let mut affected = session_socket(address, &owner).await;
    event(&mut affected, "authenticated").await;
    subscribe(&mut affected, 1, other["guild"]["id"].clone(), Value::Null).await;
    db.connection.batch_execute("BEGIN").unwrap();
    diesel::sql_query("SELECT id FROM guilds WHERE id=$1::uuid FOR UPDATE")
        .bind::<Text, _>(other["guild"]["id"].as_str().unwrap())
        .execute(&mut db.connection)
        .unwrap();
    let app_copy = app.clone();
    let token = owner.clone();
    let mutation = tokio::spawn(async move {
        command(&app_copy, &token, json!({"action":"change","guild_id":other["guild"]["id"],"revision":other["guild"]["revision"],"change":{"action":"rename","name":"changed"}}), StatusCode::OK).await
    });
    wait_for_blocked(&mut db.connection, 1).await;
    tokio::time::timeout(Duration::from_secs(2), async {
        command(&app, &guest, json!({"action":"view_guild","guild_id":guild}), StatusCode::OK).await;
        chat(&app, &guest, json!({"action":"send","guild_id":guild,"channel_id":channel,"client_id":Uuid::new_v4(),"content":"other guild is live"}), StatusCode::OK).await;
        pushed(&mut socket, 1, "message").await;
    }).await.expect("guild mutation blocked an unrelated guild");
    db.connection.batch_execute("COMMIT").unwrap();
    mutation.await.unwrap();
    event(&mut affected, "revoked").await;
    chat(&app, &guest, json!({"action":"send","guild_id":guild,"channel_id":channel,"client_id":Uuid::new_v4(),"content":"still subscribed"}), StatusCode::OK).await;
    assert_eq!(
        pushed(&mut socket, 1, "message").await["message"]["content"],
        "still subscribed"
    );
    socket.close(None).await.ok();
    affected.close(None).await.ok();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; CI runs with --include-ignored"]
async fn moderation_foreign_keys_do_not_deadlock_with_pending_history() {
    let _guard = TEST_LOCK.lock().await;
    let mut db = database();
    let (app, _, guest, guest_id, state, channel) = setup(&db).await;
    prepare_blocking_test(&mut db);
    let guild = state["guild"]["id"].as_str().unwrap().to_owned();
    db.connection
        .batch_execute("BEGIN; SET LOCAL statement_timeout = '2s'")
        .unwrap();
    diesel::sql_query("SELECT id FROM guilds WHERE id=$1::uuid FOR UPDATE")
        .bind::<Text, _>(&guild)
        .execute(&mut db.connection)
        .unwrap();
    let request = json!({"action":"history","guild_id":guild,"channel_id":channel});
    let history = tokio::spawn(async move { chat(&app, &guest, request, StatusCode::OK).await });
    wait_for_blocked(&mut db.connection, 1).await;
    // History holds its account lock while waiting for the guild. A moderator
    // holding that guild must still be able to reference the target account.
    diesel::sql_query("INSERT INTO guild_moderation(guild_id,account_id,voice_revision) VALUES($1::uuid,$2::uuid,1)")
        .bind::<Text,_>(&guild).bind::<Text,_>(guest_id.to_string()).execute(&mut db.connection)
        .expect("moderation foreign key blocked behind the waiting reader's account lock");
    db.connection.batch_execute("COMMIT").unwrap();
    history.await.unwrap();
}

async fn quiet(socket: &mut Socket) {
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(200), socket.next())
            .await
            .is_err(),
        "unexpected socket update"
    );
}
async fn typing(socket: &mut Socket, active: bool) {
    socket
        .send(WsMessage::Text(
            json!({"version":1,"event":{"type":"typing","active":active}})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; CI runs with --include-ignored"]
async fn presence_transitions_and_read_acknowledgements_do_not_echo() {
    let _guard = TEST_LOCK.lock().await;
    let db = database();
    let (app, owner, guest, guest_id, state, channel) = setup(&db).await;
    let guild = state["guild"]["id"].clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(axum::serve(listener, app.clone()).into_future());
    let mut viewer = session_socket(address, &owner).await;
    event(&mut viewer, "authenticated").await;
    subscribe(&mut viewer, 1, guild.clone(), channel.clone()).await;
    pushed(&mut viewer, 1, "presence").await;
    let mut first = session_socket(address, &guest).await;
    event(&mut first, "authenticated").await;
    subscribe(&mut first, 1, guild.clone(), channel.clone()).await;
    pushed(&mut first, 1, "presence").await;
    assert_eq!(
        pushed(&mut viewer, 1, "presence").await["members"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    // A second device doesn't change the account's visible presence.
    let mut second = session_socket(address, &guest).await;
    event(&mut second, "authenticated").await;
    subscribe(&mut second, 1, guild.clone(), channel.clone()).await;
    pushed(&mut second, 1, "presence").await;
    quiet(&mut viewer).await;
    // Fail the socket if a presence-only wake queries either history or unread.
    // Only this test's temporary schema is affected.
    db.pool.get().unwrap().batch_execute("ALTER TABLE messages RENAME TO parked_messages; ALTER TABLE message_events RENAME TO parked_events").unwrap();
    typing(&mut first, true).await;
    let online = pushed(&mut viewer, 1, "presence").await;
    assert!(
        online["members"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["account_id"] == json!(guest_id) && m["typing"] == true)
    );
    pushed(&mut first, 1, "presence").await;
    pushed(&mut second, 1, "presence").await;
    typing(&mut first, true).await;
    quiet(&mut viewer).await;
    typing(&mut first, false).await;
    let online = pushed(&mut viewer, 1, "presence").await;
    assert!(
        online["members"]
            .as_array()
            .unwrap()
            .iter()
            .all(|m| m["typing"] == false)
    );
    pushed(&mut first, 1, "presence").await;
    pushed(&mut second, 1, "presence").await;
    typing(&mut first, false).await;
    quiet(&mut viewer).await;
    // Expiry also produces exactly one state transition, without another write.
    typing(&mut first, true).await;
    pushed(&mut viewer, 1, "presence").await;
    pushed(&mut first, 1, "presence").await;
    pushed(&mut second, 1, "presence").await;
    let expired = tokio::time::timeout(std::time::Duration::from_secs(6), async {
        loop {
            let incoming = viewer.next().await.unwrap().unwrap();
            if let WsMessage::Text(text) = incoming {
                let value: Value = serde_json::from_str(&text).unwrap();
                if value["event"]["event"]["type"] == "presence" {
                    break value["event"]["event"].clone();
                }
            }
        }
    })
    .await
    .unwrap();
    assert!(
        expired["members"]
            .as_array()
            .unwrap()
            .iter()
            .all(|m| m["typing"] == false)
    );
    pushed(&mut first, 1, "presence").await;
    pushed(&mut second, 1, "presence").await;
    quiet(&mut viewer).await;
    db.pool.get().unwrap().batch_execute("ALTER TABLE parked_messages RENAME TO messages; ALTER TABLE parked_events RENAME TO message_events").unwrap();
    let request = json!({"action":"send","guild_id":guild,"channel_id":channel,"client_id":Uuid::new_v4(),"content":"read on both devices"});
    let sent = chat(&app, &owner, request.clone(), StatusCode::OK).await;
    pushed(&mut viewer, 1, "message").await;
    pushed(&mut first, 1, "message").await;
    pushed(&mut second, 1, "message").await;
    pushed(&mut first, 1, "unread").await;
    pushed(&mut second, 1, "unread").await;
    // Neither an exact send retry nor read acknowledgements may poll history.
    db.pool
        .get()
        .unwrap()
        .batch_execute("ALTER TABLE message_events RENAME TO parked_events")
        .unwrap();
    chat(&app, &owner, request, StatusCode::OK).await;
    let unchanged = chat(&app, &owner, json!({"action":"edit","guild_id":guild,"channel_id":channel,"message_id":sent["message"]["id"],"revision":sent["message"]["revision"],"content":"read on both devices"}), StatusCode::OK).await;
    assert_eq!(unchanged, sent);
    quiet(&mut viewer).await;
    let read = json!({"action":"read","guild_id":guild,"channel_id":channel,"through":sent["message"]["sequence"]});
    for _ in 0..4 {
        chat(&app, &guest, read.clone(), StatusCode::OK).await;
    }
    assert_eq!(pushed(&mut first, 1, "unread").await["channels"], json!([]));
    assert_eq!(
        pushed(&mut second, 1, "unread").await["channels"],
        json!([])
    );
    quiet(&mut viewer).await;
    quiet(&mut first).await;
    quiet(&mut second).await;
    db.pool
        .get()
        .unwrap()
        .batch_execute("ALTER TABLE parked_events RENAME TO message_events")
        .unwrap();
    first.close(None).await.unwrap();
    quiet(&mut viewer).await;
    second.close(None).await.unwrap();
    assert_eq!(
        pushed(&mut viewer, 1, "presence").await["members"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    viewer.close(None).await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; CI runs with --include-ignored"]
async fn cancelled_http_handler_still_publishes_committed_message() {
    let _guard = TEST_LOCK.lock().await;
    let db = database();
    let (app, owner, guest, _, state, channel) = setup(&db).await;
    let guild = state["guild"]["id"].clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(axum::serve(listener, app.clone()).into_future());
    let mut socket = session_socket(address, &guest).await;
    event(&mut socket, "authenticated").await;
    subscribe(&mut socket, 1, guild.clone(), channel.clone()).await;
    pushed(&mut socket, 1, "presence").await;

    // Pause the worker at COMMIT, after the message and event were written.
    // This deferred trigger exists only in this test's isolated schema.
    let key = (Uuid::new_v4().as_u128() & i64::MAX as u128) as i64;
    let mut blocker = db.pool.get().unwrap();
    blocker.batch_execute(&format!("CREATE FUNCTION pause_chat_commit() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN PERFORM pg_advisory_xact_lock({key}); RETURN NEW; END $$; CREATE CONSTRAINT TRIGGER pause_chat_commit AFTER INSERT ON messages DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION pause_chat_commit(); BEGIN; SELECT pg_advisory_xact_lock({key});")).unwrap();
    #[derive(QueryableByName)]
    struct Pid {
        #[diesel(sql_type = diesel::sql_types::Integer)]
        pid: i32,
    }
    #[derive(QueryableByName)]
    struct Observed {
        #[diesel(sql_type = diesel::sql_types::Bool)]
        value: bool,
    }
    let pid = diesel::sql_query("SELECT pg_backend_pid() AS pid")
        .get_result::<Pid>(&mut blocker)
        .unwrap()
        .pid;
    let client = Uuid::new_v4();
    let request = json!({"action":"send","guild_id":guild,"channel_id":channel,"client_id":client,"content":"committed after cancellation"});
    let router = app.clone();
    let handler = tokio::spawn(async move { call(&router, CHAT_PATH, &owner, request).await });
    let mut observer = db.pool.get().unwrap();
    let waiting = tokio::time::timeout(std::time::Duration::from_millis(750), async {
        loop {
            let waiting = diesel::sql_query("SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid))) AS value")
                .bind::<diesel::sql_types::Integer, _>(pid).get_result::<Observed>(&mut observer).unwrap().value;
            if waiting { break; }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    }).await;
    handler.abort();
    let cancelled = handler.await;
    blocker.batch_execute("ROLLBACK").unwrap();
    assert!(waiting.is_ok(), "worker never reached the commit barrier");
    assert!(cancelled.unwrap_err().is_cancelled());

    // Establish that the detached worker committed even if delivery is broken.
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            let committed = diesel::sql_query("SELECT EXISTS(SELECT 1 FROM messages m JOIN message_events e ON e.message_id=m.id WHERE m.client_id=$1::uuid) AS value")
                .bind::<Text, _>(client.to_string()).get_result::<Observed>(&mut observer).unwrap().value;
            if committed { break; }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    }).await.expect("cancelled request did not commit its message and event");
    let update = pushed(&mut socket, 1, "message").await;
    assert_eq!(update["message"]["client_id"], json!(client));
    assert_eq!(update["message"]["content"], "committed after cancellation");
    assert_eq!(
        pushed(&mut socket, 1, "unread").await["channels"][0]["count"],
        1
    );
    socket.close(None).await.unwrap();
    server.abort();
    let _ = server.await;
}

fn extra_session(db: &Database, account: AccountId) -> String {
    let token = URL_SAFE_NO_PAD.encode(Sha256::digest(Uuid::new_v4().as_bytes()));
    let session = Uuid::new_v4();
    let mut c = db.pool.get().unwrap();
    diesel::sql_query("INSERT INTO sessions(id,account_id,device,reauthenticated_at) VALUES($1::uuid,$2::uuid,'second',now())")
        .bind::<Text,_>(session.to_string()).bind::<Text,_>(account.to_string()).execute(&mut c).unwrap();
    diesel::sql_query(
        "INSERT INTO session_tokens(token_hash,session_id,active) VALUES($1,$2::uuid,TRUE)",
    )
    .bind::<Text, _>(URL_SAFE_NO_PAD.encode(Sha256::digest(token.as_bytes())))
    .bind::<Text, _>(session.to_string())
    .execute(&mut c)
    .unwrap();
    token
}
async fn connected(socket: &mut Socket) {
    socket
        .send(WsMessage::Text(
            json!({"version":1,"event":{"type":"ping"}})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
    event(socket, "pong").await;
}
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; CI runs with --include-ignored"]
async fn invalidation_targets_sessions_accounts_and_current_guild_subscriptions() {
    let _guard = TEST_LOCK.lock().await;
    use thiscord_shared::account::ACCOUNT_PATH;
    let db = database();
    let (app, owner, guest, guest_id, mut state, channel) = setup(&db).await;
    let guild = state["guild"]["id"].clone();
    let second_guest = extra_session(&db, guest_id);
    let (_, unrelated) = user(&db, "unrelated");
    let mut other = command(
        &app,
        &owner,
        json!({"action":"create_guild","name":"other"}),
        StatusCode::OK,
    )
    .await["state"]
        .clone();
    change(
        &app,
        &owner,
        &mut other,
        json!({"action":"add_member","username":"guest"}),
        StatusCode::OK,
    )
    .await;
    let other_guild = other["guild"]["id"].clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let router = app.clone();
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    let mut legacy = open_socket(address, &owner, &guild, &channel).await;
    event(&mut legacy, "ready").await;
    let mut selected = session_socket(address, &guest).await;
    event(&mut selected, "authenticated").await;
    subscribe(&mut selected, 1, guild.clone(), channel.clone()).await;
    let mut idle = session_socket(address, &guest).await;
    event(&mut idle, "authenticated").await;
    let mut second = session_socket(address, &second_guest).await;
    event(&mut second, "authenticated").await;
    subscribe(&mut second, 1, other_guild.clone(), Value::Null).await;

    assert_eq!(
        call(&app, ACCOUNT_PATH, &unrelated, json!({"action":"rotate"}))
            .await
            .0,
        StatusCode::OK
    );
    for socket in [&mut legacy, &mut selected, &mut idle, &mut second] {
        connected(socket).await;
    }
    // A member mutation is confined to this account in this guild.
    change(
        &app,
        &owner,
        &mut state,
        json!({"action":"timeout_member","account_id":guest_id,"duration_seconds":60}),
        StatusCode::OK,
    )
    .await;
    event(&mut selected, "revoked").await;
    for socket in [&mut legacy, &mut idle, &mut second] {
        connected(socket).await;
    }

    // Switching subscriptions removes the old guild from the connection scope.
    subscribe(&mut second, 2, guild.clone(), Value::Null).await;
    change(
        &app,
        &owner,
        &mut other,
        json!({"action":"rename","name":"renamed"}),
        StatusCode::OK,
    )
    .await;
    for socket in [&mut legacy, &mut idle, &mut second] {
        connected(socket).await;
    }
    subscribe(&mut second, 3, other_guild.clone(), Value::Null).await;
    change(
        &app,
        &owner,
        &mut other,
        json!({"action":"rename","name":"renamed again"}),
        StatusCode::OK,
    )
    .await;
    event(&mut second, "revoked").await;
    connected(&mut legacy).await;
    connected(&mut idle).await;
    let mut second = session_socket(address, &second_guest).await;
    event(&mut second, "authenticated").await;

    // Rotation and replay revoke only the selected session, even across devices
    // belonging to the same account; idle authenticated sockets are included.
    let (status, rotated) = call(&app, ACCOUNT_PATH, &guest, json!({"action":"rotate"})).await;
    assert_eq!(status, StatusCode::OK);
    event(&mut idle, "revoked").await;
    connected(&mut second).await;
    connected(&mut legacy).await;
    let mut rotated_socket =
        session_socket(address, rotated["session"]["token"].as_str().unwrap()).await;
    event(&mut rotated_socket, "authenticated").await;
    assert_eq!(
        call(&app, ACCOUNT_PATH, &guest, json!({"action":"current"}))
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    event(&mut rotated_socket, "revoked").await;
    connected(&mut second).await;
    connected(&mut legacy).await;

    assert_eq!(
        call(
            &app,
            ACCOUNT_PATH,
            &second_guest,
            json!({"action":"logout_all"})
        )
        .await
        .0,
        StatusCode::OK
    );
    event(&mut second, "revoked").await;
    connected(&mut legacy).await;
    legacy.close(None).await.unwrap();
    drop((legacy, selected, idle, second, rotated_socket));
    server.abort();
    let _ = server.await;
}
