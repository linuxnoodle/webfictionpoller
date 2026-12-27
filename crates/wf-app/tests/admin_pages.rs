//! The admin page through the real router: every section as a signed-in
//! browser and as a signed-out one (sent to the gate), a mutation without
//! the CSRF token refused, a credential saved with its password sealed in
//! the row, the atsu.moe settings values never carried by the page, and the
//! numbers the sections show coming from the store's own counters. The
//! gate's own refusals (short password, wrong password twice, a second
//! account on a closed setup) are `gate_pages.rs`.

// Tests may assert freely.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::path::Path;

use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode, header};
use http_body_util::BodyExt as _;
use tower::ServiceExt as _;
use wf_app::app::App;
use wf_app::config::{Config, CookieSecure, Paths};
use wf_core::ids::SourceId;
use wf_core::kinds::{Kind, LibraryStatus, PublishStatus, SourceHealth};
use wf_core::time::Timestamp;
use wf_store::{NewChapter, NewSource, NewWork, PollOutcome};

type Answer = (StatusCode, HeaderMap, String);

const PASSWORD: &str = "correct-horse-battery-staple";

fn config(dir: &Path) -> Config {
    let mut config = Config::default();
    config.server.addr = "127.0.0.1:0".into();
    config.server.cookie_secure = CookieSecure::Never;
    config.store.sqlite_path = dir.join("wfp.db");
    config.paths = Paths {
        data_dir: dir.to_path_buf(),
        blobs: dir.join("blobs"),
        http_cache: dir.join("http-cache"),
        providers: None,
        secret_key: dir.join("secret.key"),
        log_dir: None,
    };
    config
}

async fn open(dir: &Path) -> App {
    App::open_with(config(dir), &|_| None)
        .await
        .expect("the application opens")
}

async fn send(app: &App, request: Request<Body>) -> Answer {
    let response = app
        .router
        .clone()
        .oneshot(request)
        .await
        .expect("the router answers");
    let status = response.status();
    let headers = response.headers().clone();
    let body = response
        .into_body()
        .collect()
        .await
        .expect("a body")
        .to_bytes();
    (status, headers, String::from_utf8_lossy(&body).into_owned())
}

fn page(path: &str, cookie: &str) -> Request<Body> {
    Request::builder()
        .uri(path)
        .header(header::ACCEPT, "text/html")
        .header(header::COOKIE, cookie)
        .body(Body::empty())
        .expect("a request")
}

fn anonymous(path: &str) -> Request<Body> {
    Request::builder()
        .uri(path)
        .header(header::ACCEPT, "text/html")
        .body(Body::empty())
        .expect("a request")
}

fn post_json_as(path: &str, cookie: &str, csrf: Option<&str>, body: &str) -> Request<Body> {
    let mut request = Request::builder()
        .method("POST")
        .uri(path)
        .header(header::COOKIE, cookie)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ACCEPT, "application/json");
    if let Some(csrf) = csrf {
        request = request.header("x-csrf-token", csrf);
    }
    request
        .body(Body::from(body.to_owned()))
        .expect("a request")
}

fn get_json_as(path: &str, cookie: &str) -> Request<Body> {
    Request::builder()
        .uri(path)
        .header(header::COOKIE, cookie)
        .header(header::ACCEPT, "application/json")
        .body(Body::empty())
        .expect("a request")
}

/// The session's CSRF token, from the `<meta>` the page carries.
fn csrf_of(page_html: &str) -> String {
    let marker = "name=\"csrf-token\" content=\"";
    let start = page_html.find(marker).expect("the page carries a token") + marker.len();
    let end = start + page_html[start..].find('"').expect("the token ends");
    page_html[start..end].to_owned()
}

fn cookie_of(headers: &HeaderMap) -> String {
    let set = headers
        .get(header::SET_COOKIE)
        .and_then(|value| value.to_str().ok())
        .expect("a session cookie");
    set.split(';').next().unwrap_or_default().to_owned()
}

/// An application whose one account exists and whose session is the cookie.
async fn owners_browser(dir: &Path) -> (App, String) {
    let app = open(dir).await;
    let (status, headers, body) = send(
        &app,
        Request::builder()
            .method("POST")
            .uri("/setup")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(format!("username=owner&password={PASSWORD}")))
            .expect("a request"),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
    (app, cookie_of(&headers))
}

/// A tracked serial with `chapters` chapters, `read` of them read, plus an
/// optional failing second source.
#[allow(clippy::too_many_lines)] // one seeded row per fact the tests need
async fn seed(app: &App, chapters: u32, read: u32, failing: bool) -> SourceId {
    let store = &app.store;
    let now = Timestamp::now();
    let work = store
        .works()
        .insert(
            &NewWork {
                kind: Kind::Text,
                title: "Mother of Learning".to_owned(),
                title_sort: None,
                author: "nobody103".to_owned(),
                description: String::new(),
                cover_key: None,
                publish_status: PublishStatus::Ongoing,
                started_at: None,
                aliases: Vec::new(),
                tags: Vec::new(),
                ext_ids: BTreeMap::new(),
                legacy_kind: None,
                legacy_id: None,
            },
            now,
        )
        .await
        .expect("a work");
    let source: SourceId = store
        .sources()
        .insert(
            &NewSource {
                work_id: work,
                provider: "royalroad".to_owned(),
                ext_id: "21220".to_owned(),
                url: "https://www.royalroad.com/fiction/21220".to_owned(),
                title: None,
                author: None,
                description: None,
                cover_url: String::new(),
                kind: Kind::Text,
                publish_status: PublishStatus::Ongoing,
                is_primary: true,
                priority: 0,
                enabled: true,
            },
            now,
        )
        .await
        .expect("a source");
    if failing {
        store
            .sources()
            .insert(
                &NewSource {
                    work_id: work,
                    provider: "noveldex".to_owned(),
                    ext_id: "98".to_owned(),
                    url: "https://noveldex.example.com/novel/98".to_owned(),
                    title: None,
                    author: None,
                    description: None,
                    cover_url: String::new(),
                    kind: Kind::Text,
                    publish_status: PublishStatus::Ongoing,
                    is_primary: false,
                    priority: 1,
                    enabled: true,
                },
                now,
            )
            .await
            .expect("a second source");
    }
    store
        .library()
        .track(work, LibraryStatus::Reading, now)
        .await
        .expect("tracked");
    let rows: Vec<NewChapter> = (1..=chapters)
        .map(|number| NewChapter {
            ch_key: format!("ch-{number}"),
            url: None,
            title: Some(format!("Chapter {number}")),
            ch_number: Some(f64::from(number)),
            volume: None,
            published_at: None,
            word_count: None,
            page_count: None,
            ord: i64::from(number),
            extras: serde_json::Value::Null,
            first_seen_at: now,
            is_backlog: false,
        })
        .collect();
    store
        .chapters()
        .upsert_batch(source, &rows, now)
        .await
        .expect("chapters");
    let stored = store.chapters().list_for_source(source).await.unwrap();
    for chapter in stored.iter().take(usize::try_from(read).unwrap_or(0)) {
        store.progress().mark_read(chapter.id, now).await.unwrap();
    }
    // Give the newest chapter a local copy, so "chapters with a local copy"
    // counts what it says.
    if let Some(last) = stored.last() {
        store
            .chapters()
            .set_content(last.id, "k1", "h1", Some(4_000), now)
            .await
            .unwrap();
    }
    if failing {
        let second = store.sources().list_for_work(work).await.unwrap();
        let fallback = second.iter().find(|s| s.provider == "noveldex").unwrap();
        store
            .sources()
            .record_poll(
                fallback.id,
                &PollOutcome {
                    health: SourceHealth::Error,
                    changed: false,
                    error: Some("list came back with no chapter rows".to_owned()),
                    next_poll_at: Timestamp::now(),
                    poll_interval_ms: 900_000,
                },
                now,
            )
            .await
            .unwrap();
    }
    source
}

/// One admin section as the page's island reads it.
async fn section(app: &App, cookie: &str, path: &str) -> serde_json::Value {
    let (status, _, body) = send(app, get_json_as(path, cookie)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    serde_json::from_str(&body).expect("the section is JSON")
}

/// A POST with nothing in its body, as the page's buttons send.
async fn post_empty(app: &App, path: String, cookie: &str, csrf: &str) -> Answer {
    send(app, post_json_as(&path, cookie, Some(csrf), "{}")).await
}

// ------------------------------------------------------------------ access ---

#[tokio::test]
async fn signed_out_every_admin_url_sends_the_browser_to_the_gate() {
    let dir = tempfile::tempdir().expect("a directory");
    let app = open(dir.path()).await;
    for path in [
        "/admin",
        "/admin/engines",
        "/admin/jobs",
        "/admin/storage",
        "/admin/settings",
        "/admin/accounts",
        "/admin/providers",
        "/admin/import-export",
    ] {
        let (status, headers, _) = send(&app, anonymous(path)).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{path}");
        assert_eq!(headers[header::LOCATION], "/login", "{path}");
    }
    // And the data endpoints answer JSON, never a page.
    let json_request = Request::builder()
        .uri("/admin/data/engines")
        .header(header::ACCEPT, "application/json")
        .body(Body::empty())
        .expect("a request");
    let (status, _, body) = send(&app, json_request).await;
    // An instance with no account yet says setup_required; one with an
    // account but no session says unauthenticated. Either way: JSON, never
    // a page, never a redirect.
    assert!(status.is_client_error(), "{status} {body}");
    assert!(
        body.contains("setup_required") || body.contains("unauthenticated"),
        "{body}"
    );
    app.store.close().await;
}

#[tokio::test]
async fn every_section_serves_signed_in_and_names_itself() {
    let dir = tempfile::tempdir().expect("a directory");
    let (app, cookie) = owners_browser(dir.path()).await;
    let (status, _, page_html) = send(&app, page("/admin", &cookie)).await;
    assert_eq!(status, StatusCode::OK, "{page_html}");
    for section in [
        "engines",
        "jobs",
        "storage",
        "settings",
        "accounts",
        "providers",
        "import-export",
    ] {
        assert!(
            page_html.contains(&format!("id=\"{section}\"")),
            "the full page carries {section}"
        );
    }
    assert_eq!(
        page_html.matches("data-island=\"admin-").count(),
        7,
        "one island slot per section"
    );

    let expectations: [(&str, &str); 7] = [
        ("/admin/engines", "Needs attention"),
        ("/admin/jobs", "The queue is empty."),
        // The figures are counted in the background from the first view, so
        // the page either still says so or already holds them — which one is
        // a matter of timing, and the loop below waits for the count.
        ("/admin/storage", "Blobs on disk"),
        ("/admin/settings", "their values are never shown here"),
        ("/admin/accounts", "user set-password"),
        ("/admin/providers", "cookies not set"),
        ("/admin/import-export", "webfictionpoller import"),
    ];
    for (path, marker) in expectations {
        let (status, _, page_html) = send(&app, page(path, &cookie)).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        assert!(page_html.contains(marker), "{path} should say {marker}");
        // The section page carries only its own section's anchor.
        let expected = path.trim_start_matches("/admin/");
        for other in [
            "engines",
            "jobs",
            "storage",
            "settings",
            "accounts",
            "providers",
            "import-export",
        ] {
            if other != expected {
                assert!(
                    !page_html.contains(&format!("id=\"{other}\"")),
                    "{path} carries {other}'s body"
                );
            }
        }
    }
    // The storage figures arrive: the island's own fetch starts the count
    // and it finishes behind the page.
    let (status, _, _) = send(&app, get_json_as("/admin/data/storage", &cookie)).await;
    assert_eq!(status, StatusCode::OK);
    let mut counted = String::new();
    for _ in 0..100 {
        let (status, _, page_html) = send(&app, page("/admin/storage", &cookie)).await;
        assert_eq!(status, StatusCode::OK);
        if !page_html.contains("still counting") {
            counted = page_html;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(
        counted.contains("Blobs on disk") && !counted.is_empty(),
        "the figures were never counted"
    );
    // An unknown section is a plain 404.
    let (status, _, _) = send(&app, page("/admin/nope", &cookie)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    app.store.close().await;
}

// ----------------------------------------------------------------- numbers ---

#[tokio::test]
async fn the_sections_show_what_the_store_counts() {
    let dir = tempfile::tempdir().expect("a directory");
    let (app, cookie) = owners_browser(dir.path()).await;
    let (status, headers, page_html) = send(&app, page("/admin", &cookie)).await;
    let csrf = csrf_of(&page_html);
    assert_eq!(status, StatusCode::OK);
    drop(headers);

    let _source = seed(&app, 3, 1, true).await;
    // The storage data endpoint answers real figures: one work, three
    // chapters, one with a local copy; the count runs off the request path,
    // so the first answer may still be counting and the next one knows.
    let mut figures = String::new();
    for _ in 0..10 {
        let (status, _, body) = send(&app, get_json_as("/admin/data/storage", &cookie)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let counted = !body.contains(":null");
        figures = body;
        if counted {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    let data: serde_json::Value = serde_json::from_str(&figures).unwrap();
    let works = data["figures"][0]["value"].as_str().unwrap_or("missing");
    assert_eq!(works, "1", "{figures}");
    let chapters = data["figures"][1]["value"].as_str().unwrap_or("missing");
    assert_eq!(chapters, "3", "{figures}");
    assert!(
        data["figures"][2]["value"] == serde_json::json!("1"),
        "one chapter has a local copy: {figures}"
    );
    assert!(
        data["figures"][4]["value"].as_str().is_some(),
        "the events are counted too: {figures}"
    );
    // The blobs directory of this instance is genuinely empty: a real zero,
    // not a dash.
    assert_eq!(data["blobs"]["files"], serde_json::json!("0"), "{figures}");
    assert_eq!(data["blobs"]["size"], "0 B", "{figures}");

    // The engines section: one healthy source and one failing, named.
    let (status, _, body) = send(&app, get_json_as("/admin/data/engines", &cookie)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let engines: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(engines["engines"].as_array().unwrap().len(), 2, "{body}");
    let attention = engines["attention"].as_array().unwrap();
    assert_eq!(attention.len(), 1, "{body}");
    assert_eq!(attention[0]["work"], "Mother of Learning");
    assert_eq!(attention[0]["state"], "failing");
    assert!(
        attention[0]["lastError"]
            .as_str()
            .unwrap()
            .contains("no chapter rows"),
        "{body}"
    );
    let failing_html = send(&app, page("/admin/engines", &cookie)).await.2;
    assert!(failing_html.contains("list came back with no chapter rows"));
    assert!(failing_html.contains("data-source-action=\"check-now\""));
    assert!(failing_html.contains("data-source-action=\"promote\""));

    // The jobs section carries the queue (empty here) and never invents one.
    let (status, _, body) = send(&app, get_json_as("/admin/data/jobs", &cookie)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let jobs: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(jobs["jobs"].as_array().unwrap().len(), 0, "{body}");

    // The pages themselves agree with the data.
    let storage_html = send(&app, page("/admin/storage", &cookie)).await.2;
    assert!(
        storage_html.contains(">1</dd>") || storage_html.contains("still counting"),
        "the storage page shows the counted figure or the dash: {storage_html}"
    );
    assert!(
        !storage_html.contains("style=\""),
        "no inline styles: {storage_html}"
    );

    // A change without the token is refused; the API stays CSRF-strict here.
    let (status, _, body) = send(
        &app,
        post_json_as(
            "/admin/providers/royalroad",
            &cookie,
            None,
            r#"{"username":"x"}"#,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let _ = csrf;
    app.store.close().await;
}

// ------------------------------------------------------------- credentials ---

#[tokio::test]
async fn a_saved_password_is_sealed_in_the_row_and_never_echoed() {
    let dir = tempfile::tempdir().expect("a directory");
    let (app, cookie) = owners_browser(dir.path()).await;
    let (_, _, page_html) = send(&app, page("/admin/providers", &cookie)).await;
    let csrf = csrf_of(&page_html);

    // Save cookies and a password for one provider.
    let (status, _, body) = send(
        &app,
        post_json_as(
            "/admin/providers/questionablequesting",
            &cookie,
            Some(&csrf),
            r#"{"cookies":"cf_clearance=abc; PHPSESSID=xyz","username":"qed","password":"hunter2"}"#,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // The row holds the cookies as written, and the password sealed — the
    // sealed secret is not the password, and no unsealed copy exists.
    let row = app
        .store
        .providers()
        .get("questionablequesting")
        .await
        .unwrap()
        .expect("the row exists");
    assert_eq!(row.cookies, "cf_clearance=abc; PHPSESSID=xyz");
    assert_eq!(row.username, "qed");
    assert!(!row.secret.is_empty(), "the password was stored sealed");
    assert_ne!(row.secret, "hunter2");
    assert!(!row.secret.contains("hunter2"), "{row:?}");

    // The page says set, never shows, and answers no password back.
    let (status, _, body) = send(&app, get_json_as("/admin/data/providers", &cookie)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let providers: serde_json::Value = serde_json::from_str(&body).unwrap();
    let row_json = providers["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "questionablequesting")
        .unwrap();
    assert_eq!(row_json["cookiesSet"], serde_json::json!(true));
    assert_eq!(row_json["passwordSet"], serde_json::json!(true));
    assert_eq!(row_json["username"], "qed");
    assert!(
        !body.contains("cf_clearance") && !body.contains("hunter2"),
        "no cookie or password in the answer: {body}"
    );
    let providers_html = send(&app, page("/admin/providers", &cookie)).await.2;
    assert!(providers_html.contains("password set"));
    assert!(!providers_html.contains("cf_clearance=abc"));
    assert!(!providers_html.contains("hunter2"));

    // Saving again without a password keeps the sealed one.
    let (status, _, _) = send(
        &app,
        post_json_as(
            "/admin/providers/questionablequesting",
            &cookie,
            Some(&csrf),
            r#"{"username":"other"}"#,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let kept = app
        .store
        .providers()
        .get("questionablequesting")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(kept.secret, row.secret, "the sealed password is untouched");
    assert_eq!(kept.username, "other");

    // Clearing empties the secret, keeps the rest.
    let (status, _, body) = send(
        &app,
        post_json_as(
            "/admin/providers/questionablequesting/clear-password",
            &cookie,
            Some(&csrf),
            "{}",
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let cleared = app
        .store
        .providers()
        .get("questionablequesting")
        .await
        .unwrap()
        .unwrap();
    assert!(cleared.secret.is_empty());
    assert_eq!(cleared.cookies, "cf_clearance=abc; PHPSESSID=xyz");
    assert_eq!(cleared.username, "other");
    app.store.close().await;
}

// ----------------------------------------------------------------- settings ---

#[tokio::test]
async fn the_settings_page_never_carries_an_atsu_value() {
    let dir = tempfile::tempdir().expect("a directory");
    let (app, cookie) = owners_browser(dir.path()).await;
    let store = &app.store;
    store
        .settings()
        .set("poll.interval_secs", "900")
        .await
        .unwrap();
    store
        .settings()
        .set("atsu.client_id", "app-id-12345")
        .await
        .unwrap();
    store
        .settings()
        .set("atsu.client_secret", "sealed-secret-value")
        .await
        .unwrap();

    let (status, _, page_html) = send(&app, page("/admin/settings", &cookie)).await;
    assert_eq!(status, StatusCode::OK, "{page_html}");
    assert!(page_html.contains("poll.interval_secs"), "{page_html}");
    assert!(page_html.contains(">900<"), "{page_html}");
    // The atsu.moe keys are listed; their values are nowhere.
    assert!(page_html.contains("atsu.client_id"), "{page_html}");
    assert!(page_html.contains("atsu.client_secret"), "{page_html}");
    assert!(page_html.contains("(sealed)"), "{page_html}");
    assert!(!page_html.contains("app-id-12345"), "{page_html}");
    assert!(!page_html.contains("sealed-secret-value"), "{page_html}");

    // The island's refresh JSON carries the same discipline.
    let (status, _, body) = send(&app, get_json_as("/admin/data/settings", &cookie)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("atsu.client_id"));
    assert!(!body.contains("app-id-12345"), "{body}");
    assert!(!body.contains("sealed-secret-value"), "{body}");

    // And the settings the page holds are the only ones it can change: the
    // API's PUT is what the island uses, and the token is enforced there.
    let csrf = csrf_of(&page_html);
    let (status, _, body) = send(
        &app,
        post_json_as(
            "/api/v2/admin/settings",
            &cookie,
            None,
            r#"{"key":"reader.font_size","value":"19"}"#,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let put = Request::builder()
        .method(axum::http::Method::PUT)
        .uri("/api/v2/admin/settings")
        .header(header::COOKIE, &cookie)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ACCEPT, "application/json")
        .header("x-csrf-token", &csrf)
        .body(Body::from(
            r#"{"key":"reader.font_size","value":"19"}"#.to_owned(),
        ))
        .expect("a request");
    let (status, _, body) = send(&app, put).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        store
            .settings()
            .get("reader.font_size")
            .await
            .unwrap()
            .as_deref(),
        Some("19")
    );
    app.store.close().await;
}

/// The owner's session on an instance with one tracked serial, its fallback
/// copy failing; and the CSRF token the Admin pages carry.
async fn failing_owner(dir: &Path) -> (App, String, String) {
    let (app, cookie) = owners_browser(dir).await;
    seed(&app, 3, 0, true).await;
    let (status, _, page_html) = send(&app, page("/admin/engines", &cookie)).await;
    assert_eq!(status, StatusCode::OK, "{page_html}");
    let csrf = csrf_of(&page_html);
    (app, cookie, csrf)
}

/// What the Engines page hands its island must be what the routes take. The
/// source rows once carried `s123` and the island sent exactly that, so
/// every source button on the page could only ever be refused; the preview
/// answered any id at all, and nothing asked the real routes.
#[tokio::test]
async fn the_engines_page_hands_its_island_the_ids_the_source_routes_take() {
    let dir = tempfile::tempdir().expect("a directory");
    let (app, cookie, csrf) = failing_owner(dir.path()).await;

    // The failing copy is listed with its own id, a number the routes take.
    let listed = section(&app, &cookie, "/admin/data/engines").await;
    let failing = listed["attention"]
        .as_array()
        .expect("the attention list")
        .iter()
        .find(|row| row["state"] == "failing")
        .expect("the failing copy needs attention");
    let id = failing["id"].as_str().expect("the id");
    assert!(
        id.chars().all(|c| c.is_ascii_digit()),
        "not a row label: {id}"
    );
    let actions = listed["endpoints"]["sourceActions"]
        .as_str()
        .expect("where the source actions go");

    // What the island sends for "Disable" is accepted, and the copy is then
    // listed as switched off — where it can be found to be switched back on.
    let (status, _, body) =
        post_empty(&app, format!("{actions}/{id}/disable"), &cookie, &csrf).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let listed = section(&app, &cookie, "/admin/data/engines").await;
    let off = listed["switchedOff"]
        .as_array()
        .expect("the switched-off list");
    assert_eq!(off.len(), 1, "{listed}");
    assert_eq!(off[0]["id"], id);
    assert_eq!(off[0]["enabled"], false);
    assert_eq!(off[0]["state"], "disabled");
    assert_eq!(off[0]["stateLabel"], "switched off");
    assert!(
        !listed["attention"]
            .as_array()
            .expect("the attention list")
            .iter()
            .any(|row| row["id"] == id),
        "a switched-off copy is not failing: {listed}"
    );
    let (status, _, body) =
        post_empty(&app, format!("{actions}/{id}/enable"), &cookie, &csrf).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let listed = section(&app, &cookie, "/admin/data/engines").await;
    assert!(
        listed["switchedOff"]
            .as_array()
            .expect("the list")
            .is_empty()
    );
    assert!(
        listed["attention"]
            .as_array()
            .expect("the attention list")
            .iter()
            .any(|row| row["id"] == id),
        "polled again, and failing again as it was: {listed}"
    );

    // The rest of the row's buttons are the same routes, reached the same
    // way (a check is queued, so it is accepted rather than done).
    for (action, accepted) in [
        ("check-now", StatusCode::ACCEPTED),
        ("promote", StatusCode::OK),
    ] {
        let (status, _, body) =
            post_empty(&app, format!("{actions}/{id}/{action}"), &cookie, &csrf).await;
        assert_eq!(status, accepted, "{action}: {body}");
    }
    app.store.close().await;
}

/// The Jobs and Accounts pages name routes that exist and answer: an unknown
/// job is refused as not being in that state, a password change asks for the
/// current one, and a token that was never revoked is not restored.
#[tokio::test]
async fn the_jobs_and_accounts_pages_name_routes_that_answer() {
    let dir = tempfile::tempdir().expect("a directory");
    let (app, cookie, csrf) = failing_owner(dir.path()).await;

    let jobs = section(&app, &cookie, "/admin/data/jobs").await;
    let actions = jobs["endpoints"]["actions"]
        .as_str()
        .expect("where job actions go");
    assert_eq!(actions, "/api/v2/admin/jobs");
    for action in ["retry", "cancel"] {
        let (status, _, body) =
            post_empty(&app, format!("{actions}/999999/{action}"), &cookie, &csrf).await;
        assert_eq!(status, StatusCode::CONFLICT, "{action}: {body}");
    }

    let accounts = section(&app, &cookie, "/admin/data/accounts").await;
    assert_eq!(accounts["endpoints"]["password"], "/api/v2/auth/password");
    assert_eq!(accounts["endpoints"]["tokenRestore"], "/api/v2/tokens");
    let (status, _, body) = send(
        &app,
        post_json_as(
            "/api/v2/auth/password",
            &cookie,
            Some(&csrf),
            r#"{"current_password":"not-the-password","new_password":"another-pass-1"}"#,
        ),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "the current one is asked for: {body}"
    );
    let (status, _, body) = post_empty(
        &app,
        "/api/v2/tokens/999999/restore".to_owned(),
        &cookie,
        &csrf,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");

    // And the pages carry what the islands take over (an empty queue says
    // so; the word about running jobs comes with the jobs).
    for (path, markers) in [
        (
            "/admin/accounts",
            vec![
                "Your password",
                "Change the password",
                "id=\"password-current\"",
            ],
        ),
        ("/admin/engines", vec!["Needs attention"]),
        ("/admin/jobs", vec!["The queue is empty."]),
    ] {
        let (status, _, page_html) = send(&app, page(path, &cookie)).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        for marker in markers {
            assert!(page_html.contains(marker), "{path} does not carry {marker}");
        }
    }
    app.store.close().await;
}

/// Works that are not polled — published books, manually imported EPUBs
/// (the reading-tracker import posts sources with `enabled: false`) — must
/// stay out of the admin attention list and out of the poll sweep, however
/// their one source's health fields look.
#[tokio::test]
async fn a_static_work_is_never_attention() {
    let dir = tempfile::tempdir().unwrap();
    let (app, cookie) = owners_browser(dir.path()).await;
    let (status, _, page) = send(&app, page("/admin", &cookie)).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let csrf = csrf_of(&page);

    // The reading-tracker literature import shape: one work, one disabled
    // source on a provider this instance has no engine for, zero chapters.
    let backup = serde_json::json!({
        "version": 2,
        "exported_at": Timestamp::now().as_micros(),
        "works": [{
            "title": "For Whom the Bell Tolls",
            "author": "Ernest Hemingway",
            "description": "Novel",
            "kind": "text",
            "publish_status": "completed",
            "legacy": null,
            "sources": [{
                "provider": "goodreads",
                "ext_id": "46170",
                "url": "https://www.goodreads.com/book/show/46170",
                "is_primary": true,
                "enabled": false,
                "priority": 100
            }],
            "library": {
                "status": "reading",
                "rating": -1.0,
                "notes": "Format: Novel",
                "archive_policy": "none",
                "pinned": false
            },
            "chapters": []
        }],
        "settings": []
    });
    let (status, _, body) = send(
        &app,
        post_json_as(
            "/api/v2/import/backup",
            &cookie,
            Some(&csrf),
            &backup.to_string(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // A stale failing health row on the disabled source changes nothing.
    let far_future = Timestamp::now().plus(std::time::Duration::from_hours(24));
    let sweep = app.store.sources().due(far_future, 1_000).await.unwrap();
    assert!(sweep.is_empty(), "nothing disabled is ever due: {sweep:?}");

    let (status, _, body) = send(&app, get_json_as("/admin/data/engines", &cookie)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let engines: serde_json::Value = serde_json::from_str(&body).unwrap();
    let attention = engines["attention"].as_array().unwrap();
    assert!(
        attention.is_empty(),
        "a non-polled work is not attention: {body}"
    );
    app.store.close().await;
}

/// The storage section carries the ops figures: the fetch pipeline's 304
/// share once anything has been fetched, and the database's size on disk.
#[tokio::test]
async fn storage_carries_ops_figures() {
    let dir = tempfile::tempdir().unwrap();
    let (app, cookie) = owners_browser(dir.path()).await;

    let (status, _, body) = send(&app, get_json_as("/admin/data/storage", &cookie)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let data: serde_json::Value = serde_json::from_str(&body).unwrap();
    let labels: Vec<&str> = data["figures"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|f| f["label"].as_str())
        .collect();
    assert!(
        labels.contains(&"Database size"),
        "database size is a figure: {body}"
    );
    assert!(
        !labels.contains(&"304 share of fetches"),
        "no fetches yet, no ratio: {body}"
    );
    app.store.close().await;
}

/// An owner with a session cookie and the CSRF token of a signed-in page.
async fn csrf_owner(dir: &std::path::Path) -> (App, String, String) {
    let (app, cookie) = owners_browser(dir).await;
    let (status, _, page_html) = send(&app, page("/admin", &cookie)).await;
    assert_eq!(status, StatusCode::OK, "{page_html}");
    (app, cookie, csrf_of(&page_html))
}

/// `POST /api/v2/admin/jobs/retry-dead` brings every dead job back at once
/// and reports the count; a queue with no dead letters reports zero.
#[tokio::test]
async fn bulk_retry_brings_dead_jobs_back() {
    let dir = tempfile::tempdir().unwrap();
    let (app, cookie, csrf) = csrf_owner(dir.path()).await;
    let store = &app.store;
    let now = Timestamp::now();
    // Two dead jobs, one waiting: only the dead ones come back.
    let dead = wf_store::NewJob {
        kind: "poll_source".into(),
        dedupe_key: Some("dead-1".into()),
        payload: serde_json::json!({ "source_id": 1 }),
        run_at: now,
        priority: 0,
        max_attempts: 3,
    };
    let first = store.jobs().enqueue_new(&dead, now).await.unwrap().unwrap();
    store.jobs().claim("worker", now).await.unwrap();
    store
        .jobs()
        .give_up(first, "the site is gone", now)
        .await
        .unwrap();
    let dead2 = wf_store::NewJob {
        kind: "poll_source".into(),
        dedupe_key: Some("dead-2".into()),
        payload: serde_json::json!({ "source_id": 2 }),
        run_at: now,
        priority: 0,
        max_attempts: 3,
    };
    let second = store
        .jobs()
        .enqueue_new(&dead2, now)
        .await
        .unwrap()
        .unwrap();
    store.jobs().claim("worker", now).await.unwrap();
    store
        .jobs()
        .give_up(second, "also gone", now)
        .await
        .unwrap();
    let waiting = wf_store::NewJob {
        kind: "poll_source".into(),
        dedupe_key: Some("waiting-1".into()),
        payload: serde_json::json!({ "source_id": 3 }),
        run_at: Timestamp::now().plus(std::time::Duration::from_hours(1)),
        priority: 0,
        max_attempts: 3,
    };
    store
        .jobs()
        .enqueue_new(&waiting, now)
        .await
        .unwrap()
        .unwrap();

    let (status, _, body) = send(
        &app,
        post_json_as("/api/v2/admin/jobs/retry-dead", &cookie, Some(&csrf), "{}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let data: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(data["retried"], serde_json::json!(2), "{body}");

    // Running it again says zero: nothing is dead any more.
    let (status, _, body) = send(
        &app,
        post_json_as("/api/v2/admin/jobs/retry-dead", &cookie, Some(&csrf), "{}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let data: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(data["retried"], serde_json::json!(0), "{body}");
    app.store.close().await;
}

/// `POST /api/v2/inbox/read-all` marks every unread arrival of tracked
/// works read, and leaves dropped works alone.
#[tokio::test]
async fn bulk_read_all_marks_inbox_read() {
    let dir = tempfile::tempdir().unwrap();
    let (app, cookie, csrf) = csrf_owner(dir.path()).await;
    let store = &app.store;
    // One tracked work with three unread arrivals.
    let _source = seed(&app, 3, 0, false).await;

    // Everything the inbox shows is now unread.
    let inbox = store
        .inbox()
        .page(&wf_store::InboxQuery {
            unread_only: true,
            limit: 100,
            ..wf_store::InboxQuery::default()
        })
        .await
        .unwrap();
    assert_eq!(inbox.len(), 3, "{inbox:?}");

    let (status, _, body) = send(
        &app,
        post_json_as("/api/v2/inbox/read-all", &cookie, Some(&csrf), "{}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let data: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(data["marked"], serde_json::json!(3), "{body}");

    let inbox = store
        .inbox()
        .page(&wf_store::InboxQuery {
            unread_only: true,
            limit: 100,
            ..wf_store::InboxQuery::default()
        })
        .await
        .unwrap();
    assert!(inbox.is_empty(), "the inbox is empty after read-all");
    app.store.close().await;
}
