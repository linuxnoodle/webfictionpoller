//! Seeds a scratch data directory for the headless-browser smoke suite:
//! one prose work and one comic, both partly read, one chapter with a
//! stored offline copy each. Run before `webfictionpoller serve`:
//!
//! ```text
//! cargo run -p wf-app --example seed_scratch -- /tmp/wfp-e2e
//! ```

use std::path::PathBuf;

use wf_app::app::App;
use wf_app::config::{Config, CookieSecure, Paths};
use wf_content::blob::{BlobKind, BlobMeta};
use wf_core::ids::ChapterId;
use wf_core::kinds::{Kind, LibraryStatus, PublishStatus};
use wf_core::time::Timestamp;
use wf_store::PageState;
use wf_store::{NewChapter, NewPage, NewSource, NewWork};

fn config(dir: &std::path::Path) -> Config {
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

const PROSE: &str = "<p>Rain walked across the roof, patient as a creditor. \
Mara counted the gaps between the drops and found the pattern repeating: \
seven, then five, then seven again.</p>\
<p>She pulled the coat tighter and kept walking. The city did not care \
that she had been awake for two days; it only cared that she kept to the \
shadowed side of the street, and she did.</p>";

/// A PNG header imagesize can read: signature, IHDR, 64x96.
fn png() -> Vec<u8> {
    let mut bytes = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    bytes.extend_from_slice(&[0, 0, 0, 13]);
    bytes.extend_from_slice(b"IHDR");
    bytes.extend_from_slice(&64u32.to_be_bytes());
    bytes.extend_from_slice(&96u32.to_be_bytes());
    bytes.extend_from_slice(&[8, 2, 0, 0, 0, 0, 0, 0]);
    bytes
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::args().nth(1).map_or_else(
        || {
            eprintln!("usage: seed_scratch <data-dir>");
            std::process::exit(2);
        },
        PathBuf::from,
    );
    std::fs::create_dir_all(&dir)?;
    let app = App::open_with(config(&dir), &|_| None).await?;
    let now = Timestamp::now();
    seed_work(
        &app,
        now,
        ("Mother of Learning", Kind::Text, "royalroad", 5u32),
    )
    .await?;
    seed_work(&app, now, ("One Punch Man", Kind::Comic, "mangadex", 4)).await?;
    app.store.close().await;
    Ok(())
}

/// One tracked work, the first two chapters read, the owner stopped
/// midway through the third, which also carries an offline copy.
async fn seed_work(
    app: &App,
    now: Timestamp,
    (title, kind, provider, chapters): (&str, Kind, &str, u32),
) -> Result<(), Box<dyn std::error::Error>> {
    let work = app
        .store
        .works()
        .insert(
            &NewWork {
                kind,
                title: title.to_owned(),
                title_sort: None,
                author: "A. Fixture".to_owned(),
                description: "A seeded fixture for the smoke suite.".to_owned(),
                cover_key: None,
                publish_status: PublishStatus::Ongoing,
                started_at: None,
                aliases: Vec::new(),
                tags: Vec::new(),
                ext_ids: std::collections::BTreeMap::new(),
                legacy_kind: None,
                legacy_id: None,
            },
            now,
        )
        .await?;
    let source = app
        .store
        .sources()
        .insert(
            &NewSource {
                work_id: work,
                provider: provider.to_owned(),
                ext_id: "21220".to_owned(),
                url: format!("https://example.com/{title}"),
                title: None,
                author: Some("A. Fixture".to_owned()),
                description: None,
                cover_url: String::new(),
                kind,
                publish_status: PublishStatus::Ongoing,
                is_primary: true,
                priority: 0,
                enabled: true,
            },
            now,
        )
        .await?;
    app.store
        .library()
        .track(work, LibraryStatus::Reading, now)
        .await?;
    let rows: Vec<NewChapter> = (1..=chapters)
        .map(|number| NewChapter {
            ch_key: format!("ch-{title}-{number}"),
            url: Some(format!("https://example.com/{title}/{number}")),
            title: Some(format!("{title} — Part {number}")),
            ch_number: Some(f64::from(number)),
            volume: None,
            published_at: None,
            word_count: Some(1_400),
            page_count: (kind == Kind::Comic).then_some(8),
            ord: i64::from(number),
            extras: serde_json::Value::Null,
            first_seen_at: now,
            is_backlog: false,
        })
        .collect();
    app.store
        .chapters()
        .upsert_batch(source, &rows, now)
        .await?;
    let stored = app.store.chapters().list_for_source(source).await?;
    for chapter in stored.iter().take(2) {
        app.store.progress().mark_read(chapter.id, now).await?;
    }
    let mid: ChapterId = stored[2].id;
    app.store
        .progress()
        .set_position(mid, 0.42, Some("roof"), now)
        .await?;
    match kind {
        Kind::Text => store_prose(app, mid, now).await?,
        Kind::Comic => store_pages(app, mid, now).await?,
    }
    eprintln!("seeded {title}: {chapters} chapters, stopped in part 3");
    Ok(())
}

/// The prose chapter's offline copy: sanitised-looking HTML in a blob.
async fn store_prose(
    app: &App,
    mid: ChapterId,
    now: Timestamp,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut meta = BlobMeta::new();
    meta.set("chapter_id", mid.0.to_string());
    let blob = app.blobs.put(
        BlobKind::Text,
        "text/html; charset=utf-8",
        PROSE.as_bytes(),
        &meta,
    )?;
    app.store
        .chapters()
        .set_content(mid, &blob.key, "deadbeef", Some(42), now)
        .await?;
    Ok(())
}

/// Four comic pages, each a small PNG in a blob.
async fn store_pages(
    app: &App,
    mid: ChapterId,
    now: Timestamp,
) -> Result<(), Box<dyn std::error::Error>> {
    for index in 0..4i64 {
        let mut meta = BlobMeta::new();
        meta.set("page", index.to_string());
        let blob = app.blobs.put(BlobKind::Image, "image/png", &png(), &meta)?;
        app.store
            .pages()
            .upsert(&NewPage {
                chapter_id: mid,
                page_index: index,
                url: format!("https://example.com/page-{index}.png"),
                src: serde_json::Value::Null,
                blob_key: Some(blob.key),
                width: Some(64),
                height: Some(96),
                content_type: "image/png".to_owned(),
                state: PageState::Ready,
                fetched_at: Some(now),
            })
            .await?;
    }
    Ok(())
}
