pub(crate) mod access;
pub(crate) mod attachments;
mod feed;
pub(crate) mod image_size;
pub(crate) mod members;
pub use attachments::start_cleanup as start_attachment_cleanup;
pub use image_size::start_backfill as start_image_size_backfill;
mod notifications;
mod rich;
mod session;
pub(crate) mod store;
use crate::{
    auth::{self, Failure},
    db::DbPool,
};
use axum::{
    Extension, Json, Router,
    extract::{
        ConnectInfo, DefaultBodyLimit, State, WebSocketUpgrade,
        rejection::JsonRejection,
        ws::{Message, WebSocket, rejection::WebSocketUpgradeRejection},
    },
    http::{HeaderMap, HeaderValue},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use notifications::notifications;
use std::{
    net::SocketAddr,
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};
use thiscord_shared::{
    ApiError, ErrorCode, RequestId,
    chat::*,
    permissions::{PERMISSION_SET, Permission},
};
use tokio::sync::Semaphore;
use uuid::Uuid;

fn guild_updates() -> &'static tokio::sync::broadcast::Sender<thiscord_shared::GuildId> {
    static UPDATES: OnceLock<tokio::sync::broadcast::Sender<thiscord_shared::GuildId>> =
        OnceLock::new();
    UPDATES.get_or_init(|| tokio::sync::broadcast::channel(64).0)
}
/// Call after a guild presentation change (name/icon) commits. Opted-in sockets
/// check current membership before forwarding the ID-only hint. Single process only.
pub(crate) fn guild_updated(guild: thiscord_shared::GuildId) {
    let _ = guild_updates().send(guild);
}

/// `sockets` bounds concurrently connected sockets of this type (see `limits`).
pub fn router(origins: Vec<HeaderValue>, sockets: usize) -> Router<Option<DbPool>> {
    Router::new()
        .route(CHAT_PATH, post(handle))
        .route(SOCKET_PATH, get(upgrade))
        .layer(Extension(Arc::new(origins)))
        .layer(Extension(crate::limits::Admission::new(
            sockets,
            crate::limits::Caps::SOCKETS,
        )))
        .layer(DefaultBodyLimit::max(32 * 1024))
        .merge(attachments::router())
}
async fn handle(
    State(pool): State<Option<DbPool>>,
    Extension(id): Extension<RequestId>,
    headers: HeaderMap,
    body: Result<Json<ChatRequest>, JsonRejection>,
) -> Response {
    let result = async {
        let Json(command) = body.map_err(|_| Failure::Invalid("Invalid chat request"))?;
        let pool = pool.ok_or(Failure::Unavailable)?;
        let token = auth::actor_bearer(&headers);
        static WORKERS: OnceLock<Arc<Semaphore>> = OnceLock::new();
        let permit = WORKERS
            .get_or_init(|| Arc::new(Semaphore::new(8)))
            .clone()
            .try_acquire_owned()
            .map_err(|_| Failure::Limited)?;
        crate::performance::blocking(move || {
            let _permit = permit;
            let (response, change) = store::dispatch(&pool, &token, command)?;
            // A started blocking worker survives cancellation of the HTTP future.
            // Publish after commit here so its durable write still reaches sockets.
            if let Some(change) = change {
                notifications().publish(change);
            }
            Ok::<_, Failure>(response)
        })
        .await
        .map_err(|_| Failure::Unavailable)?
    }
    .await;
    let mut response = match result {
        Ok(body) => Json(body).into_response(),
        Err(e) => e.response(id),
    };
    response
        .headers_mut()
        .insert("cache-control", "no-store".parse().unwrap());
    response
}
// Each axum extractor is an argument.
#[allow(clippy::too_many_arguments)]
async fn upgrade(
    State(pool): State<Option<DbPool>>,
    Extension(id): Extension<RequestId>,
    Extension(origins): Extension<Arc<Vec<HeaderValue>>>,
    Extension(admission): Extension<crate::limits::Admission>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    Extension(shutdown): Extension<crate::shutdown::Shutdown>,
    uri: axum::http::Uri,
    headers: HeaderMap,
    ws: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Response {
    if !headers.get("origin").is_some_and(|o| origins.contains(o)) {
        return Failure::Forbidden.response(id);
    }
    // A restarting server takes no new sockets; clients retry the next process.
    let Some(pool) = pool.filter(|_| !shutdown.draining()) else {
        return Failure::Unavailable.response(id);
    };
    let restart = Restart {
        notice: uri
            .query()
            .is_some_and(|query| query.split('&').any(|pair| pair == RESTART_NOTICE_QUERY)),
        shutdown,
    };
    let Ok(ws) = ws else {
        return Failure::Invalid("Invalid WebSocket upgrade").response(id);
    };
    // A pending slot until the first frame authenticates (see `limits`).
    let Some(ticket) = admission.pending(peer.map(|p| p.0.0), &headers) else {
        return Failure::Limited.response(id);
    };
    // Web client: cookie-derived bearer, used only when the frame token is empty.
    let upgrade_token = auth::bearer(&headers);
    ws.max_message_size(16 * 1024)
        .max_frame_size(16 * 1024)
        .on_upgrade(move |socket| serve(socket, pool, id, upgrade_token, restart, ticket))
}
/// Refusal of an authenticated socket whose account is at its connection cap,
/// or that lost the race for the last slot. Clients retry it like a 429.
fn limited(id: RequestId) -> ServerEvent {
    error(
        id,
        ErrorCode::RateLimited,
        "Too many connections; try again soon",
    )
}
/// How a socket learns of a planned restart: `Restarting` if it opted in with
/// `RESTART_NOTICE_QUERY`, then a close with code 1012 either way.
struct Restart {
    shutdown: crate::shutdown::Shutdown,
    notice: bool,
}
async fn send(socket: &mut WebSocket, event: ServerEvent) -> Result<(), ()> {
    let data = serde_json::to_string(&ServerFrame {
        version: SOCKET_VERSION,
        event,
    })
    .map_err(|_| ())?;
    tokio::time::timeout(
        Duration::from_secs(2),
        socket.send(Message::Text(data.into())),
    )
    .await
    .map_err(|_| ())?
    .map_err(|_| ())
}
fn error(id: RequestId, code: ErrorCode, message: &str) -> ServerEvent {
    ServerEvent::Error {
        error: ApiError {
            code,
            message: message.into(),
            request_id: id,
            fields: vec![],
            reauthenticate: false,
            session: None,
        },
    }
}
fn frame(message: Message) -> Option<ClientEvent> {
    let Message::Text(text) = message else {
        return None;
    };
    let frame: ClientFrame = serde_json::from_str(&text).ok()?;
    (frame.version == SOCKET_VERSION).then_some(frame.event)
}
async fn socket_access(pool: &DbPool, token: &str) -> Result<access::SocketAccess, Failure> {
    let p = pool.clone();
    let t = token.to_owned();
    let session = crate::performance::blocking(move || {
        auth::store::token_session(&mut *auth::store::connection(&p)?, &t)
    })
    .await
    .map_err(|_| Failure::Unavailable)??;
    Ok(access::SocketAccess {
        account_id: session.account_id,
        account: access::account(session.account_id),
        session: access::session(session.id),
    })
}

async fn serve(
    mut socket: WebSocket,
    pool: DbPool,
    id: RequestId,
    upgrade_token: String,
    restart: Restart,
    mut ticket: crate::limits::Ticket,
) {
    let first = tokio::time::timeout(Duration::from_secs(5), socket.recv()).await;
    let Ok(Some(Ok(message))) = first else {
        return;
    };
    let event = frame(message);
    if let Some(ClientEvent::Connect {
        token,
        guild_updates,
        permission_set,
    }) = event
    {
        let token = auth::socket_token(token, &upgrade_token);
        // Released clients send no set and reject newer permission names.
        let set = permission_set.unwrap_or(1).clamp(1, PERMISSION_SET);
        session::serve(socket, pool, id, token, guild_updates, set, restart, ticket).await;
        return;
    }
    let Some(ClientEvent::Authenticate {
        token,
        guild_id,
        channel_id,
    }) = event
    else {
        let _ = send(
            &mut socket,
            error(
                id,
                ErrorCode::BadRequest,
                "Authenticate with socket version 1 first",
            ),
        )
        .await;
        return;
    };
    let token = auth::socket_token(token, &upgrade_token);
    let Ok(account_access) = socket_access(&pool, &token).await else {
        let _ = send(
            &mut socket,
            error(id, ErrorCode::Unauthorized, "Sign in again"),
        )
        .await;
        return;
    };
    let guild_access = access::guild(guild_id);
    let mut changed = account_access.account.subscribe();
    let mut session_changed = account_access.session.subscribe();
    let member_access = access::member(guild_id, account_access.account_id);
    let mut member_changed = member_access.subscribe();
    let mut guild_changed = guild_access.subscribe();
    let connection_id = Uuid::new_v4();
    let mut cursor;
    {
        let Some(snapshot) = account_access.snapshot(Some(&guild_access), Some(&member_access))
        else {
            return;
        };
        if changed.has_changed().unwrap_or(true) {
            return;
        }
        let p = pool.clone();
        let t = token.clone();
        let ready = crate::performance::blocking(move || {
            let session = auth::store::authenticate(&mut *auth::store::connection(&p)?, &t)?;
            auth::store::rate_limit(&p, &format!("socket:{}", session.account_id), None, true)?;
            store::checked(
                &p,
                &t,
                guild_id,
                Some(channel_id),
                Some(Permission::ReadHistory),
                |c, actor, _| {
                    store::history(c, guild_id, channel_id, None, Default::default(), actor)
                },
            )
        })
        .await;
        let Ok(Ok(history)) = ready else {
            let _ = send(
                &mut socket,
                error(
                    id,
                    ErrorCode::Forbidden,
                    "Session or channel access is unavailable",
                ),
            )
            .await;
            return;
        };
        if !ticket.promote(account_access.account_id) {
            let _ = send(&mut socket, limited(id)).await;
            return;
        }
        let Some(_delivery) = snapshot.deliver() else {
            return;
        };
        cursor = history.event_cursor;
        if send(&mut socket, ServerEvent::Ready { history })
            .await
            .is_err()
        {
            return;
        }
    }
    let mut tick = tokio::time::interval(Duration::from_millis(750));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last_seen = Instant::now();
    let mut window = Instant::now();
    let mut count = 0u32;
    let mut typing = None;
    let mut last_members = Vec::new();
    loop {
        tokio::select! {biased;
            _=session_changed.changed()=>{let _=send(&mut socket,ServerEvent::Revoked{}).await;break;}
            _=member_changed.changed()=>{let _=send(&mut socket,ServerEvent::Revoked{}).await;break;}
            _=guild_changed.changed()=>{let _=send(&mut socket,ServerEvent::Revoked{}).await;break;}
            _=changed.changed()=>{let _=send(&mut socket,ServerEvent::Revoked{}).await;break;}
            message=socket.recv()=>{
                let Some(Ok(message))=message else{break;};
                if matches!(message,Message::Close(_)){break;}
                if window.elapsed()>Duration::from_secs(10){window=Instant::now();count=0;}
                count+=1;if count>30{let _=send(&mut socket,error(id,ErrorCode::RateLimited,"Socket event limit exceeded")).await;break;}
                last_seen=Instant::now();
                match frame(message){
                    Some(ClientEvent::Ping{})=>{if send(&mut socket,ServerEvent::Pong{}).await.is_err(){break;}}
                    Some(ClientEvent::Typing{active})=>typing=Some(active),
                    _=>{let _=send(&mut socket,error(id,ErrorCode::BadRequest,"Invalid socket event")).await;break;}
                }
            }
            _=tick.tick()=>{
                if last_seen.elapsed()>Duration::from_secs(35){break;}
                let Some(snapshot) = account_access.snapshot(Some(&guild_access), Some(&member_access)) else { let _=send(&mut socket,ServerEvent::Revoked{}).await;break; };
                if changed.has_changed().unwrap_or(true){let _=send(&mut socket,ServerEvent::Revoked{}).await;break;}
                let p=pool.clone();let t=token.clone();let active=typing.take();
                let result=crate::performance::blocking(move||store::poll(&p,&t,guild_id,channel_id,cursor,connection_id,active)).await;
                let Ok(Ok(poll))=result else{let _=send(&mut socket,ServerEvent::Revoked{}).await;break;};
                let Some(_delivery) = snapshot.deliver() else { let _=send(&mut socket,ServerEvent::Revoked{}).await;break; };
                let delivery=async {
                    for (seq,message) in poll.events{send(&mut socket,ServerEvent::Message{message:Box::new(message),cursor:seq}).await?;cursor=seq;}
                    if poll.members!=last_members{last_members=poll.members.clone();send(&mut socket,ServerEvent::Presence{members:poll.members}).await?;}
                    Ok::<(),()>(())
                };
                if !matches!(tokio::time::timeout(Duration::from_secs(2),delivery).await,Ok(Ok(()))){break;}
            }
        }
    }
    let _ = tokio::time::timeout(Duration::from_secs(1), socket.send(Message::Close(None))).await;
    let _ = crate::performance::blocking(move || store::cleanup(&pool, connection_id)).await;
}
