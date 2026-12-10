//! Automatic voice diagnostic reports against PostgreSQL (`docs/diagnostic-reports.md`).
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
use thiscord_shared::{AccountId, diagnostics::*, permissions::PERMISSIONS_PATH};
use tower::ServiceExt;
use uuid::Uuid;

struct Database {
    connection: PgConnection,
    schema: String,
    pool: db::DbPool,
}
impl Drop for Database {
    fn drop(&mut self) {
        self.connection
            .batch_execute(&format!("DROP SCHEMA {} CASCADE", self.schema))
            .unwrap();
    }
}
fn database() -> Database {
    dotenvy::from_path(concat!(env!("CARGO_MANIFEST_DIR"), "/.env")).ok();
    let value = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL required");
    let mut url = url::Url::parse(&value).unwrap();
    assert!(url.path().ends_with("_test"));
    let mut connection = PgConnection::establish(&value).unwrap();
    let schema = format!("diagnostics_test_{}", Uuid::new_v4().simple());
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
fn sql(db: &Database, statement: &str, binds: &[&str]) -> usize {
    let mut query = diesel::sql_query(statement).into_boxed::<diesel::pg::Pg>();
    for bind in binds {
        query = query.bind::<Text, _>(bind.to_string());
    }
    query.execute(&mut db.pool.get().unwrap()).unwrap()
}
fn count(db: &Database, statement: &str, binds: &[&str]) -> i64 {
    #[derive(QueryableByName)]
    struct Count {
        #[diesel(sql_type = diesel::sql_types::BigInt)]
        n: i64,
    }
    let mut query = diesel::sql_query(statement).into_boxed::<diesel::pg::Pg>();
    for bind in binds {
        query = query.bind::<Text, _>(bind.to_string());
    }
    query
        .get_result::<Count>(&mut db.pool.get().unwrap())
        .unwrap()
        .n
}
fn user(db: &Database, name: &str) -> (AccountId, String) {
    let id = AccountId::from_uuid(Uuid::new_v4());
    let token = URL_SAFE_NO_PAD.encode(Sha256::digest(Uuid::new_v4().as_bytes()));
    let sid = Uuid::new_v4().to_string();
    let account = id.to_string();
    sql(
        db,
        "INSERT INTO accounts(id,username,email,display_name,email_verified) VALUES($1::uuid,$2,$2||'@example.test',$2,TRUE)",
        &[&account, name],
    );
    sql(
        db,
        "INSERT INTO identities(account_id,provider,subject,password_hash) VALUES($1::uuid,'password',$1,'test-unused-hash')",
        &[&account],
    );
    sql(
        db,
        "INSERT INTO sessions(id,account_id,device,reauthenticated_at) VALUES($1::uuid,$2::uuid,'test',now())",
        &[&sid, &account],
    );
    sql(
        db,
        "INSERT INTO session_tokens(token_hash,session_id,active) VALUES($1,$2::uuid,TRUE)",
        &[
            &URL_SAFE_NO_PAD.encode(Sha256::digest(token.as_bytes())),
            &sid,
        ],
    );
    (id, token)
}

async fn call(
    app: &Router,
    method: &str,
    path: &str,
    token: &str,
    body: Option<String>,
) -> (StatusCode, Value) {
    let mut request = Request::builder().method(method).uri(path);
    if !token.is_empty() {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    if body.is_some() {
        request = request.header("content-type", "application/json");
    }
    let response = app
        .clone()
        .oneshot(
            request
                .body(body.map_or_else(Body::empty, Body::from))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    assert_eq!(response.headers()["cache-control"], "no-store", "{path}");
    let request_id = response.headers()["x-request-id"]
        .to_str()
        .unwrap()
        .to_owned();
    let bytes = to_bytes(response.into_body(), 4_000_000).await.unwrap();
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    if !status.is_success() {
        assert_eq!(body["request_id"], request_id, "{path}");
    }
    (status, body)
}
async fn get(app: &Router, path: &str, token: &str, expected: StatusCode) -> Value {
    let (status, body) = call(app, "GET", path, token, None).await;
    assert_eq!(status, expected, "GET {path}: {body}");
    body
}
async fn post(app: &Router, path: &str, token: &str, body: Value, expected: StatusCode) -> Value {
    let (status, body) = call(app, "POST", path, token, Some(body.to_string())).await;
    assert_eq!(status, expected, "POST {path}: {body}");
    body
}
async fn watch(app: &Router, token: &str, names: &[&str], expected: StatusCode) -> Value {
    post(
        app,
        ADMIN_WATCH_PATH,
        token,
        json!({ "usernames": names }),
        expected,
    )
    .await
}
async fn directive(app: &Router, token: &str) -> Directive {
    serde_json::from_value(get(app, DIRECTIVE_PATH, token, StatusCode::OK).await).unwrap()
}

/// One attempt like `shared/src/diagnostics/tests.rs`: the answer leaves after
/// `answer` ms, media connects 900 ms later, `finish` ends it `(held, reason)` after that.
fn report(answer: Option<i64>, finish: Option<(i64, &str)>) -> Report {
    let mut events = vec![
        (0, "voice_attempt_started", json!({})),
        (80, "voice_signaling_connected", json!({"elapsed_ms":80})),
        (120, "voice_offer_received", json!({"elapsed_ms":120})),
        (150, "voice_answer_created", json!({"elapsed_ms":150})),
        (152, "voice_candidate", json!({"kind":"host"})),
    ];
    let mut end = 150;
    if let Some(answer) = answer {
        events.push((
            answer,
            "voice_answer_sent",
            json!({"elapsed_ms":answer,"gathering_wait_ms":answer - 150}),
        ));
        events.push((answer + 900, "voice_media_connected", json!({})));
        end = answer + 900;
    }
    if let Some((held, reason)) = finish {
        events.push((
            end + held,
            "voice_attempt_finished",
            json!({"reason":reason,"stage":"media"}),
        ));
    }
    // Every report is its own episode: an account's `started_at` is unique.
    static EPISODES: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
    let episode = EPISODES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    Report {
        version: REPORT_VERSION,
        client_version: "0.1.70".into(),
        platform: "windows".into(),
        started_at: chrono::Utc::now()
            - chrono::Duration::minutes(4)
            - chrono::Duration::milliseconds(episode),
        duration_ms: 200_000,
        end: End::Observed,
        events: events
            .into_iter()
            .map(|(at_ms, name, details)| Event {
                at_ms,
                name: name.into(),
                details,
            })
            .collect(),
        dropped_events: 0,
        network: vec![],
        machine: vec![],
        activity: vec![ActivityMark {
            at_ms: 0,
            label: Some("Riot Client".into()),
        }],
        environment: Environment::default(),
    }
}
fn clean() -> Report {
    report(Some(400), None)
}
fn degraded() -> Report {
    report(Some(400), Some((17_000, "peer_failed")))
}
fn critical() -> Report {
    report(None, Some((1_000, "offer_timeout")))
}
async fn upload(app: &Router, token: &str, report: &Report, expected: StatusCode) {
    post(
        app,
        REPORTS_PATH,
        token,
        serde_json::to_value(report).unwrap(),
        expected,
    )
    .await;
}
async fn page(app: &Router, token: &str, query: &str) -> ReportPage {
    let path = format!("{ADMIN_REPORTS_PATH}{query}");
    serde_json::from_value(get(app, &path, token, StatusCode::OK).await).unwrap()
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; CI runs with --include-ignored"]
async fn watch_list_directive_and_admin_access() {
    let db = database();
    let (_, owner) = user(&db, "diag_owner");
    let (admin, admin_token) = user(&db, "diag_admin");
    let (_, member) = user(&db, "diag_member");
    let (watched_id, watched) = user(&db, "diag_watched");
    sql(
        &db,
        "INSERT INTO accounts(id,username,email,display_name,email_verified,is_bot) VALUES($1::uuid,'diag_bot','diag_bot@bots.invalid','Bot',FALSE,TRUE)",
        &[&Uuid::new_v4().to_string()],
    );
    permissions::bootstrap_owner(&db.pool, "diag_owner").unwrap();
    let app = api::router(Some(db.pool.clone()), vec![]);

    get(&app, DIRECTIVE_PATH, "", StatusCode::UNAUTHORIZED).await;
    assert_eq!(directive(&app, &member).await, Directive::default());

    // Every admin route: 401 without a session, 403 for a person without the
    // instance role, including a guild owner and an instance admin before promotion.
    let detail = format!("{ADMIN_REPORTS_PATH}/{}", Uuid::new_v4());
    for token in ["", member.as_str(), admin_token.as_str()] {
        let status = if token.is_empty() {
            StatusCode::UNAUTHORIZED
        } else {
            StatusCode::FORBIDDEN
        };
        for path in [
            ADMIN_WATCH_PATH,
            ADMIN_REPORTS_PATH,
            &detail,
            ADMIN_CONNECTIONS_PATH,
        ] {
            get(&app, path, token, status).await;
        }
        watch(&app, token, &["diag_member"], status).await;
    }
    assert_eq!(
        count(&db, "SELECT count(*) AS n FROM diagnostic_watches", &[]),
        0
    );

    // Names are trimmed, unprefixed, lowercased and deduplicated; bots and
    // unknown names are reported, not watched.
    let list: WatchList = serde_json::from_value(
        watch(
            &app,
            &owner,
            &[
                " @Diag_Watched ",
                "diag_watched",
                "",
                "  ",
                "nobody_here",
                "diag_bot",
                "@@x",
                "DIAG_MEMBER",
            ],
            StatusCode::OK,
        )
        .await,
    )
    .unwrap();
    let names: Vec<_> = list.entries.iter().map(|w| w.username.as_str()).collect();
    assert_eq!(names, ["diag_member", "diag_watched"]);
    assert_eq!(list.unknown, ["nobody_here", "diag_bot", "@x"]);
    assert_eq!(
        count(
            &db,
            "SELECT count(*) AS n FROM diagnostic_watches WHERE created_by IS NOT NULL",
            &[]
        ),
        2
    );
    let entry = &list.entries[1];
    assert_eq!(entry.account_id, watched_id);
    assert_eq!((entry.reports, entry.last_report_at), (0, None));
    let since = entry.since;
    let enabled = directive(&app, &watched).await;
    assert!(enabled.enabled);
    assert_eq!(enabled.observe_secs, DEFAULT_OBSERVE_SECS);
    // The client binds what it records to the account the server names.
    assert_eq!(enabled.account_id, Some(watched_id));
    assert!(directive(&app, &member).await.enabled);

    // An instance admin may manage the list once promoted.
    post(
        &app,
        PERMISSIONS_PATH,
        &owner,
        json!({"action":"set_instance_admin","account_id":admin,"admin":true}),
        StatusCode::OK,
    )
    .await;
    let list: WatchList =
        serde_json::from_value(watch(&app, &admin_token, &["diag_watched"], StatusCode::OK).await)
            .unwrap();
    assert_eq!(list.entries.len(), 1);
    assert!(list.unknown.is_empty());
    // A kept watch keeps its start; the removed one stops the directive.
    assert_eq!(list.entries[0].since, since);
    assert_eq!(directive(&app, &member).await, Directive::default());
    let listed: WatchList =
        serde_json::from_value(get(&app, ADMIN_WATCH_PATH, &owner, StatusCode::OK).await).unwrap();
    assert_eq!(listed, list);

    // At most `MAX_WATCHED` distinct names; duplicates do not count.
    let many: Vec<String> = (0..=MAX_WATCHED).map(|i| format!("name_{i}")).collect();
    let many: Vec<&str> = many.iter().map(String::as_str).collect();
    watch(&app, &owner, &many, StatusCode::BAD_REQUEST).await;
    let mut most = many[..MAX_WATCHED].to_vec();
    most.push("NAME_0");
    let list = watch(&app, &owner, &most, StatusCode::OK).await;
    assert_eq!(list["unknown"].as_array().unwrap().len(), MAX_WATCHED);
    assert_eq!(list["entries"], json!([]));
    post(
        &app,
        ADMIN_WATCH_PATH,
        &owner,
        json!({"usernames":[],"extra":1}),
        StatusCode::BAD_REQUEST,
    )
    .await;

    let connections: Vec<VoiceConnection> = serde_json::from_value(
        get(&app, ADMIN_CONNECTIONS_PATH, &admin_token, StatusCode::OK).await,
    )
    .unwrap();
    // Other tests in this process may have voice records; none are this schema's.
    assert!(connections.iter().all(|c| c.account_id != watched_id));
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; CI runs with --include-ignored"]
async fn reports_are_stored_classified_paged_and_removed_with_the_account() {
    let db = database();
    let (_, owner) = user(&db, "report_owner");
    let (_, member) = user(&db, "report_member");
    let (watched_id, watched) = user(&db, "report_watched");
    permissions::bootstrap_owner(&db.pool, "report_owner").unwrap();
    let app = api::router(Some(db.pool.clone()), vec![]);

    upload(&app, "", &clean(), StatusCode::UNAUTHORIZED).await;
    upload(&app, &watched, &clean(), StatusCode::FORBIDDEN).await;
    watch(&app, &owner, &["report_watched"], StatusCode::OK).await;
    let sent = [clean(), degraded(), critical()];
    for report in &sent {
        // Names outside the documented list are not stored, and of the
        // details only numbers, booleans and short codes.
        let mut padded = report.clone();
        padded.events[0].details = json!({"note":"192.168.1.20 said no","host":"a.example.test"});
        for name in ["voice_message_upload", "voice_something_new"] {
            padded.events.push(Event {
                at_ms: 5,
                name: name.into(),
                details: json!({"x":1}),
            });
        }
        upload(&app, &watched, &padded, StatusCode::NO_CONTENT).await;
    }
    // An episode sent again, as after a lost answer, succeeds and adds nothing.
    upload(&app, &watched, &sent[1], StatusCode::NO_CONTENT).await;
    assert_eq!(
        count(&db, "SELECT count(*) AS n FROM diagnostic_reports", &[]),
        3
    );
    // Refused uploads store nothing.
    let mut wrong = clean();
    wrong.version = 2;
    upload(&app, &watched, &wrong, StatusCode::BAD_REQUEST).await;
    post(
        &app,
        REPORTS_PATH,
        &watched,
        json!({"version":1}),
        StatusCode::BAD_REQUEST,
    )
    .await;
    let mut large = clean();
    large.events[0].details = json!({ "padding": "x".repeat(MAX_REPORT_BYTES) });
    upload(&app, &watched, &large, StatusCode::BAD_REQUEST).await;
    upload(&app, &member, &clean(), StatusCode::FORBIDDEN).await;

    let all = page(&app, &owner, "").await;
    let severities: Vec<_> = all.items.iter().map(|r| r.assessment.severity).collect();
    assert_eq!(
        severities,
        [Severity::Critical, Severity::Degraded, Severity::Clean]
    );
    let expected = Counts {
        critical: 1,
        degraded: 1,
        clean: 1,
    };
    assert_eq!(all.counts, expected);
    assert!(all.next_cursor.is_none());
    let first = &all.items[0];
    assert_eq!(
        (
            first.account_id,
            first.username.as_str(),
            first.display_name.as_str()
        ),
        (watched_id, "report_watched", "report_watched")
    );
    assert_eq!(first.assessment.findings[0].code, Code::NeverConnected);
    assert_eq!((first.attempts, first.time_to_voice_ms), (1, None));
    assert_eq!(all.items[2].time_to_voice_ms, Some(1300));
    assert_eq!(first.activity, ["Riot Client"]);
    assert_eq!(
        (first.client_version.as_str(), first.platform.as_str()),
        ("0.1.70", "windows")
    );

    // Tabs filter the items, never the counts.
    for severity in Severity::ALL {
        let tab = page(&app, &owner, &format!("?severity={}", severity.code())).await;
        assert_eq!(tab.items.len(), 1);
        assert_eq!(tab.items[0].assessment.severity, severity);
        assert_eq!(tab.counts, expected);
    }
    // Keyset pages continue strictly older.
    let one = page(&app, &owner, "?limit=2").await;
    assert_eq!(one.items, all.items[..2]);
    let cursor = String::from(one.next_cursor.unwrap());
    let two = page(&app, &owner, &format!("?limit=2&after={cursor}")).await;
    assert_eq!(two.items, all.items[2..]);
    assert!(two.next_cursor.is_none());
    for query in [
        "?severity=bad",
        "?limit=0",
        "?limit=101",
        "?after=nope",
        "?other=1",
    ] {
        get(
            &app,
            &format!("{ADMIN_REPORTS_PATH}{query}"),
            &owner,
            StatusCode::BAD_REQUEST,
        )
        .await;
    }

    // The detail is judged again on read and holds the upload as sent.
    let id = all.items[1].id;
    let detail: ReportDetail = serde_json::from_value(
        get(
            &app,
            &format!("{ADMIN_REPORTS_PATH}/{id}"),
            &owner,
            StatusCode::OK,
        )
        .await,
    )
    .unwrap();
    assert_eq!(detail.summary, all.items[1]);
    assert_eq!(detail.report.events, sent[1].events);
    assert_eq!(detail.overview, summarize(&detail.report));
    assert_eq!(
        detail.summary.assessment.findings[0].code,
        Code::CallDropped
    );
    assert!(detail.server.is_empty());
    for missing in [Uuid::new_v4().to_string(), "not-an-id".into()] {
        let error = get(
            &app,
            &format!("{ADMIN_REPORTS_PATH}/{missing}"),
            &owner,
            StatusCode::NOT_FOUND,
        )
        .await;
        assert_eq!(
            (error["code"].as_str(), error["message"].as_str()),
            (Some("not_found"), Some("Diagnostic report not found"))
        );
    }

    let list: WatchList =
        serde_json::from_value(get(&app, ADMIN_WATCH_PATH, &owner, StatusCode::OK).await).unwrap();
    assert_eq!(list.entries[0].reports, 3);
    assert_eq!(
        list.entries[0].last_report_at,
        Some(all.items[0].received_at)
    );

    // Un-watching keeps the reports, stops the directive and refuses uploads.
    watch(&app, &owner, &[], StatusCode::OK).await;
    assert_eq!(page(&app, &owner, "").await.counts, expected);
    assert!(!directive(&app, &watched).await.enabled);
    upload(&app, &watched, &clean(), StatusCode::FORBIDDEN).await;

    // Deleting the account removes its watch and its reports.
    watch(&app, &owner, &["report_watched"], StatusCode::OK).await;
    sql(
        &db,
        "DELETE FROM accounts WHERE id=$1::uuid",
        &[&watched_id.to_string()],
    );
    assert_eq!(page(&app, &owner, "").await.counts, Counts::default());
    assert_eq!(
        count(&db, "SELECT count(*) AS n FROM diagnostic_watches", &[]),
        0
    );
    assert_eq!(
        count(&db, "SELECT count(*) AS n FROM diagnostic_reports", &[]),
        0
    );
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; CI runs with --include-ignored"]
async fn uploads_are_rate_limited_and_pruned() {
    let db = database();
    let (_, owner) = user(&db, "prune_owner");
    let (watched_id, watched) = user(&db, "prune_watched");
    let (other_id, _) = user(&db, "prune_other");
    permissions::bootstrap_owner(&db.pool, "prune_owner").unwrap();
    let app = api::router(Some(db.pool.clone()), vec![]);
    watch(&app, &owner, &["prune_watched"], StatusCode::OK).await;
    let stored = json!({
        "assessment": {"severity":"clean","findings":[]},
        "attempts": 0, "time_to_voice_ms": null, "activity": []
    })
    .to_string();
    let body = serde_json::to_string(&clean()).unwrap();
    // `$2` rows of account `$1`, received `$3` ago and one second apart.
    let insert = |account: AccountId, rows: u32, age: &str| {
        sql(
            &db,
            "INSERT INTO diagnostic_reports(id,account_id,received_at,started_at,severity,client_version,platform,summary,report) SELECT gen_random_uuid(),$1::uuid,now()-$3::interval-make_interval(secs=>n),now()-$3::interval-make_interval(secs=>n),'clean','0.1.70','windows',$4::jsonb,$5::jsonb FROM generate_series(1,$2::integer) n",
            &[&account.to_string(), &rows.to_string(), age, &stored, &body],
        )
    };
    let reports = |account: AccountId| {
        count(
            &db,
            "SELECT count(*) AS n FROM diagnostic_reports WHERE account_id=$1::uuid",
            &[&account.to_string()],
        )
    };
    insert(watched_id, 120, "2 hours");
    insert(other_id, 5, "2 hours");
    insert(other_id, 3, "31 days");
    // Reports older than 30 days go before an admin read, uploads or not.
    assert_eq!(page(&app, &owner, "").await.counts.clean, 125);
    assert_eq!(reports(other_id), 5);
    insert(other_id, 2, "32 days");
    upload(&app, &watched, &critical(), StatusCode::NO_CONTENT).await;
    // The newest 100 of the uploader remain, the new one included; reports
    // older than 30 days go for every account.
    assert_eq!(reports(watched_id), 100);
    assert_eq!(reports(other_id), 5);
    assert_eq!(
        page(&app, &owner, "?severity=critical").await.items.len(),
        1
    );
    // The oldest 21 inserted rows went.
    assert_eq!(
        count(
            &db,
            "SELECT count(*) AS n FROM diagnostic_reports WHERE account_id=$1::uuid AND received_at<now()-interval '1 hour'",
            &[&watched_id.to_string()],
        ),
        99
    );

    // 20 reports per rolling hour: 1 uploaded + 18 recent rows, then one more.
    insert(watched_id, 18, "1 minute");
    upload(&app, &watched, &clean(), StatusCode::NO_CONTENT).await;
    upload(&app, &watched, &clean(), StatusCode::TOO_MANY_REQUESTS).await;
    // Rows older than an hour do not count.
    sql(
        &db,
        "UPDATE diagnostic_reports SET received_at=received_at-interval '1 hour' WHERE account_id=$1::uuid AND received_at>now()-interval '1 hour'",
        &[&watched_id.to_string()],
    );
    upload(&app, &watched, &clean(), StatusCode::NO_CONTENT).await;
    assert_eq!(reports(watched_id), 100);
}
