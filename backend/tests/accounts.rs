use axum::{
    Router,
    body::{Body, to_bytes},
    extract::ConnectInfo,
    http::{Request, StatusCode},
};
use diesel::{connection::SimpleConnection, prelude::*, sql_types::Text};
use serde_json::{Value, json};
use std::{
    env,
    net::SocketAddr,
    sync::atomic::{AtomicU16, Ordering},
};
use thiscord_backend::{api, db};
use thiscord_shared::{ApiError, account::*};
use tower::ServiceExt;
use uuid::Uuid;

// Independent fixtures share the process-wide four-worker account limit. Each
// fixture sends requests sequentially; overload behavior is tested in chat.rs.
static FIXTURES: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);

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
    let value = env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL is required");
    let mut url = url::Url::parse(&value).unwrap();
    assert!(url.path().ends_with("_test"));
    let mut connection = PgConnection::establish(&value).unwrap();
    let schema = format!("accounts_test_{}", Uuid::new_v4().simple());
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
async fn call(app: &Router, command: Value, token: Option<&str>, expected: StatusCode) -> Value {
    call_with(app, command, token, &[], expected).await
}
async fn call_with(
    app: &Router,
    command: Value,
    token: Option<&str>,
    headers: &[(&str, &str)],
    expected: StatusCode,
) -> Value {
    static NEXT: AtomicU16 = AtomicU16::new(1);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let mut builder = Request::builder()
        .method("POST")
        .uri(ACCOUNT_PATH)
        .header("content-type", "application/json");
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let mut request = builder.body(Body::from(command.to_string())).unwrap();
    request
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::from((
            [10, 0, (n / 255) as u8, (n % 255) as u8],
            12345,
        ))));
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let request_id = response.headers()["x-request-id"]
        .to_str()
        .unwrap()
        .to_owned();
    assert_eq!(response.headers()["cache-control"], "no-store");
    let bytes = to_bytes(response.into_body(), 65536).await.unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        status,
        expected,
        "unexpected account result: {}",
        body.get("message").unwrap_or(&Value::Null)
    );
    if !status.is_success() {
        let error: ApiError = serde_json::from_value(body.clone()).unwrap();
        assert_eq!(error.request_id.to_string(), request_id);
    }
    body
}
#[derive(QueryableByName)]
struct BodyRow {
    #[diesel(sql_type=Text)]
    body: String,
}
fn mail_value(db: &Database, purpose: &str) -> String {
    let body = diesel::sql_query(
        "SELECT body FROM mail_outbox WHERE body LIKE $1 ORDER BY created_at DESC LIMIT 1",
    )
    .bind::<Text, _>(format!("Thiscord {purpose}%"))
    .get_result::<BodyRow>(&mut db.pool.get().unwrap())
    .unwrap()
    .body;
    body.split("\n\n").nth(1).unwrap().to_string()
}
fn code(db: &Database, purpose: &str) -> String {
    let value = mail_value(db, purpose);
    if matches!(purpose, "verify" | "reset") {
        url::Url::parse(&value)
            .unwrap()
            .query_pairs()
            .find(|(k, _)| k == "token")
            .unwrap()
            .1
            .into_owned()
    } else {
        value
    }
}

async fn reset_page(
    app: &Router,
    method: &str,
    uri: &str,
    fields: &[(&str, &str)],
    expected: StatusCode,
) -> String {
    let body = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(fields.iter().copied())
        .finish();
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .header("content-type", "application/x-www-form-urlencoded")
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), expected);
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert_eq!(response.headers()["referrer-policy"], "no-referrer");
    assert_eq!(response.headers()["x-content-type-options"], "nosniff");
    assert!(
        response.headers()["content-security-policy"]
            .to_str()
            .unwrap()
            .contains("form-action 'self'")
    );
    assert!(response.headers().contains_key("x-request-id"));
    if expected == StatusCode::TOO_MANY_REQUESTS {
        assert_eq!(response.headers()["retry-after"], "60");
    }
    String::from_utf8(
        to_bytes(response.into_body(), 16384)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap()
}

#[tokio::test]
async fn reset_browser_rejects_malformed_inputs_and_handles_unavailable_database() {
    let app = api::router(None, vec![]);
    for query in ["", "?token=short", "?token=%22%3E%3Cscript%3E"] {
        let html = reset_page(
            &app,
            "GET",
            &format!("{PASSWORD_RESET_PATH}{query}"),
            &[],
            StatusCode::BAD_REQUEST,
        )
        .await;
        assert!(html.contains("This reset link is no longer valid"));
        assert!(!html.contains("<script>"));
        assert!(!html.contains("<form"));
    }
    let token = "a".repeat(43);
    let json = reset_page(
        &app,
        "GET",
        &format!("{PASSWORD_RESET_PATH}?token=a&token=b"),
        &[],
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert!(serde_json::from_str::<ApiError>(&json).is_ok());
    let html = reset_page(
        &app,
        "GET",
        &format!("{PASSWORD_RESET_PATH}?token={token}"),
        &[],
        StatusCode::SERVICE_UNAVAILABLE,
    )
    .await;
    assert!(!html.contains(&token));
    let json = reset_page(
        &app,
        "POST",
        PASSWORD_RESET_PATH,
        &[("token", &token)],
        StatusCode::BAD_REQUEST,
    )
    .await;
    let error: ApiError = serde_json::from_str(&json).unwrap();
    assert_eq!(error.code, thiscord_shared::ErrorCode::ValidationFailed);
    let oversized = "x".repeat(17 * 1024);
    let json = reset_page(
        &app,
        "POST",
        PASSWORD_RESET_PATH,
        &[
            ("token", &token),
            ("password", &oversized),
            ("confirm_password", &oversized),
        ],
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert!(serde_json::from_str::<ApiError>(&json).is_ok());
    assert!(
        reset_page(
            &app,
            "HEAD",
            PASSWORD_RESET_PATH,
            &[],
            StatusCode::NO_CONTENT
        )
        .await
        .is_empty()
    );
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; CI runs with --include-ignored"]
async fn reset_browser_links_and_backup_codes_share_single_use_lifecycle() {
    let _fixture = FIXTURES.acquire().await.unwrap();
    let db = database();
    let app = api::router(Some(db.pool.clone()), vec![]);
    let session = token(&call(&app, json!({"action":"register","username":"browser_reset","email":"reset@example.test","password":"original password","device":"test"}), None, StatusCode::OK).await);
    let verify = code(&db, "verify");
    // A verification token cannot be used as a reset token.
    reset_page(
        &app,
        "GET",
        &format!("{PASSWORD_RESET_PATH}?token={verify}"),
        &[],
        StatusCode::BAD_REQUEST,
    )
    .await;
    call(
        &app,
        json!({"action":"verify_email","code":verify}),
        None,
        StatusCode::OK,
    )
    .await;
    let request = json!({"action":"forgot_password","email":"reset@example.test"});
    sql(&db, COOLDOWN);
    call(&app, request.clone(), None, StatusCode::OK).await;
    let link = url::Url::parse(&mail_value(&db, "reset")).unwrap();
    assert_eq!(link.path(), PASSWORD_RESET_PATH);
    let uri = format!("{}?{}", link.path(), link.query().unwrap());
    let reset = code(&db, "reset");
    let body = diesel::sql_query("SELECT body FROM mail_outbox WHERE body LIKE 'Thiscord reset%' ORDER BY created_at DESC LIMIT 1")
        .get_result::<BodyRow>(&mut db.pool.get().unwrap()).unwrap().body;
    assert!(body.contains(&format!("Backup reset code:\n\n{reset}\n\n")));
    reset_page(&app, "HEAD", &uri, &[], StatusCode::NO_CONTENT).await;
    for _ in 0..2 {
        let html = reset_page(&app, "GET", &uri, &[], StatusCode::OK).await;
        assert!(html.contains("Choose a new password"));
        assert!(html.contains(&format!("name=\"token\" value=\"{reset}\"")));
        assert!(html.contains(&format!("method=\"post\" action=\"{PASSWORD_RESET_PATH}\"")));
    }
    // Opening/scanning the link does not change the password or revoke sessions.
    call(
        &app,
        json!({"action":"current"}),
        Some(&session),
        StatusCode::OK,
    )
    .await;
    let submit = |password: &str, confirmation: &str| {
        vec![
            ("token".to_owned(), reset.clone()),
            ("password".to_owned(), password.to_owned()),
            ("confirm_password".to_owned(), confirmation.to_owned()),
        ]
    };
    for (password, confirmation, message) in [
        (
            "new password with <>&+",
            "different password",
            "Passwords do not match",
        ),
        ("short", "short", "at least 12 characters"),
    ] {
        let values = submit(password, confirmation);
        let fields: Vec<_> = values
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let html = reset_page(
            &app,
            "POST",
            PASSWORD_RESET_PATH,
            &fields,
            StatusCode::BAD_REQUEST,
        )
        .await;
        assert!(html.contains(message));
        assert!(html.contains("<form"));
        assert!(!html.contains(password));
    }
    let password = "new password with <>&+";
    let values = submit(password, password);
    let fields: Vec<_> = values
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let html = reset_page(&app, "POST", PASSWORD_RESET_PATH, &fields, StatusCode::OK).await;
    assert!(html.contains("Password changed"));
    assert!(!html.contains(&reset));
    assert!(!html.contains(password));
    assert!(!html.contains("<form"));
    reset_page(
        &app,
        "POST",
        PASSWORD_RESET_PATH,
        &fields,
        StatusCode::BAD_REQUEST,
    )
    .await;
    reset_page(&app, "GET", &uri, &[], StatusCode::BAD_REQUEST).await;
    call(
        &app,
        json!({"action":"reset_password","code":reset,"password":"another password"}),
        None,
        StatusCode::UNAUTHORIZED,
    )
    .await;
    call(
        &app,
        json!({"action":"current"}),
        Some(&session),
        StatusCode::UNAUTHORIZED,
    )
    .await;
    call(&app, json!({"action":"login","login":"browser_reset","password":"original password","device":"test"}), None, StatusCode::UNAUTHORIZED).await;
    call(
        &app,
        json!({"action":"login","login":"browser_reset","password":password,"device":"test"}),
        None,
        StatusCode::OK,
    )
    .await;
    // A resend invalidates the older link, and using the backup invalidates the new one.
    sql(&db, COOLDOWN);
    call(&app, request.clone(), None, StatusCode::OK).await;
    let old = code(&db, "reset");
    sql(&db, COOLDOWN);
    call(&app, request.clone(), None, StatusCode::OK).await;
    reset_page(
        &app,
        "GET",
        &format!("{PASSWORD_RESET_PATH}?token={old}"),
        &[],
        StatusCode::BAD_REQUEST,
    )
    .await;
    let backup = code(&db, "reset");
    call(
        &app,
        json!({"action":"reset_password","code":backup,"password":"backup password"}),
        None,
        StatusCode::OK,
    )
    .await;
    reset_page(
        &app,
        "GET",
        &format!("{PASSWORD_RESET_PATH}?token={backup}"),
        &[],
        StatusCode::BAD_REQUEST,
    )
    .await;
    sql(&db, COOLDOWN);
    call(&app, request, None, StatusCode::OK).await;
    let expired = code(&db, "reset");
    sql(
        &db,
        "UPDATE account_codes SET expires_at=now()-interval '1 second' WHERE purpose='reset'",
    );
    reset_page(
        &app,
        "GET",
        &format!("{PASSWORD_RESET_PATH}?token={expired}"),
        &[],
        StatusCode::BAD_REQUEST,
    )
    .await;
    reset_page(
        &app,
        "POST",
        PASSWORD_RESET_PATH,
        &[
            ("token", &expired),
            ("password", password),
            ("confirm_password", password),
        ],
        StatusCode::BAD_REQUEST,
    )
    .await;
    // Browser attempts use the same durable per-IP sensitive-operation budget.
    sql(&db, "DELETE FROM auth_limits");
    for _ in 0..30 {
        reset_page(
            &app,
            "POST",
            PASSWORD_RESET_PATH,
            &[
                ("token", &expired),
                ("password", password),
                ("confirm_password", password),
            ],
            StatusCode::BAD_REQUEST,
        )
        .await;
    }
    reset_page(
        &app,
        "POST",
        PASSWORD_RESET_PATH,
        &[
            ("token", &expired),
            ("password", password),
            ("confirm_password", password),
        ],
        StatusCode::TOO_MANY_REQUESTS,
    )
    .await;
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; CI runs with --include-ignored"]
async fn profile_pictures_are_owned_persistent_replaceable_and_deleted_with_account() {
    let _fixture = FIXTURES.acquire().await.unwrap();
    use base64::{Engine, engine::general_purpose::STANDARD};
    let db = database();
    let app = api::router(Some(db.pool.clone()), vec![]);
    let owner = token(&call(&app, json!({"action":"register","username":"picture_owner","email":"picture@example.test","password":"a long test password","device":"test"}), None, StatusCode::OK).await);
    let other = token(&call(&app, json!({"action":"register","username":"picture_other","email":"other@example.test","password":"a long test password","device":"test"}), None, StatusCode::OK).await);
    let mut input = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(40, 80)
        .write_to(&mut input, image::ImageFormat::Jpeg)
        .unwrap();
    let upload = json!({"action":"set_avatar","image_base64":STANDARD.encode(input.into_inner())});
    call(&app, upload.clone(), None, StatusCode::UNAUTHORIZED).await;
    let saved = call(&app, upload.clone(), Some(&owner), StatusCode::OK).await;
    let first = saved["account"]["avatar_id"].as_str().unwrap().to_owned();
    let picture = |id: &str| {
        Request::builder()
            .uri(format!("{AVATAR_PATH}/{id}"))
            .body(Body::empty())
            .unwrap()
    };
    let response = app.clone().oneshot(picture(&first)).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["content-type"], "image/png");
    assert_eq!(response.headers()["x-content-type-options"], "nosniff");
    let png = to_bytes(response.into_body(), 300_000).await.unwrap();
    let decoded = image::load_from_memory(&png).unwrap();
    assert_eq!(
        (decoded.width(), decoded.height()),
        (AVATAR_SIZE, AVATAR_SIZE)
    );
    // No in-memory service state is required to retrieve the saved picture.
    let restarted = api::router(Some(db.pool.clone()), vec![]);
    assert_eq!(
        restarted.oneshot(picture(&first)).await.unwrap().status(),
        StatusCode::OK
    );
    for invalid in [
        json!({"action":"set_avatar","image_base64":"bad image"}),
        json!({"action":"set_avatar","image_base64":"x".repeat(MAX_AVATAR_BASE64+1)}),
    ] {
        call(&app, invalid, Some(&owner), StatusCode::BAD_REQUEST).await;
    }
    let current = call(
        &app,
        json!({"action":"current"}),
        Some(&owner),
        StatusCode::OK,
    )
    .await;
    assert_eq!(current["account"]["avatar_id"], first);
    assert!(
        call(
            &app,
            json!({"action":"current"}),
            Some(&other),
            StatusCode::OK
        )
        .await["account"]["avatar_id"]
            .is_null()
    );
    call(
        &app,
        json!({"action":"set_avatar","image_base64":null,"account_id":saved["account"]["id"]}),
        Some(&other),
        StatusCode::BAD_REQUEST,
    )
    .await;
    call(
        &app,
        json!({"action":"set_avatar","image_base64":null}),
        Some(&other),
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        app.clone().oneshot(picture(&first)).await.unwrap().status(),
        StatusCode::OK
    );
    let replacement = call(&app, upload.clone(), Some(&owner), StatusCode::OK).await;
    let second = replacement["account"]["avatar_id"].as_str().unwrap();
    assert_ne!(first, second);
    let missing = app.clone().oneshot(picture(&first)).await.unwrap();
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    let request_id = missing.headers()["x-request-id"]
        .to_str()
        .unwrap()
        .to_owned();
    let error: ApiError =
        serde_json::from_slice(&to_bytes(missing.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(error.request_id.to_string(), request_id);
    let removed = call(
        &app,
        json!({"action":"set_avatar","image_base64":null}),
        Some(&owner),
        StatusCode::OK,
    )
    .await;
    assert!(removed["account"]["avatar_id"].is_null());
    assert_eq!(
        app.clone().oneshot(picture(second)).await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        app.clone()
            .oneshot(picture("invalid"))
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
    // Extractor body limits must keep the shared wire error format.
    call(
        &app,
        json!({"action":"set_avatar","image_base64":"x".repeat(MAX_AVATAR_BASE64+2048)}),
        Some(&owner),
        StatusCode::BAD_REQUEST,
    )
    .await;
    let last = call(&app, upload.clone(), Some(&owner), StatusCode::OK).await;
    call(
        &app,
        json!({"action":"reauthenticate","password":"a long test password"}),
        Some(&owner),
        StatusCode::OK,
    )
    .await;
    call(
        &app,
        json!({"action":"delete_account","confirmation":"picture_owner"}),
        Some(&owner),
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        app.clone()
            .oneshot(picture(last["account"]["avatar_id"].as_str().unwrap()))
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    call(&app, upload, Some(&owner), StatusCode::UNAUTHORIZED).await;
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; CI runs with --include-ignored"]
async fn verification_links_are_single_use_and_expire() {
    let _fixture = FIXTURES.acquire().await.unwrap();
    let db = database();
    let app = api::router(Some(db.pool.clone()), vec![]);
    let session=token(&call(&app,json!({"action":"register","username":"link_user","email":"link@example.com","password":"a long test password","device":"test"}),None,StatusCode::OK).await);
    let link = mail_value(&db, "verify");
    let url = url::Url::parse(&link).unwrap();
    assert_eq!(url.path(), EMAIL_VERIFICATION_PATH);
    let uri = format!("{}?{}", url.path(), url.query().unwrap());
    let token_value = code(&db, "verify");
    let verified = async || {
        call(
            &app,
            json!({"action":"current"}),
            Some(&session),
            StatusCode::OK,
        )
        .await["account"]["email_verified"]
            .as_bool()
            .unwrap()
    };
    let (status, html) = link_request(&app, "HEAD", &uri, &[]).await;
    assert_eq!((status, html.as_str()), (StatusCode::NO_CONTENT, ""));
    // Fetchers without Fetch Metadata (mail gateways, scanners, old browsers),
    // subresource loads and speculative prefetch/prerender only see a form. A
    // speculative load gets an error status, so the browser does not show it in
    // place of the real navigation that follows a click.
    for (headers, expected) in [
        (&[][..], StatusCode::OK),
        (
            &[("sec-fetch-mode", "no-cors"), ("sec-fetch-dest", "image")][..],
            StatusCode::OK,
        ),
        (
            &[("sec-fetch-mode", "navigate"), ("sec-fetch-dest", "iframe")][..],
            StatusCode::OK,
        ),
        (
            &[
                NAVIGATE[0],
                NAVIGATE[1],
                ("sec-purpose", "prefetch;prerender"),
            ][..],
            StatusCode::SERVICE_UNAVAILABLE,
        ),
        (
            &[NAVIGATE[0], NAVIGATE[1], ("purpose", "prefetch")][..],
            StatusCode::SERVICE_UNAVAILABLE,
        ),
    ] {
        let (status, html) = link_request(&app, "GET", &uri, headers).await;
        assert_eq!(status, expected, "{headers:?}");
        assert!(html.contains("Confirm your email address"), "{headers:?}");
        assert!(html.contains(&format!(
            "method=\"post\" action=\"{EMAIL_VERIFICATION_PATH}\""
        )));
        assert!(html.contains(&format!("name=\"token\" value=\"{token_value}\"")));
        assert!(!verified().await, "{headers:?}");
    }
    // A link opened in a browser (from a mail app or webmail) verifies at once.
    let (status, html) = open_link(&app, &uri).await;
    assert_eq!(status, StatusCode::OK);
    assert!(html.contains("Email verified"));
    assert!(!html.contains(&token_value));
    assert!(verified().await);
    assert_eq!(open_link(&app, &uri).await.0, StatusCode::BAD_REQUEST);
    let (status, html) = link_request(&app, "POST", EMAIL_VERIFICATION_PATH, &[]).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(html.contains("no longer valid"));
    // A body the form extractor rejects, and other methods, keep the route's headers.
    let json = Request::builder()
        .method("POST")
        .uri(EMAIL_VERIFICATION_PATH)
        .header("content-type", "application/json")
        .body(Body::from(r#"{"token":"x"}"#))
        .unwrap();
    let (status, html) = page_response(&app, json).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(html.contains("no longer valid"));
    let (status, body) = link_request(&app, "PUT", &uri, &[]).await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    let error: ApiError = serde_json::from_str(&body).unwrap();
    assert_eq!(error.code, thiscord_shared::ErrorCode::MethodNotAllowed);

    // The fallback form verifies with the token alone: no cookie or session.
    sql(&db, "UPDATE accounts SET email_verified=FALSE");
    sql(&db, COOLDOWN);
    call(
        &app,
        json!({"action":"send_verification"}),
        Some(&session),
        StatusCode::OK,
    )
    .await;
    let token_value = code(&db, "verify");
    let uri = format!("{EMAIL_VERIFICATION_PATH}?token={token_value}");
    assert_eq!(link_request(&app, "GET", &uri, &[]).await.0, StatusCode::OK);
    assert!(!verified().await);
    let (status, html) = submit_verification(&app, &token_value).await;
    assert_eq!(status, StatusCode::OK);
    assert!(html.contains("Email verified"));
    assert!(verified().await);
    assert_eq!(
        submit_verification(&app, &token_value).await.0,
        StatusCode::BAD_REQUEST
    );

    sql(&db, "UPDATE accounts SET email_verified=FALSE");
    sql(&db, COOLDOWN);
    call(
        &app,
        json!({"action":"send_verification"}),
        Some(&session),
        StatusCode::OK,
    )
    .await;
    let url = url::Url::parse(&mail_value(&db, "verify")).unwrap();
    sql(
        &db,
        "UPDATE account_codes SET expires_at=now()-interval '1 second'",
    );
    let uri = format!("{}?{}", url.path(), url.query().unwrap());
    assert_eq!(open_link(&app, &uri).await.0, StatusCode::BAD_REQUEST);
}
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; CI runs with --include-ignored"]
async fn pending_accounts_can_correct_their_email_before_verifying() {
    let _fixture = FIXTURES.acquire().await.unwrap();
    let db = database();
    let app = api::router(Some(db.pool.clone()), vec![]);
    let password = "a long test password";
    let session = token(&call(&app,json!({"action":"register","username":"pending_user","email":"typo@example.com","password":password,"device":"test"}),None,StatusCode::OK).await);
    let mistyped = code(&db, "verify");
    call(&app,json!({"action":"register","username":"pending_peer","email":"taken@example.com","password":password,"device":"test"}),None,StatusCode::OK).await;
    let change = |email: &str| json!({"action":"change_email","email":email});
    // Changing an identifier needs recent reauthentication.
    call(
        &app,
        change("fixed@example.com"),
        Some(&session),
        StatusCode::FORBIDDEN,
    )
    .await;
    call(
        &app,
        json!({"action":"reauthenticate","password":password}),
        Some(&session),
        StatusCode::OK,
    )
    .await;
    call(
        &app,
        change("not an email"),
        Some(&session),
        StatusCode::BAD_REQUEST,
    )
    .await;
    call(
        &app,
        change("taken@example.com"),
        Some(&session),
        StatusCode::BAD_REQUEST,
    )
    .await;
    let changed = call(
        &app,
        change(" Fixed@Example.com "),
        Some(&session),
        StatusCode::OK,
    )
    .await;
    assert_eq!(changed["account"]["email"], "fixed@example.com");
    assert_eq!(changed["account"]["email_verified"], false);
    assert_eq!(
        count(
            &db,
            "SELECT count(*) AS count FROM mail_outbox WHERE recipient='typo@example.com'"
        ),
        0
    );
    // The link sent to the mistyped address no longer verifies anything.
    call(
        &app,
        json!({"action":"verify_email","code":mistyped}),
        None,
        StatusCode::UNAUTHORIZED,
    )
    .await;
    call(
        &app,
        json!({"action":"verify_email","code":code(&db, "verify")}),
        None,
        StatusCode::OK,
    )
    .await;
    let current = call(
        &app,
        json!({"action":"current"}),
        Some(&session),
        StatusCode::OK,
    )
    .await;
    assert_eq!(current["account"]["email"], "fixed@example.com");
    assert_eq!(current["account"]["email_verified"], true);
    // Verified addresses change only after confirmation (see below).
    let pending = call(
        &app,
        change("other@example.com"),
        Some(&session),
        StatusCode::OK,
    )
    .await;
    assert_eq!(pending["account"]["email"], "fixed@example.com");
    assert_eq!(pending["account"]["pending_email"], "other@example.com");
}

#[derive(QueryableByName)]
struct Count {
    #[diesel(sql_type = diesel::sql_types::BigInt)]
    count: i64,
}
fn count(db: &Database, query: &str) -> i64 {
    diesel::sql_query(query)
        .get_result::<Count>(&mut db.pool.get().unwrap())
        .unwrap()
        .count
}
/// The confirmation link most recently emailed for an email change.
fn email_change_link(db: &Database) -> String {
    let url = url::Url::parse(&mail_value(db, "confirm")).unwrap();
    assert_eq!(url.path(), EMAIL_VERIFICATION_PATH);
    format!("{}?{}", url.path(), url.query().unwrap())
}
/// Fetch Metadata of a link the user opens in a current browser.
const NAVIGATE: [(&str, &str); 2] = [
    ("sec-fetch-mode", "navigate"),
    ("sec-fetch-dest", "document"),
];
/// Lifts the per-recipient account-mail throttle between steps of a test.
const COOLDOWN: &str = "DELETE FROM mail_recipient_limits";
/// A request to the verification route; every response carries the account-page headers.
async fn link_request(
    app: &Router,
    method: &str,
    uri: &str,
    headers: &[(&str, &str)],
) -> (StatusCode, String) {
    let mut builder = Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let body = if method == "POST" {
        builder = builder.header("content-type", "application/x-www-form-urlencoded");
        Body::from("token=malformed")
    } else {
        Body::empty()
    };
    page_response(app, builder.body(body).unwrap()).await
}
async fn page_response(app: &Router, request: Request<Body>) -> (StatusCode, String) {
    let response = app.clone().oneshot(request).await.unwrap();
    let headers = response.headers();
    assert_eq!(headers["cache-control"], "no-store");
    assert_eq!(headers["referrer-policy"], "no-referrer");
    let policy = headers["content-security-policy"].to_str().unwrap();
    assert!(policy.starts_with("default-src 'none'"), "{policy}");
    assert!(policy.contains("frame-ancestors 'none'"), "{policy}");
    assert!(policy.contains("form-action 'self'"), "{policy}");
    let status = response.status();
    let html = to_bytes(response.into_body(), 16384).await.unwrap();
    (status, String::from_utf8(html.to_vec()).unwrap())
}
/// Opens a verification link the way a browser does when the user clicks it.
async fn open_link(app: &Router, uri: &str) -> (StatusCode, String) {
    link_request(app, "GET", uri, &NAVIGATE).await
}
/// Submits the fallback confirmation form, as a plain form post without cookies.
async fn submit_verification(app: &Router, token: &str) -> (StatusCode, String) {
    let body = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("token", token)
        .finish();
    let request = Request::builder()
        .method("POST")
        .uri(EMAIL_VERIFICATION_PATH)
        .header("content-type", "application/x-www-form-urlencoded")
        .header("origin", "null")
        .body(Body::from(body))
        .unwrap();
    page_response(app, request).await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; CI runs with --include-ignored"]
async fn verified_accounts_change_username_and_confirm_new_email() {
    let _fixture = FIXTURES.acquire().await.unwrap();
    let db = database();
    let app = api::router(Some(db.pool.clone()), vec![]);
    let password = "a long test password";
    let register = |username: &str, email: &str| json!({"action":"register","username":username,"email":email,"password":password,"device":"test"});
    let login =
        |login: &str| json!({"action":"login","login":login,"password":password,"device":"test"});
    let session = token(
        &call(
            &app,
            register("rename_me", "old@example.com"),
            None,
            StatusCode::OK,
        )
        .await,
    );
    let verify = json!({"action":"verify_email","code":code(&db, "verify")});
    call(&app, verify, None, StatusCode::OK).await;
    call(
        &app,
        register("taken_name", "taken@example.com"),
        None,
        StatusCode::OK,
    )
    .await;
    let rename = |username: &str| json!({"action":"change_username","username":username});
    let change = |email: &str| json!({"action":"change_email","email":email});
    // Both identifiers need recent reauthentication. The refusal says so, so
    // clients can ask for the password in place and retry.
    let refused = call(
        &app,
        rename("new_name"),
        Some(&session),
        StatusCode::FORBIDDEN,
    )
    .await;
    assert_eq!(refused["code"], "forbidden");
    assert_eq!(refused["reauthenticate"], true);
    // The refusal names its session. A retry naming it runs only on that
    // session: another session (a cookie replaced by another tab) or a bad
    // value is refused before anything runs; the same session goes ahead.
    let refused_session = refused["session"].as_str().unwrap().to_owned();
    let other = token(&call(&app, login("rename_me"), None, StatusCode::OK).await);
    for (token, named, expected) in [
        (&other, refused_session.as_str(), StatusCode::CONFLICT),
        (&session, "not-a-session", StatusCode::CONFLICT),
        (&session, refused_session.as_str(), StatusCode::FORBIDDEN),
    ] {
        let body = call_with(
            &app,
            rename("new_name"),
            Some(token),
            &[(RETRY_SESSION_HEADER, named)],
            expected,
        )
        .await;
        assert_eq!(body["code"] == "conflict", expected == StatusCode::CONFLICT);
    }
    // A change that would fail anyway says why, without asking to confirm first.
    for refused in [
        call(
            &app,
            rename("taken_name"),
            Some(&session),
            StatusCode::BAD_REQUEST,
        )
        .await,
        call(
            &app,
            change("taken@example.com"),
            Some(&session),
            StatusCode::BAD_REQUEST,
        )
        .await,
    ] {
        assert!(refused.get("reauthenticate").is_none());
    }
    call(
        &app,
        change("new@example.com"),
        Some(&session),
        StatusCode::FORBIDDEN,
    )
    .await;
    let reauthenticate = json!({"action":"reauthenticate","password":password});
    // The confirmation is bound like the retry: confirming on a replaced
    // session (another tab signed in again) is refused and confirms nothing,
    // so that session still needs its own confirmation.
    call_with(
        &app,
        reauthenticate.clone(),
        Some(&other),
        &[(RETRY_SESSION_HEADER, &refused_session)],
        StatusCode::CONFLICT,
    )
    .await;
    call(
        &app,
        rename("other_name"),
        Some(&other),
        StatusCode::FORBIDDEN,
    )
    .await;
    call_with(
        &app,
        reauthenticate,
        Some(&session),
        &[(RETRY_SESSION_HEADER, &refused_session)],
        StatusCode::OK,
    )
    .await;

    for invalid in ["x", "has space", "taken_name", "Rename_Me"] {
        call(
            &app,
            rename(invalid),
            Some(&session),
            StatusCode::BAD_REQUEST,
        )
        .await;
    }
    // After confirming, the bound retry completes.
    let renamed = call_with(
        &app,
        rename(" New_Name "),
        Some(&session),
        &[(RETRY_SESSION_HEADER, &refused_session)],
        StatusCode::OK,
    )
    .await;
    assert_eq!(renamed["account"]["username"], "new_name");
    call(&app, login("rename_me"), None, StatusCode::UNAUTHORIZED).await;
    call(&app, login("new_name"), None, StatusCode::OK).await;

    for invalid in ["not an email", "taken@example.com", "OLD@example.com"] {
        call(
            &app,
            change(invalid),
            Some(&session),
            StatusCode::BAD_REQUEST,
        )
        .await;
    }
    // A reset requested now goes to the current address; confirming a change revokes it.
    let forgot = json!({"action":"forgot_password","email":"old@example.com"});
    sql(&db, COOLDOWN);
    call(&app, forgot, None, StatusCode::OK).await;
    let reset = code(&db, "reset");
    let pending = call(
        &app,
        change("First@Example.com"),
        Some(&session),
        StatusCode::OK,
    )
    .await;
    assert_eq!(pending["account"]["email"], "old@example.com");
    assert_eq!(pending["account"]["email_verified"], true);
    assert_eq!(pending["account"]["pending_email"], "first@example.com");
    let first = email_change_link(&db);
    let unsent = "SELECT count(*) AS count FROM mail_outbox WHERE recipient='first@example.com'";
    assert_eq!(count(&db, unsent), 1);
    // Replacing the pending address withdraws unsent mail and the earlier link.
    call(
        &app,
        change("second@example.com"),
        Some(&session),
        StatusCode::OK,
    )
    .await;
    assert_eq!(count(&db, unsent), 0);
    assert_eq!(open_link(&app, &first).await.0, StatusCode::BAD_REQUEST);
    // Resending issues a new link to the pending address only.
    let second = email_change_link(&db);
    let resend = json!({"action":"send_verification"});
    // Within a minute of the last mail to that address, nothing is replaced.
    let refused = call(
        &app,
        resend.clone(),
        Some(&session),
        StatusCode::TOO_MANY_REQUESTS,
    )
    .await;
    assert_eq!(
        refused["message"],
        "An email was just sent to this address. Wait a minute, then try again"
    );
    assert_eq!(email_change_link(&db), second);
    sql(&db, COOLDOWN);
    call(&app, resend, Some(&session), StatusCode::OK).await;
    let resent = email_change_link(&db);
    assert_ne!(second, resent);
    assert_eq!(open_link(&app, &second).await.0, StatusCode::BAD_REQUEST);
    // An address that was just mailed is refused before asking for a
    // confirmation that could not help.
    sql(&db, "UPDATE sessions SET reauthenticated_at=NULL");
    let throttled = call(
        &app,
        change("second@example.com"),
        Some(&session),
        StatusCode::TOO_MANY_REQUESTS,
    )
    .await;
    assert_eq!(throttled["reauthenticate"], json!(null));
    sql(&db, "UPDATE sessions SET reauthenticated_at=now()");
    // Cancelling withdraws the change.
    let cancel = json!({"action":"cancel_email_change"});
    let cancelled = call(&app, cancel, Some(&session), StatusCode::OK).await;
    assert!(cancelled["account"].get("pending_email").is_none());
    assert_eq!(open_link(&app, &resent).await.0, StatusCode::BAD_REQUEST);

    // An address claimed by another account before confirmation is refused.
    call(
        &app,
        change("race@example.com"),
        Some(&session),
        StatusCode::OK,
    )
    .await;
    let raced = email_change_link(&db);
    sql(
        &db,
        "UPDATE accounts SET email='race@example.com' WHERE username='taken_name'",
    );
    let (status, html) = open_link(&app, &raced).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(html.contains("already in use"));

    call(
        &app,
        change("final@example.com"),
        Some(&session),
        StatusCode::OK,
    )
    .await;
    // A fetch without Fetch Metadata (a scanner) changes nothing; the fallback
    // form then confirms the change like the link itself.
    let link = email_change_link(&db);
    let (status, html) = link_request(&app, "GET", &link, &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert!(html.contains("Confirm your email address"));
    let current = call(
        &app,
        json!({"action":"current"}),
        Some(&session),
        StatusCode::OK,
    )
    .await;
    assert_eq!(current["account"]["email"], "old@example.com");
    assert_eq!(current["account"]["pending_email"], "final@example.com");
    let token_value = link.split_once("token=").unwrap().1;
    let (status, html) = submit_verification(&app, token_value).await;
    assert_eq!(status, StatusCode::OK);
    assert!(html.contains("Email address changed"));
    let current = call(
        &app,
        json!({"action":"current"}),
        Some(&session),
        StatusCode::OK,
    )
    .await;
    assert_eq!(current["account"]["email"], "final@example.com");
    assert_eq!(current["account"]["email_verified"], true);
    assert!(current["account"].get("pending_email").is_none());
    // The previous address is told, and its reset code no longer works.
    let notice = "SELECT count(*) AS count FROM mail_outbox WHERE recipient='old@example.com' AND body LIKE 'Thiscord email address changed%'";
    assert_eq!(count(&db, notice), 1);
    let reset = json!({"action":"reset_password","code":reset,"password":"another long password"});
    call(&app, reset, None, StatusCode::UNAUTHORIZED).await;
    call(&app, login("final@example.com"), None, StatusCode::OK).await;
    call(
        &app,
        login("old@example.com"),
        None,
        StatusCode::UNAUTHORIZED,
    )
    .await;
}
fn sql(db: &Database, command: &str) {
    db.pool.get().unwrap().batch_execute(command).unwrap();
}
fn token(body: &Value) -> String {
    body["session"]["token"].as_str().unwrap().to_owned()
}
fn login(password: &str) -> Value {
    json!({"action":"login","login":"alice","password":password,"device":"test"})
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; CI runs with --include-ignored"]
async fn accounts_sessions_recovery_and_deletion() {
    let _fixture = FIXTURES.acquire().await.unwrap();
    let db = database();
    let app = api::router(Some(db.pool.clone()), vec![]);
    let register = json!({"action":"register","username":"Alice","email":"Alice@example.com","password":"correct horse battery","device":"laptop"});
    let initial = call(&app, register.clone(), None, StatusCode::OK).await;
    assert_eq!(initial["session"]["account"]["username"], "alice");
    assert_eq!(initial["session"]["account"]["email"], "alice@example.com");
    assert!(!initial.to_string().contains("password_hash"));
    let first = token(&initial);
    call(&app, register, None, StatusCode::CONFLICT).await;
    call(
        &app,
        login("wrong password"),
        None,
        StatusCode::UNAUTHORIZED,
    )
    .await;
    call(
        &app,
        json!({"action":"current"}),
        None,
        StatusCode::UNAUTHORIZED,
    )
    .await;
    let verify = code(&db, "verify");
    call(
        &app,
        json!({"action":"verify_email","code":verify}),
        None,
        StatusCode::OK,
    )
    .await;
    call(
        &app,
        json!({"action":"verify_email","code":verify}),
        None,
        StatusCode::UNAUTHORIZED,
    )
    .await;
    let current = call(
        &app,
        json!({"action":"current"}),
        Some(&first),
        StatusCode::OK,
    )
    .await;
    assert_eq!(current["account"]["email_verified"], true);
    call(
        &app,
        json!({"action":"update_profile","display_name":"Alice A","bio":"Hello <script>"}),
        Some(&first),
        StatusCode::OK,
    )
    .await;
    let second = token(&call(&app, login("correct horse battery"), None, StatusCode::OK).await);
    let sessions = call(
        &app,
        json!({"action":"sessions"}),
        Some(&first),
        StatusCode::OK,
    )
    .await;
    assert_eq!(sessions["sessions"].as_array().unwrap().len(), 2);
    let other = sessions["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["current"] == false)
        .unwrap()["id"]
        .clone();
    call(
        &app,
        json!({"action":"revoke_session","session_id":other}),
        Some(&first),
        StatusCode::OK,
    )
    .await;
    call(
        &app,
        json!({"action":"current"}),
        Some(&second),
        StatusCode::UNAUTHORIZED,
    )
    .await;
    let rotated = token(
        &call(
            &app,
            json!({"action":"rotate"}),
            Some(&first),
            StatusCode::OK,
        )
        .await,
    );
    call(
        &app,
        json!({"action":"current"}),
        Some(&rotated),
        StatusCode::OK,
    )
    .await;
    call(
        &app,
        json!({"action":"current"}),
        Some(&first),
        StatusCode::UNAUTHORIZED,
    )
    .await;
    // Reuse of a consumed token revokes the entire device session.
    call(
        &app,
        json!({"action":"current"}),
        Some(&rotated),
        StatusCode::UNAUTHORIZED,
    )
    .await;
    let active = token(&call(&app, login("correct horse battery"), None, StatusCode::OK).await);
    // A password that would be refused anyway is refused without a prompt.
    let short = call(
        &app,
        json!({"action":"change_password","password":"short"}),
        Some(&active),
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert_eq!(short["reauthenticate"], json!(null));
    call(
        &app,
        json!({"action":"change_password","password":"new correct password"}),
        Some(&active),
        StatusCode::FORBIDDEN,
    )
    .await;
    call(
        &app,
        json!({"action":"reauthenticate","password":"correct horse battery"}),
        Some(&active),
        StatusCode::OK,
    )
    .await;
    call(
        &app,
        json!({"action":"unlink_identity","provider":"password"}),
        Some(&active),
        StatusCode::FORBIDDEN,
    )
    .await;
    call(
        &app,
        json!({"action":"change_password","password":"new correct password"}),
        Some(&active),
        StatusCode::OK,
    )
    .await;
    call(
        &app,
        json!({"action":"current"}),
        Some(&active),
        StatusCode::UNAUTHORIZED,
    )
    .await;
    sql(&db, "DELETE FROM auth_limits");
    call(
        &app,
        login("correct horse battery"),
        None,
        StatusCode::UNAUTHORIZED,
    )
    .await;
    let active = token(&call(&app, login("new correct password"), None, StatusCode::OK).await);
    let missing = call(
        &app,
        json!({"action":"forgot_password","email":"absent@example.com"}),
        None,
        StatusCode::OK,
    )
    .await;
    sql(&db, COOLDOWN);
    let existing = call(
        &app,
        json!({"action":"forgot_password","email":"alice@example.com"}),
        None,
        StatusCode::OK,
    )
    .await;
    assert_eq!(missing, existing);
    let reset = code(&db, "reset");
    call(
        &app,
        json!({"action":"reset_password","code":reset,"password":"recovered password"}),
        None,
        StatusCode::OK,
    )
    .await;
    call(
        &app,
        json!({"action":"reset_password","code":reset,"password":"recovered password"}),
        None,
        StatusCode::UNAUTHORIZED,
    )
    .await;
    call(
        &app,
        json!({"action":"current"}),
        Some(&active),
        StatusCode::UNAUTHORIZED,
    )
    .await;
    let active = token(&call(&app, login("recovered password"), None, StatusCode::OK).await);
    sql(
        &db,
        "UPDATE sessions SET expires_at=now()-interval '1 second'",
    );
    call(
        &app,
        json!({"action":"current"}),
        Some(&active),
        StatusCode::UNAUTHORIZED,
    )
    .await;
    let active = token(&call(&app, login("recovered password"), None, StatusCode::OK).await);
    call(
        &app,
        json!({"action":"logout_all"}),
        Some(&active),
        StatusCode::OK,
    )
    .await;
    call(
        &app,
        json!({"action":"current"}),
        Some(&active),
        StatusCode::UNAUTHORIZED,
    )
    .await;
    let active = token(&call(&app, login("recovered password"), None, StatusCode::OK).await);
    call(
        &app,
        json!({"action":"delete_account","confirmation":"alice"}),
        Some(&active),
        StatusCode::FORBIDDEN,
    )
    .await;
    call(
        &app,
        json!({"action":"reauthenticate","password":"recovered password"}),
        Some(&active),
        StatusCode::OK,
    )
    .await;
    call(
        &app,
        json!({"action":"delete_account","confirmation":"wrong"}),
        Some(&active),
        StatusCode::BAD_REQUEST,
    )
    .await;
    call(
        &app,
        json!({"action":"delete_account","confirmation":"alice"}),
        Some(&active),
        StatusCode::OK,
    )
    .await;
    call(
        &app,
        json!({"action":"current"}),
        Some(&active),
        StatusCode::UNAUTHORIZED,
    )
    .await;
    sql(&db, "DELETE FROM auth_limits");
    call(
        &app,
        login("recovered password"),
        None,
        StatusCode::UNAUTHORIZED,
    )
    .await;
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; CI runs with --include-ignored"]
async fn validation_throttling_and_oauth_rejection() {
    let _fixture = FIXTURES.acquire().await.unwrap();
    let db = database();
    let app = api::router(Some(db.pool.clone()), vec![]);
    call(&app,json!({"action":"register","username":"x","email":"a@example.com","password":"short","device":"test"}),None,StatusCode::BAD_REQUEST).await;
    call(
        &app,
        json!({"action":"unknown_action"}),
        None,
        StatusCode::BAD_REQUEST,
    )
    .await;
    for _ in 0..6 {
        call(
            &app,
            login("invalid password"),
            None,
            StatusCode::UNAUTHORIZED,
        )
        .await;
    }
    call(
        &app,
        login("invalid password"),
        None,
        StatusCode::TOO_MANY_REQUESTS,
    )
    .await;
    call(
        &app,
        json!({"action":"google_complete","ticket":"unknown"}),
        None,
        StatusCode::UNAUTHORIZED,
    )
    .await;
    call(&app,json!({"action":"google_start","purpose":"login","device":"test","callback":"https://evil.test"}),None,StatusCode::BAD_REQUEST).await;
    let response = app
        .oneshot(
            Request::builder()
                .uri(format!(
                    "{GOOGLE_CALLBACK_PATH}?state=unrecognized&code=replayed"
                ))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; CI runs with --include-ignored"]
async fn oauth_cancellation_expiry_and_callback_replay() {
    let _fixture = FIXTURES.acquire().await.unwrap();
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    use sha2::{Digest, Sha256};
    let db = database();
    let app = api::router(Some(db.pool.clone()), vec![]);
    let state = "local-test-state";
    let ticket = URL_SAFE_NO_PAD.encode([7u8; 32]);
    // The browser attempt's cookie secret, as `google_start` would have set it.
    let browser = URL_SAFE_NO_PAD.encode([9u8; 32]);
    let digest = |s: &str| URL_SAFE_NO_PAD.encode(Sha256::digest(s.as_bytes()));
    let insert = || {
        diesel::sql_query("INSERT INTO oauth_attempts(state_hash,ticket_hash,verifier,nonce,purpose,device,browser_hash) VALUES($1,$2,'test-verifier','test-nonce','login','test',$3)")
        .bind::<Text,_>(digest(state)).bind::<Text,_>(digest(&ticket)).bind::<Text,_>(digest(&browser)).execute(&mut db.pool.get().unwrap()).unwrap()
    };
    insert();
    call(
        &app,
        json!({"action":"google_complete","ticket":ticket}),
        None,
        StatusCode::OK,
    )
    .await;
    let callback = || {
        Request::builder()
            .uri(format!(
                "{GOOGLE_CALLBACK_PATH}?state={state}&error=access_denied"
            ))
            .header(
                "cookie",
                format!("__Host-thiscord_google={browser}; __Host-thiscord_session=x"),
            )
            .body(Body::empty())
            .unwrap()
    };
    let response = app.clone().oneshot(callback()).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    // The consumed attempt cookie is cleared; the session cookie is untouched.
    let cleared = response.headers()["set-cookie"].to_str().unwrap();
    assert!(cleared.starts_with("__Host-thiscord_google=; Max-Age=0;"));
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert_eq!(
        app.clone().oneshot(callback()).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    call(
        &app,
        json!({"action":"google_complete","ticket":ticket}),
        None,
        StatusCode::BAD_REQUEST,
    )
    .await;
    call(
        &app,
        json!({"action":"google_cancel","ticket":ticket}),
        None,
        StatusCode::OK,
    )
    .await;
    call(
        &app,
        json!({"action":"google_complete","ticket":ticket}),
        None,
        StatusCode::UNAUTHORIZED,
    )
    .await;
    insert();
    sql(
        &db,
        "UPDATE oauth_attempts SET expires_at=now()-interval '1 second'",
    );
    assert_eq!(
        app.clone().oneshot(callback()).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    call(
        &app,
        json!({"action":"google_complete","ticket":ticket}),
        None,
        StatusCode::UNAUTHORIZED,
    )
    .await;
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; CI runs with --include-ignored"]
async fn google_attempts_refuse_other_browsers_and_ticket_only_desktop_completion() {
    let _fixture = FIXTURES.acquire().await.unwrap();
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    use sha2::{Digest, Sha256};
    let db = database();
    let app = api::router(Some(db.pool.clone()), vec![]);
    let digest = |s: &str| URL_SAFE_NO_PAD.encode(Sha256::digest(s.as_bytes()));
    let random = || URL_SAFE_NO_PAD.encode(Uuid::new_v4().as_bytes().repeat(2));
    // Browser attempts: a callback from a browser without the attempt's cookie (the
    // victim of a forwarded Google link), or with another attempt's cookie, is
    // refused with a clear page and fails the attempt; nothing reaches Google.
    for cookie in [None, Some(format!("__Host-thiscord_google={}", random()))] {
        let (state, ticket) = (random(), random());
        diesel::sql_query("INSERT INTO oauth_attempts(state_hash,ticket_hash,verifier,nonce,purpose,device,browser_hash) VALUES($1,$2,'v','n','login','test',$3)")
            .bind::<Text,_>(digest(&state)).bind::<Text,_>(digest(&ticket)).bind::<Text,_>(digest(&random()))
            .execute(&mut db.pool.get().unwrap()).unwrap();
        let mut request =
            Request::builder().uri(format!("{GOOGLE_CALLBACK_PATH}?state={state}&code=c"));
        if let Some(cookie) = cookie {
            request = request.header("cookie", cookie);
        }
        let response = app
            .clone()
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert!(response.headers().get("set-cookie").is_none());
        assert_eq!(response.headers()["cache-control"], "no-store");
        let body = to_bytes(response.into_body(), 4096).await.unwrap();
        assert!(String::from_utf8_lossy(&body).contains("not started in this browser"));
        let body = call(
            &app,
            json!({"action":"google_complete","ticket":ticket}),
            None,
            StatusCode::BAD_REQUEST,
        )
        .await;
        assert!(
            body["message"]
                .as_str()
                .unwrap()
                .starts_with("Google sign-in failed")
        );
    }

    // Desktop attempt made ready by its callback: the released 0.1.63 payload
    // (ticket only) parses, is told to update, and does not consume the attempt.
    let (ticket, completion) = (random(), random());
    diesel::sql_query("INSERT INTO oauth_attempts(state_hash,ticket_hash,verifier,nonce,purpose,device,callback,status,subject,email,completion_hash) VALUES($1,$2,'','','login','test','http://127.0.0.1:54321/thiscord/x','ready','google-desktop','google-desktop@example.com',$3)")
        .bind::<Text,_>(digest(&random())).bind::<Text,_>(digest(&ticket)).bind::<Text,_>(digest(&completion))
        .execute(&mut db.pool.get().unwrap()).unwrap();
    let body = call(
        &app,
        json!({"action":"google_complete","ticket":ticket}),
        None,
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert_eq!(body["code"], "validation_failed");
    assert_eq!(body["message"], "Check for an update first");
    call(
        &app,
        json!({"action":"google_complete","ticket":ticket,"completion":random()}),
        None,
        StatusCode::UNAUTHORIZED,
    )
    .await;
    let session = call(
        &app,
        json!({"action":"google_complete","ticket":ticket,"completion":completion}),
        None,
        StatusCode::OK,
    )
    .await;
    assert_eq!(session["result"], "session");
    call(
        &app,
        json!({"action":"google_complete","ticket":ticket,"completion":completion}),
        None,
        StatusCode::UNAUTHORIZED,
    )
    .await;
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; CI runs with --include-ignored"]
async fn reauthentication_is_limited_per_account() {
    let _fixture = FIXTURES.acquire().await.unwrap();
    let db = database();
    let app = api::router(Some(db.pool.clone()), vec![]);
    let register = |name: &str| json!({"action":"register","username":name,"email":format!("{name}@example.com"),"password":"correct horse battery","device":"test"});
    let stolen = token(&call(&app, register("alice"), None, StatusCode::OK).await);
    let other_device =
        token(&call(&app, login("correct horse battery"), None, StatusCode::OK).await);
    let bystander = token(&call(&app, register("bob"), None, StatusCode::OK).await);
    let reauthenticate = |password: &str| json!({"action":"reauthenticate","password":password});
    // `call` gives every request its own address, so only the account key applies.
    for _ in 0..6 {
        call(
            &app,
            reauthenticate("guessed password"),
            Some(&stolen),
            StatusCode::UNAUTHORIZED,
        )
        .await;
    }
    call(
        &app,
        reauthenticate("guessed password"),
        Some(&stolen),
        StatusCode::TOO_MANY_REQUESTS,
    )
    .await;
    // The budget belongs to the account, not the session, and refuses before
    // the password is checked.
    call(
        &app,
        reauthenticate("correct horse battery"),
        Some(&other_device),
        StatusCode::TOO_MANY_REQUESTS,
    )
    .await;
    call(
        &app,
        reauthenticate("correct horse battery"),
        Some(&bystander),
        StatusCode::OK,
    )
    .await;
    // Other commands keep their own budgets.
    call(
        &app,
        json!({"action":"current"}),
        Some(&stolen),
        StatusCode::OK,
    )
    .await;
    // An exhausted budget does not hide a replayed rotated token: it still
    // revokes its session instead of returning 429.
    let rotated = token(
        &call(
            &app,
            json!({"action":"rotate"}),
            Some(&other_device),
            StatusCode::OK,
        )
        .await,
    );
    call(
        &app,
        reauthenticate("guessed password"),
        Some(&other_device),
        StatusCode::UNAUTHORIZED,
    )
    .await;
    call(
        &app,
        json!({"action":"current"}),
        Some(&rotated),
        StatusCode::UNAUTHORIZED,
    )
    .await;
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; CI runs with --include-ignored"]
async fn account_mail_is_limited_per_recipient_inbox() {
    let _fixture = FIXTURES.acquire().await.unwrap();
    let db = database();
    let app = api::router(Some(db.pool.clone()), vec![]);
    let password = "a long test password";
    let register = |username: &str, email: &str| json!({"action":"register","username":username,"email":email,"password":password,"device":"test"});
    let resend = json!({"action":"send_verification"});
    let just_sent = "An email was just sent to this address. Wait a minute, then try again";
    let inbox = "inbox.owner@gmail.com";
    let queued = |purpose: &str| {
        count(
            &db,
            &format!(
                "SELECT count(*) AS count FROM mail_outbox WHERE purpose='{purpose}' AND recipient='{inbox}'"
            ),
        )
    };
    // Registered first, so the owner's mail is always the newest.
    let other = token(
        &call(
            &app,
            register("inbox_other", "other.inbox@example.com"),
            None,
            StatusCode::OK,
        )
        .await,
    );
    let owner = token(&call(&app, register("inbox_owner", inbox), None, StatusCode::OK).await);
    let first = code(&db, "verify");
    // A resend within a minute is refused and keeps the first link working.
    let refused = call(
        &app,
        resend.clone(),
        Some(&owner),
        StatusCode::TOO_MANY_REQUESTS,
    )
    .await;
    assert_eq!(refused["message"], just_sent);
    assert_eq!(code(&db, "verify"), first);
    assert_eq!(queued("verify"), 1);
    // After the minute, a resend withdraws the unsent earlier mail and its link.
    sql(
        &db,
        "UPDATE mail_recipient_limits SET last_sent_at=now()-interval '61 seconds'",
    );
    call(&app, resend.clone(), Some(&owner), StatusCode::OK).await;
    assert_eq!(queued("verify"), 1);
    let second = code(&db, "verify");
    assert_ne!(second, first);
    call(
        &app,
        json!({"action":"verify_email","code":first}),
        None,
        StatusCode::UNAUTHORIZED,
    )
    .await;

    // The budget belongs to the inbox, not to the account or requester: another
    // account cannot mail an alias of the same Gmail inbox either.
    call(
        &app,
        json!({"action":"reauthenticate","password":password}),
        Some(&other),
        StatusCode::OK,
    )
    .await;
    for alias in [
        "InboxOwner+promo@gmail.com",
        "i.n.b.o.x.owner@googlemail.com",
    ] {
        let change = json!({"action":"change_email","email":alias});
        let refused = call(&app, change, Some(&other), StatusCode::TOO_MANY_REQUESTS).await;
        assert_eq!(refused["message"], just_sent);
    }
    // A refused change rolls back entirely.
    let current = call(
        &app,
        json!({"action":"current"}),
        Some(&other),
        StatusCode::OK,
    )
    .await;
    assert_eq!(current["account"]["email"], "other.inbox@example.com");

    // Five an hour: after the fifth, mail waits for the hour to pass.
    sql(
        &db,
        "UPDATE mail_recipient_limits SET sent=5, last_sent_at=now()-interval '61 seconds'",
    );
    let refused = call(
        &app,
        resend.clone(),
        Some(&owner),
        StatusCode::TOO_MANY_REQUESTS,
    )
    .await;
    assert_eq!(
        refused["message"],
        "Too many emails were sent to this address. Try again later"
    );
    assert_eq!(code(&db, "verify"), second);
    sql(
        &db,
        "UPDATE mail_recipient_limits SET window_start=now()-interval '61 minutes'",
    );
    call(&app, resend, Some(&owner), StatusCode::OK).await;
    let verify = json!({"action":"verify_email","code":code(&db, "verify")});
    call(&app, verify, None, StatusCode::OK).await;

    // Password reset: inside the cooldown nothing is sent and the victim's code is
    // not replaced, and the answer matches the one for an address without an account.
    sql(&db, COOLDOWN);
    let forgot = json!({"action":"forgot_password","email":inbox});
    let sent = call(&app, forgot.clone(), None, StatusCode::OK).await;
    let reset = code(&db, "reset");
    let throttled = call(&app, forgot, None, StatusCode::OK).await;
    let absent = json!({"action":"forgot_password","email":"nobody@example.com"});
    let absent = call(&app, absent, None, StatusCode::OK).await;
    assert_eq!(sent, throttled);
    assert_eq!(throttled, absent);
    assert_eq!(queued("reset"), 1);
    assert_eq!(code(&db, "reset"), reset);
    let reset = json!({"action":"reset_password","code":reset,"password":"another long password"});
    call(&app, reset, None, StatusCode::OK).await;
    // Only hashes of the addresses are kept.
    assert_eq!(
        count(
            &db,
            "SELECT count(*) AS count FROM mail_recipient_limits WHERE recipient_hash LIKE '%@%'"
        ),
        0
    );
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; CI runs with --include-ignored"]
async fn password_reset_cancels_a_pending_email_change() {
    let _fixture = FIXTURES.acquire().await.unwrap();
    let db = database();
    let app = api::router(Some(db.pool.clone()), vec![]);
    let password = "a long test password";
    let session = token(&call(&app, json!({"action":"register","username":"reset_change","email":"reset.change@example.com","password":password,"device":"test"}), None, StatusCode::OK).await);
    let verify = json!({"action":"verify_email","code":code(&db, "verify")});
    call(&app, verify, None, StatusCode::OK).await;
    // Someone holding a session starts a change to an address they control.
    call(
        &app,
        json!({"action":"reauthenticate","password":password}),
        Some(&session),
        StatusCode::OK,
    )
    .await;
    let change = json!({"action":"change_email","email":"pending.change@example.com"});
    call(&app, change, Some(&session), StatusCode::OK).await;
    let link = email_change_link(&db);
    // The owner recovers the account through the verified address.
    sql(&db, COOLDOWN);
    let forgot = json!({"action":"forgot_password","email":"reset.change@example.com"});
    call(&app, forgot, None, StatusCode::OK).await;
    let reset = json!({"action":"reset_password","code":code(&db, "reset"),"password":"recovered password"});
    call(&app, reset, None, StatusCode::OK).await;
    // The change started before the reset can no longer be confirmed or sent.
    assert_eq!(open_link(&app, &link).await.0, StatusCode::BAD_REQUEST);
    let token_value = link.split_once("token=").unwrap().1;
    assert_eq!(
        submit_verification(&app, token_value).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        count(
            &db,
            "SELECT count(*) AS count FROM mail_outbox WHERE recipient='pending.change@example.com'"
        ),
        0
    );
    let session = token(&call(&app, json!({"action":"login","login":"reset.change@example.com","password":"recovered password","device":"test"}), None, StatusCode::OK).await);
    let current = call(
        &app,
        json!({"action":"current"}),
        Some(&session),
        StatusCode::OK,
    )
    .await;
    assert_eq!(current["account"]["email"], "reset.change@example.com");
    assert!(current["account"].get("pending_email").is_none());
}
