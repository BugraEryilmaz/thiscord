//! Automatic voice diagnostic reports (`docs/diagnostic-reports.md`): the watch
//! list, uploads from watched desktops and the admin views. Report contents are
//! never logged. Only fixed SQL reaches the store helpers; values are bound.
use crate::{
    admin::audio::instance_admin,
    auth::{
        self, Failure,
        store::{self, connection, execute, query},
    },
    db::DbPool,
};
use axum::{
    Extension, Json, Router,
    extract::{
        DefaultBodyLimit, Path, Query, State,
        rejection::{JsonRejection, QueryRejection},
    },
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use diesel::{Connection, PgConnection};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    sync::{Arc, OnceLock},
};
use thiscord_shared::{
    AccountId, RequestId, account::normalize_username, diagnostics::*, pagination::PageCursor,
    pagination::PageSize,
};
use tokio::sync::Semaphore;

/// Reports one account may upload per rolling hour.
const HOURLY_REPORTS: u32 = 20;
/// Newest reports kept per account; older ones are pruned at upload.
const KEPT_REPORTS: u32 = 100;
const WATCH_BODY_BYTES: usize = 16 * 1024;

/// Routes for any signed-in person's desktop app.
pub fn router() -> Router<Option<DbPool>> {
    Router::new().route(DIRECTIVE_PATH, get(directive)).merge(
        Router::new()
            .route(REPORTS_PATH, post(upload))
            .layer(DefaultBodyLimit::max(MAX_REPORT_BYTES)),
    )
}

/// Instance owner/admin routes, merged by `crate::admin::router`.
pub(crate) fn admin_router() -> Router<Option<DbPool>> {
    Router::new()
        .route(ADMIN_WATCH_PATH, get(watch_list).post(watch_update))
        .route(ADMIN_REPORTS_PATH, get(report_page))
        .route(&format!("{ADMIN_REPORTS_PATH}/{{id}}"), get(report_detail))
        .route(ADMIN_CONNECTIONS_PATH, get(connections))
        .layer(DefaultBodyLimit::max(WATCH_BODY_BYTES))
}

fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert("cache-control", "no-store".parse().unwrap());
    response
}

/// Backend-computed list values stored with a report (`diagnostic_reports.summary`).
#[derive(Serialize, Deserialize)]
struct Stored {
    assessment: Assessment,
    attempts: u16,
    time_to_voice_ms: Option<u32>,
    activity: Vec<String>,
}

impl Stored {
    fn of(overview: &Summary, assessment: Assessment) -> Self {
        Self {
            assessment,
            attempts: overview.attempts.len().try_into().unwrap_or(u16::MAX),
            time_to_voice_ms: overview.time_to_voice_ms,
            activity: overview.activity.clone(),
        }
    }
}

/// `host:port` of a `stun:` URL, for the client's probe. `None` when unset or
/// malformed. Never anything but the STUN address (no TURN, no credentials).
fn stun_target(url: Option<&str>) -> Option<String> {
    let rest = url?.trim().strip_prefix("stun:")?;
    let (host, port) = if let Some(bracketed) = rest.strip_prefix('[') {
        let (address, port) = bracketed.split_once(']')?;
        let valid = !address.is_empty()
            && address
                .chars()
                .all(|c| c.is_ascii_hexdigit() || c == ':' || c == '.');
        let port = match port {
            "" => None,
            port => Some(port.strip_prefix(':')?),
        };
        (valid.then(|| format!("[{address}]"))?, port)
    } else {
        let (host, port) = match rest.split_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (rest, None),
        };
        let valid = !host.is_empty()
            && host.len() <= 253
            && host
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-');
        (valid.then(|| host.to_owned())?, port)
    };
    let port = match port {
        None => 3478,
        Some(port) => port.parse::<u16>().ok().filter(|p| *p > 0)?,
    };
    Some(format!("{host}:{port}"))
}

fn watched(c: &mut PgConnection, account: AccountId, lock: bool) -> Result<bool, Failure> {
    let sql = if lock {
        // Serializes this account's uploads, so the hourly budget holds.
        "SELECT to_jsonb(TRUE) AS data FROM diagnostic_watches WHERE account_id=$1::uuid FOR UPDATE"
    } else {
        "SELECT to_jsonb(TRUE) AS data FROM diagnostic_watches WHERE account_id=$1::uuid"
    };
    Ok(query::<bool>(c, sql, &[&account.to_string()])? == [true])
}

async fn directive(
    State(pool): State<Option<DbPool>>,
    Extension(id): Extension<RequestId>,
    headers: HeaderMap,
) -> Response {
    let result = async {
        let pool = pool.ok_or(Failure::Unavailable)?;
        let token = auth::bearer(&headers);
        crate::performance::blocking(move || {
            let mut c = connection(&pool)?;
            let session = store::authenticate(&mut c, &token)?;
            Ok::<_, Failure>(if watched(&mut c, session.account_id, false)? {
                Directive {
                    enabled: true,
                    observe_secs: DEFAULT_OBSERVE_SECS,
                    stun: stun_target(std::env::var("THISCORD_STUN_URL").ok().as_deref()),
                    account_id: Some(session.account_id),
                }
            } else {
                Directive::default()
            })
        })
        .await
        .map_err(|_| Failure::Unavailable)?
    }
    .await;
    no_store(match result {
        Ok(directive) => Json(directive).into_response(),
        Err(error) => error.response(id),
    })
}

async fn upload(
    State(pool): State<Option<DbPool>>,
    Extension(id): Extension<RequestId>,
    headers: HeaderMap,
    body: Result<Json<Report>, JsonRejection>,
) -> Response {
    // Neither the body nor the rejection's text is kept or logged.
    let report = body.ok().map(|Json(report)| report);
    let result = async {
        let pool = pool.ok_or(Failure::Unavailable)?;
        let token = auth::bearer(&headers);
        crate::performance::blocking(move || store_report(&pool, &token, report))
            .await
            .map_err(|_| Failure::Unavailable)?
    }
    .await;
    no_store(match result {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => error.response(id),
    })
}

fn store_report(pool: &DbPool, token: &str, report: Option<Report>) -> Result<(), Failure> {
    let mut c = connection(pool)?;
    let session = store::authenticate(&mut c, token)?;
    let account = session.account_id.to_string();
    c.transaction(|c| {
        store::read_session(c, token, &session)?;
        if !watched(c, session.account_id, true)? {
            return Err(Failure::Forbidden);
        }
        let mut report = report.ok_or(Failure::Invalid("Invalid diagnostic report"))?;
        report.validate().map_err(Failure::Invalid)?;
        // Only the documented voice connection records are stored, and of
        // their details only technical values, whatever a client sent.
        report
            .events
            .retain(|event| EVENT_NAMES.contains(&event.name.as_str()));
        for event in &mut report.events {
            event.details = technical(std::mem::take(&mut event.details));
        }
        let started_at = report.started_at.to_rfc3339();
        // An upload repeated after a lost answer is the same episode: it
        // succeeds again without a second row or a use of the hourly budget.
        let known: Vec<bool> = query(
            c,
            "SELECT to_jsonb(TRUE) AS data FROM diagnostic_reports WHERE account_id=$1::uuid AND started_at=$2::timestamptz",
            &[&account, &started_at],
        )?;
        if !known.is_empty() {
            return Ok(());
        }
        let recent: Vec<u32> = query(
            c,
            "SELECT to_jsonb(count(*)) AS data FROM diagnostic_reports WHERE account_id=$1::uuid AND received_at>now()-interval '1 hour'",
            &[&account],
        )?;
        if recent.first().is_some_and(|count| *count >= HOURLY_REPORTS) {
            return Err(Failure::Limited);
        }
        let overview = summarize(&report);
        let assessment = assess(&report, &overview);
        let severity = assessment.severity.code();
        // The server's records that overlap the episode, a minute either side.
        let minute = chrono::Duration::seconds(60);
        let server = crate::voice::recent::for_account(
            session.account_id,
            report.started_at - minute,
            report.started_at + chrono::Duration::milliseconds(report.duration_ms.into()) + minute,
        );
        let body = json(&report)?;
        // PostgreSQL `jsonb` cannot hold a NUL character in a string.
        if body.contains("\\u0000") {
            return Err(Failure::Invalid("Invalid diagnostic report"));
        }
        execute(
            c,
            "INSERT INTO diagnostic_reports(id,account_id,started_at,severity,client_version,platform,summary,report,server) VALUES($1::uuid,$2::uuid,$3::timestamptz,$4,$5,$6,$7::jsonb,$8::jsonb,$9::jsonb) ON CONFLICT(account_id,started_at) DO NOTHING",
            &[
                &uuid::Uuid::new_v4().to_string(),
                &account,
                &started_at,
                severity,
                &report.client_version,
                &report.platform,
                &json(&Stored::of(&overview, assessment))?,
                &body,
                &json(&server)?,
            ],
        )?;
        execute(
            c,
            "DELETE FROM diagnostic_reports WHERE id IN (SELECT id FROM diagnostic_reports WHERE account_id=$1::uuid ORDER BY received_at DESC,id DESC OFFSET $2::integer)",
            &[&account, &KEPT_REPORTS.to_string()],
        )?;
        expire(c)
    })
}

/// Reports are kept for 30 days: older ones go at every upload and before
/// every admin read, so none outlives that while uploads are quiet. Never in
/// the watch-list replacement: an upload holds its watch row while it prunes,
/// so deleting reports first and watch rows second could deadlock with it.
fn expire(c: &mut PgConnection) -> Result<(), Failure> {
    execute(
        c,
        "DELETE FROM diagnostic_reports WHERE received_at<now()-interval '30 days'",
        &[],
    )?;
    Ok(())
}

fn json(value: &impl Serialize) -> Result<String, Failure> {
    serde_json::to_string(value).map_err(|_| Failure::Unavailable)
}

/// Runs `work` for an instance owner/admin and serializes its result while the
/// access snapshot is delivered (`admin::audio::instance_admin`).
async fn admin<T, F>(pool: Option<DbPool>, id: RequestId, headers: &HeaderMap, work: F) -> Response
where
    T: IntoResponse,
    F: FnOnce(&mut PgConnection, AccountId) -> Result<T, Failure> + Send + 'static,
{
    let token = auth::bearer(headers);
    let result = async {
        let pool = pool.ok_or(Failure::Unavailable)?;
        static WORKERS: OnceLock<Arc<Semaphore>> = OnceLock::new();
        let permit = WORKERS
            .get_or_init(|| Arc::new(Semaphore::new(4)))
            .clone()
            .try_acquire_owned()
            .map_err(|_| Failure::Limited)?;
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let (authorized, body) =
                instance_admin(&pool, &token, |c, session, _| work(c, session.account_id))?;
            let _delivery = authorized.deliver().ok_or(Failure::Forbidden)?;
            Ok::<_, Failure>(body.into_response())
        })
        .await
        .map_err(|_| Failure::Unavailable)?
    }
    .await;
    no_store(result.unwrap_or_else(|error| error.response(id)))
}

fn entries(c: &mut PgConnection) -> Result<Vec<Watched>, Failure> {
    query(
        c,
        "SELECT jsonb_build_object('account_id',a.id,'username',a.username,'display_name',COALESCE(NULLIF(a.display_name,''),a.username),'since',w.created_at,'reports',(SELECT count(*) FROM diagnostic_reports r WHERE r.account_id=w.account_id),'last_report_at',(SELECT max(r.received_at) FROM diagnostic_reports r WHERE r.account_id=w.account_id)) AS data FROM diagnostic_watches w JOIN accounts a ON a.id=w.account_id ORDER BY a.username",
        &[],
    )
}

async fn watch_list(
    State(pool): State<Option<DbPool>>,
    Extension(id): Extension<RequestId>,
    headers: HeaderMap,
) -> Response {
    admin(pool, id, &headers, |c, _| {
        expire(c)?;
        Ok(Json(WatchList {
            entries: entries(c)?,
            unknown: Vec::new(),
        }))
    })
    .await
}

/// Trimmed, without one leading `@`, lowercase like stored usernames; empty
/// names skipped and duplicates removed, in submitted order.
fn normalize(usernames: &[String]) -> Vec<String> {
    let mut seen = BTreeSet::new();
    usernames
        .iter()
        .map(|name| {
            let name = name.trim();
            name.strip_prefix('@')
                .unwrap_or(name)
                .trim()
                .to_ascii_lowercase()
        })
        .filter(|name| !name.is_empty() && seen.insert(name.clone()))
        .collect()
}

async fn watch_update(
    State(pool): State<Option<DbPool>>,
    Extension(id): Extension<RequestId>,
    headers: HeaderMap,
    body: Result<Json<WatchUpdate>, JsonRejection>,
) -> Response {
    let update = body.ok().map(|Json(update)| update);
    admin(pool, id, &headers, move |c, admin| {
        let update = update.ok_or(Failure::Invalid("Invalid watch list"))?;
        let names = normalize(&update.usernames);
        if names.len() > MAX_WATCHED {
            return Err(Failure::Invalid("Watch at most 50 accounts"));
        }
        let valid: Vec<&String> = names
            .iter()
            .filter(|name| normalize_username(name).is_ok_and(|valid| &valid == *name))
            .collect();
        // Concurrent replacements apply one after another, never interleaved.
        // Not a table lock: an account being deleted removes its own watch.
        execute(
            c,
            "SELECT pg_advisory_xact_lock(hashtextextended('diagnostic_watches',0))",
            &[],
        )?;
        #[derive(Deserialize)]
        struct Found {
            id: AccountId,
            username: String,
        }
        let found: Vec<Found> = query(
            c,
            "SELECT jsonb_build_object('id',id,'username',username) AS data FROM accounts WHERE username IN (SELECT value FROM jsonb_array_elements_text($1::jsonb)) AND NOT is_bot ORDER BY id FOR KEY SHARE",
            &[&json(&valid)?],
        )?;
        // In submitted order; bots and malformed names are unknown too.
        let unknown = names
            .into_iter()
            .filter(|name| !found.iter().any(|f| &f.username == name))
            .collect();
        let ids = json(&found.iter().map(|f| f.id).collect::<Vec<_>>())?;
        // Stored reports stay; only the watch ends.
        execute(
            c,
            "DELETE FROM diagnostic_watches WHERE account_id NOT IN (SELECT value::uuid FROM jsonb_array_elements_text($1::jsonb))",
            &[&ids],
        )?;
        execute(
            c,
            "INSERT INTO diagnostic_watches(account_id,created_by) SELECT value::uuid,$2::uuid FROM jsonb_array_elements_text($1::jsonb) ON CONFLICT(account_id) DO NOTHING",
            &[&ids, &admin.to_string()],
        )?;
        Ok(Json(WatchList {
            entries: entries(c)?,
            unknown,
        }))
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PageQuery {
    #[serde(default)]
    severity: Option<String>,
    #[serde(default)]
    after: Option<PageCursor>,
    #[serde(default)]
    limit: Option<u16>,
}

/// One list row with the stored summary merged in, as a `ReportSummary`.
const SUMMARY: &str = "jsonb_build_object('id',r.id,'account_id',r.account_id,'username',a.username,'display_name',COALESCE(NULLIF(a.display_name,''),a.username),'received_at',r.received_at,'started_at',r.started_at,'client_version',r.client_version,'platform',r.platform)||r.summary";

async fn report_page(
    State(pool): State<Option<DbPool>>,
    Extension(id): Extension<RequestId>,
    headers: HeaderMap,
    page: Result<Query<PageQuery>, QueryRejection>,
) -> Response {
    let page = page.ok().map(|Query(page)| page);
    admin(pool, id, &headers, move |c, _| {
        let invalid = || Failure::Invalid("Invalid report page");
        let page = page.ok_or_else(invalid)?;
        expire(c)?;
        let severity = match page.severity.as_deref() {
            None | Some("") => None,
            Some(code) => Some(Severity::from_code(code).ok_or_else(invalid)?),
        };
        let limit = match page.limit {
            None => PageSize::default(),
            Some(limit) => PageSize::try_from(limit).map_err(|_| invalid())?,
        };
        let (at, after) = page
            .after
            .map(|cursor| cursor.position())
            .map(|(at, id)| (at.to_rfc3339(), id.to_string()))
            .unwrap_or_else(|| ("infinity".into(), uuid::Uuid::nil().to_string()));
        let mut items: Vec<ReportSummary> = query(
            c,
            &format!(
                "SELECT {SUMMARY} AS data FROM diagnostic_reports r JOIN accounts a ON a.id=r.account_id WHERE ($1='' OR r.severity=$1) AND (r.received_at,r.id)<($2::timestamptz,$3::uuid) ORDER BY r.received_at DESC,r.id DESC LIMIT $4::integer"
            ),
            &[
                severity.map_or("", Severity::code),
                &at,
                &after,
                &(limit.get() + 1).to_string(),
            ],
        )?;
        let more = items.len() > usize::from(limit.get());
        items.truncate(usize::from(limit.get()));
        let next_cursor = more
            .then(|| items.last())
            .flatten()
            .map(|last| PageCursor::new(last.received_at, last.id.as_uuid()));
        let counts = query::<Counts>(
            c,
            "SELECT jsonb_build_object('critical',count(*) FILTER (WHERE severity='critical'),'degraded',count(*) FILTER (WHERE severity='degraded'),'clean',count(*) FILTER (WHERE severity='clean')) AS data FROM diagnostic_reports",
            &[],
        )?
        .pop()
        .unwrap_or_default();
        Ok(Json(ReportPage {
            items,
            next_cursor,
            counts,
        }))
    })
    .await
}

async fn report_detail(
    State(pool): State<Option<DbPool>>,
    Extension(id): Extension<RequestId>,
    headers: HeaderMap,
    Path(report_id): Path<String>,
) -> Response {
    let report_id = report_id.parse::<uuid::Uuid>().ok();
    // `Failure::NotFound` names profile pictures; same envelope, own message.
    let missing = move || {
        crate::api::error_response(
            StatusCode::NOT_FOUND,
            thiscord_shared::ErrorCode::NotFound,
            "Diagnostic report not found",
            id,
        )
    };
    admin(pool, id, &headers, move |c, _| {
        expire(c)?;
        let Some(report_id) = report_id else {
            return Ok(Err(missing()));
        };
        #[derive(Deserialize)]
        struct Row {
            summary: ReportSummary,
            report: Report,
            server: Vec<VoiceConnection>,
        }
        let Some(Row {
            mut summary,
            report,
            server,
        }) = query(
            c,
            &format!(
                "SELECT jsonb_build_object('summary',{SUMMARY},'report',r.report,'server',r.server) AS data FROM diagnostic_reports r JOIN accounts a ON a.id=r.account_id WHERE r.id=$1::uuid"
            ),
            &[&report_id.to_string()],
        )?
        .pop()
        else {
            return Ok(Err(missing()));
        };
        // Judged with the current rules; the tab stays the one from upload.
        let overview = summarize(&report);
        let stored = Stored::of(&overview, assess(&report, &overview));
        summary.assessment = stored.assessment;
        summary.attempts = stored.attempts;
        summary.time_to_voice_ms = stored.time_to_voice_ms;
        summary.activity = stored.activity;
        Ok(Ok(Json(ReportDetail {
            summary,
            overview,
            report,
            server,
        })))
    })
    .await
}

async fn connections(
    State(pool): State<Option<DbPool>>,
    Extension(id): Extension<RequestId>,
    headers: HeaderMap,
) -> Response {
    admin(pool, id, &headers, |_, _| {
        Ok(Json(crate::voice::recent::snapshot()))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stun_targets_are_host_and_port_only() {
        for (url, expected) in [
            (
                Some("stun:turn.example.test:3478"),
                Some("turn.example.test:3478"),
            ),
            (
                Some(" stun:turn.example.test "),
                Some("turn.example.test:3478"),
            ),
            (Some("stun:203.0.113.7:19302"), Some("203.0.113.7:19302")),
            (Some("stun:[2001:db8::1]:3478"), Some("[2001:db8::1]:3478")),
            (Some("stun:[2001:db8::1]"), Some("[2001:db8::1]:3478")),
            (None, None),
            (Some(""), None),
            (Some("turn:turn.example.test:3478"), None),
            (Some("stun:"), None),
            (Some("stun:host:"), None),
            (Some("stun:host:0"), None),
            (Some("stun:host:70000"), None),
            (Some("stun:user@host:3478"), None),
            (Some("stun:host:3478?transport=udp"), None),
            (Some("stun:host/path"), None),
            (Some("stun:[]:3478"), None),
            (Some("stun:[2001:db8::1]x"), None),
        ] {
            assert_eq!(stun_target(url).as_deref(), expected, "{url:?}");
        }
    }

    #[test]
    fn watch_names_are_trimmed_unprefixed_lowercased_and_deduplicated() {
        let names = [" @Alice ", "alice", "", "  ", "@", "bob", "@@carol", "BOB"].map(String::from);
        assert_eq!(normalize(&names), ["alice", "bob", "@carol"]);
    }

    #[test]
    fn stored_summaries_read_back_as_list_rows() {
        let report: Report = serde_json::from_value(serde_json::json!({
            "version":1,"client_version":"0.1.70","platform":"windows",
            "started_at":"2026-12-09T20:15:00Z","duration_ms":1000,"end":"ended",
            "events":[{"at_ms":0,"name":"voice_attempt_started"},
                {"at_ms":10,"name":"voice_attempt_finished","details":{"reason":"offer_timeout"}}],
            "activity":[{"at_ms":0,"label":"Riot Client"}]
        }))
        .unwrap();
        let overview = summarize(&report);
        let stored = Stored::of(&overview, assess(&report, &overview));
        let mut row = serde_json::json!({
            "id": uuid::Uuid::new_v4(), "account_id": uuid::Uuid::new_v4(),
            "username":"alice","display_name":"Alice",
            "received_at":"2026-12-09T20:20:00.123456+00:00","started_at":"2026-12-09T20:15:00+00:00",
            "client_version":"0.1.70","platform":"windows"
        });
        row.as_object_mut().unwrap().extend(
            serde_json::to_value(&stored)
                .unwrap()
                .as_object()
                .unwrap()
                .clone(),
        );
        let summary: ReportSummary = serde_json::from_value(row).unwrap();
        assert_eq!(summary.assessment.severity, Severity::Critical);
        assert_eq!(summary.attempts, 1);
        assert_eq!(summary.activity, ["Riot Client"]);
    }
}
