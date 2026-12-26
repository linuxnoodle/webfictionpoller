//! Outbound notifications: the Matrix room that hears what arrived.
//!
//! [`run_dispatcher`] subscribes to the event bus (live events only: it
//! starts after the newest recorded sequence, so a restart does not replay
//! the past) and forwards two kinds of news to a Matrix Client-Server API
//! room — the protocol Conduit serves on `http://192.168.2.25:6167` and
//! every other homeserver speaks:
//!
//! - **New chapter arrivals**, batched over a window so a catch-up import
//!   that discovers 400 chapters is one message, not 400.
//! - **Persistent source failures** — a poll that ended with an error.
//!   Rate-limited to one message per source per quiet window, so a dead
//!   provider nags hourly, not per poll.
//!
//! Nothing here can fail the work it reports on: every send is timeouted,
//! every error logged, and the dispatcher's own panics/stops are invisible
//! to the queue. Credentials come from configuration only; no token is
//! ever hardcoded or defaulted.
//!
//! ```text
//! # webfictionpoller.toml
//! [notify]
//! enabled = true
//! matrix_url = "http://192.168.2.25:6167"
//! matrix_room = "!roomid:example.org"
//! # or through the environment, which wins:
//! #   WFP_NOTIFY__MATRIX_URL / WFP_NOTIFY__MATRIX_ROOM / WFP_NOTIFY__MATRIX_TOKEN
//! ```

use std::collections::HashMap;
use std::time::Duration;

use futures::StreamExt;
use serde_json::json;
use tokio_util::sync::CancellationToken;
use wf_core::events::{Event, EventKind};
use wf_core::time::Timestamp;
use wf_store::Store;

/// How long a batch of arrivals accumulates before one message goes out.
pub const DEFAULT_BATCH_WINDOW_SECS: u64 = 30;
/// How long a failing source stays quiet after one failure message.
pub const DEFAULT_FAILURE_QUIET_SECS: u64 = 600;
/// The timeout of one Matrix send.
const SEND_TIMEOUT: Duration = Duration::from_secs(10);

/// Where notifications go. Everything empty means off.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NotifyConfig {
    /// Whether the dispatcher runs at all.
    pub enabled: bool,
    /// The Matrix homeserver's client API root, e.g. `http://192.168.2.25:6167`.
    pub matrix_url: String,
    /// The room to post into (`!…:example.org`).
    pub matrix_room: String,
    /// An access token with the right to post into `matrix_room`.
    pub matrix_token: String,
    /// Arrival batch window in seconds; the default when zero.
    pub batch_window_secs: u64,
    /// Per-source failure quiet window in seconds; the default when zero.
    pub failure_quiet_secs: u64,
}

impl NotifyConfig {
    /// The effective values, filling the defaults in for zero.
    #[must_use]
    pub fn effective(&self) -> Self {
        Self {
            batch_window_secs: if self.batch_window_secs == 0 {
                DEFAULT_BATCH_WINDOW_SECS
            } else {
                self.batch_window_secs
            },
            failure_quiet_secs: if self.failure_quiet_secs == 0 {
                DEFAULT_FAILURE_QUIET_SECS
            } else {
                self.failure_quiet_secs
            },
            ..self.clone()
        }
    }

    /// True when the dispatcher has somewhere to send to.
    #[must_use]
    pub fn is_configured(&self) -> bool {
        self.enabled
            && !self.matrix_url.trim().is_empty()
            && !self.matrix_room.trim().is_empty()
            && !self.matrix_token.trim().is_empty()
    }
}

/// One work's unannounced arrivals.
#[derive(Debug, Clone)]
struct Arrival {
    count: u32,
    title: Option<String>,
}

/// The last failure message sent for a source.
#[derive(Debug, Clone, Copy)]
struct LastFailure {
    at: Timestamp,
}

/// Sends one text message into the configured Matrix room.
pub struct MatrixSender {
    client: reqwest::Client,
    url: String,
    room: String,
    token: String,
    txn: u64,
}

impl MatrixSender {
    /// Builds a sender; `url` is the homeserver root with no trailing slash.
    #[must_use]
    pub fn new(url: &str, room: &str, token: String) -> Self {
        // reqwest is built with `rustls-no-provider`; the process needs a
        // crypto default before any client is built.
        wf_http::transports::install_crypto_provider();
        Self {
            client: reqwest::Client::new(),
            url: url.trim_end_matches('/').to_owned(),
            room: room.to_owned(),
            token,
            txn: 0,
        }
    }

    /// Posts `body` as an `m.text` message. Fails soft: the error is
    /// returned, never panicked and never propagated by the dispatcher.
    pub async fn send(&mut self, body: &str) -> Result<(), String> {
        self.txn += 1;
        let path = format!(
            "{}/_matrix/client/v3/rooms/{}/send/m.room.message/wfp-{}-{}",
            self.url,
            urlencoded(&self.room),
            Timestamp::now().as_secs(),
            self.txn,
        );
        let response = self
            .client
            .put(path)
            .bearer_auth(&self.token)
            .json(&json!({ "msgtype": "m.text", "body": body }))
            .timeout(SEND_TIMEOUT)
            .send()
            .await
            .map_err(|err| format!("matrix send failed: {err}"))?;
        let status = response.status();
        if !status.is_success() {
            let detail = response.text().await.unwrap_or_default();
            return Err(format!("matrix send returned {status}: {detail}"));
        }
        Ok(())
    }
}

/// The two cadences the dispatcher keeps, bundled so `absorb` stays
/// within its argument budget.
#[derive(Debug, Clone, Copy)]
struct Timing {
    /// The arrival batch window.
    window: Duration,
    /// The per-source failure quiet window.
    quiet: Duration,
}

impl Timing {
    /// The values from the configuration, defaults filled in.
    fn of(config: &NotifyConfig) -> Self {
        let config = config.effective();
        Self {
            window: Duration::from_secs(config.batch_window_secs.max(1)),
            quiet: Duration::from_secs(config.failure_quiet_secs),
        }
    }
}

/// Resolves when the batch window is due; stays pending otherwise.
async fn flush_due(flush_at: Option<tokio::time::Instant>) -> Option<()> {
    tokio::time::sleep_until(flush_at?).await;
    Some(())
}

/// Percent-encodes the room id for the URL path.
fn urlencoded(value: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(char::from(byte));
            }
            _ => {
                let _ignored = write!(out, "%{byte:02X}");
            }
        }
    }
    out
}

/// Runs the dispatcher until `token` fires. Never returns an error: a
/// notification problem must not stop polling, and a stopped dispatcher
/// must not stop the server.
pub async fn run_dispatcher(
    config: NotifyConfig,
    store: Store,
    bus: crate::bus::EventBus,
    token: CancellationToken,
) {
    let config = config.effective();
    if !config.is_configured() {
        return;
    }
    let Ok(latest) = store.events().latest_seq().await else {
        tracing::warn!("the notification dispatcher could not read the event log and stopped");
        return;
    };
    let mut sender = MatrixSender::new(
        &config.matrix_url,
        &config.matrix_room,
        config.matrix_token.clone(),
    );
    let mut stream = bus.subscribe_with(latest, token.child_token());
    let timing = Timing::of(&config);
    // Armed only while arrivals are pending; the instant the batch window
    // ends, one message covers everything collected.
    let mut flush_at: Option<tokio::time::Instant> = None;
    let mut arrivals: HashMap<i64, Arrival> = HashMap::new();
    let mut failures: HashMap<i64, LastFailure> = HashMap::new();
    tracing::info!(url = %config.matrix_url, "notification dispatcher running");
    loop {
        tokio::select! {
            () = token.cancelled() => return,
            Some(event) = stream.next() => {
                absorb(event, &store, &mut arrivals, &mut flush_at, &mut failures, timing, &mut sender).await;
            }
            Some(()) = flush_due(flush_at) => {
                flush_at = None;
                announce_arrivals(&arrivals, &mut sender).await;
                arrivals.clear();
            }
        }
    }
}

/// Files one event into the dispatcher's state, sending what is due.
async fn absorb(
    event: Event,
    store: &Store,
    arrivals: &mut HashMap<i64, Arrival>,
    flush_at: &mut Option<tokio::time::Instant>,
    failures: &mut HashMap<i64, LastFailure>,
    timing: Timing,
    sender: &mut MatrixSender,
) {
    match event.kind {
        EventKind::ChaptersAdded => {
            let data: Result<wf_core::events::ChaptersAddedData, _> =
                serde_json::from_value(event.data);
            let Ok(data) = data else {
                tracing::warn!(
                    seq = event.seq,
                    "a chapters_added event had no readable payload"
                );
                return;
            };
            let key = event.work_id.map_or(0, |id| id.0);
            let entry = arrivals.entry(key).or_insert(Arrival {
                count: 0,
                title: None,
            });
            entry.count += data.count;
            if entry.title.is_none() {
                entry.title = work_title(store, event.work_id).await;
            }
            if flush_at.is_none() {
                *flush_at = Some(tokio::time::Instant::now() + timing.window);
            }
        }
        EventKind::SourcePolled => {
            // Only recorded (seq > 0) failures: a healthy poll signal that
            // merely marks "checked, nothing new" is not news.
            let error: Option<String> = serde_json::from_value(event.data)
                .ok()
                .and_then(|data: wf_core::events::SourcePolledData| data.error);
            let Some(error) = error else { return };
            let key = event.source_id.map_or(0, |id| id.0);
            let now = Timestamp::now();
            let quiet_enough = failures.get(&key).is_none_or(|last| {
                now.as_micros() - last.at.as_micros()
                    >= i64::try_from(timing.quiet.as_micros()).unwrap_or(i64::MAX)
            });
            if quiet_enough {
                failures.insert(key, LastFailure { at: now });
                let message = format!(
                    "Poll failed for {source_word}: {error}",
                    source_word = source_word(store, event.source_id).await
                );
                if let Err(err) = sender.send(&message).await {
                    tracing::warn!(error = %err, "a source-failure notification did not go out");
                }
            }
        }
        _ => {}
    }
}

/// One message for everything collected in the window; per work one line.
async fn announce_arrivals(arrivals: &HashMap<i64, Arrival>, sender: &mut MatrixSender) {
    if arrivals.is_empty() {
        return;
    }
    let mut lines = Vec::new();
    for (work_id, arrival) in arrivals {
        let title = arrival
            .title
            .clone()
            .unwrap_or_else(|| format!("work {work_id}"));
        lines.push(format!("{} new — {title}", arrival.count));
    }
    let message = lines.join("\n");
    if let Err(err) = sender.send(&message).await {
        tracing::warn!(error = %err, "an arrival notification did not go out");
    }
}

/// The work's title, as the store has it.
async fn work_title(store: &Store, work_id: Option<wf_core::ids::WorkId>) -> Option<String> {
    let work = store.works().get(work_id?).await.ok()?;
    Some(work?.title)
}

/// Names a source as "Provider · work title" when it can be read.
async fn source_word(store: &Store, source_id: Option<wf_core::ids::SourceId>) -> String {
    let Some(id) = source_id else {
        return "a source".to_owned();
    };
    let Ok(Some(source)) = store.sources().get(id).await else {
        return format!("source {id}");
    };
    let work = store
        .works()
        .get(source.work_id)
        .await
        .ok()
        .flatten()
        .map_or_else(|| format!("work {}", source.work_id.0), |work| work.title);
    format!("{} · {work}", source.provider)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::print_stdout)]
mod tests {
    use super::*;
    use serde_json::json;
    use wf_core::ids::{SourceId, WorkId};
    use wf_core::kinds::SourceHealth;

    /// A Matrix sender against a stub homeserver that records bodies.
    async fn sender_with(
        record: std::sync::Arc<tokio::sync::Mutex<Vec<String>>>,
    ) -> (MatrixSender, String) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let _server = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let record = std::sync::Arc::clone(&record);
                tokio::spawn(async move {
                    use tokio::io::{AsyncReadExt, AsyncWriteExt};
                    let mut buf = vec![0u8; 16_384];
                    let n = socket.read(&mut buf).await.unwrap_or(0);
                    let text = String::from_utf8_lossy(&buf[..n]).to_string();
                    let body = text
                        .split("\r\n\r\n")
                        .nth(1)
                        .and_then(|rest| serde_json::from_str::<serde_json::Value>(rest).ok())
                        .and_then(|v| v.get("body").and_then(|b| b.as_str()).map(str::to_owned))
                        .unwrap_or_default();
                    record.lock().await.push(body);
                    let response = "HTTP/1.1 200 OK\r\ncontent-length: 21\r\nconnection: close\r\n\r\n{\"event_id\":\"$ok1\"}";
                    let _ = socket.write_all(response.as_bytes()).await;
                    let _ = socket.shutdown().await;
                });
            }
        });
        let url = format!("http://{addr}");
        (
            MatrixSender::new(&url, "!room:example.org", "tok".to_owned()),
            url,
        )
    }

    #[tokio::test]
    async fn the_sender_posts_the_message_body() {
        let record = std::sync::Arc::new(tokio::sync::Mutex::new(Vec::new()));
        let (mut sender, _) = sender_with(std::sync::Arc::clone(&record)).await;
        sender.send("hello room").await.unwrap();
        assert_eq!(
            record.lock().await.last().map(String::as_str),
            Some("hello room")
        );
    }

    #[tokio::test]
    async fn an_unreachable_homeserver_fails_soft() {
        let mut sender = MatrixSender::new("http://127.0.0.1:1", "!r:e", "t".to_owned());
        let err = sender.send("x").await;
        assert!(err.is_err());
    }

    #[tokio::test]
    async fn empty_config_is_off() {
        assert!(!NotifyConfig::default().is_configured());
        let configured = NotifyConfig {
            enabled: true,
            matrix_url: "http://192.168.2.25:6167".into(),
            matrix_room: "!room:example.org".into(),
            matrix_token: "s3cret".into(),
            ..NotifyConfig::default()
        };
        assert!(configured.is_configured());
        assert_eq!(
            configured.effective().batch_window_secs,
            DEFAULT_BATCH_WINDOW_SECS
        );
    }

    /// A store with one work and one failing source for dispatcher tests.
    async fn store_with() -> (Store, WorkId, SourceId, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open_sqlite(dir.path().join("wfp.db")).await.unwrap();
        store.migrate().await.unwrap();
        let now = Timestamp::now();
        let work = store
            .works()
            .insert(
                &wf_store::NewWork {
                    kind: wf_core::kinds::Kind::Text,
                    title: "Worm".to_owned(),
                    title_sort: None,
                    author: String::new(),
                    description: String::new(),
                    cover_key: None,
                    publish_status: wf_core::kinds::PublishStatus::Ongoing,
                    started_at: None,
                    aliases: Vec::new(),
                    tags: Vec::new(),
                    ext_ids: std::collections::BTreeMap::new(),
                    legacy_kind: None,
                    legacy_id: None,
                },
                now,
            )
            .await
            .unwrap();
        let source = store
            .sources()
            .insert(
                &wf_store::NewSource {
                    work_id: work,
                    provider: "royalroad".to_owned(),
                    ext_id: "21220".to_owned(),
                    url: "https://example.com/worm".to_owned(),
                    title: None,
                    author: None,
                    description: None,
                    cover_url: String::new(),
                    kind: wf_core::kinds::Kind::Text,
                    publish_status: wf_core::kinds::PublishStatus::Ongoing,
                    is_primary: true,
                    priority: 0,
                    enabled: true,
                },
                now,
            )
            .await
            .unwrap();
        (store, work, source, dir)
    }

    #[tokio::test]
    async fn arrivals_accumulate_and_one_failure_goes_out_per_quiet_window() {
        let (store, work, source, _dir) = store_with().await;
        let record = std::sync::Arc::new(tokio::sync::Mutex::new(Vec::new()));
        let (mut sender, _) = sender_with(std::sync::Arc::clone(&record)).await;
        let mut arrivals = HashMap::new();
        let mut flush_at = None;
        let mut failures = HashMap::new();

        // Two ChaptersAdded events for the same work collapse into one line.
        let added = |count: u32| {
            Event::new(
                EventKind::ChaptersAdded,
                json!(wf_core::events::ChaptersAddedData {
                    count,
                    titles: vec![]
                }),
            )
            .work(work)
        };
        absorb(
            added(3),
            &store,
            &mut arrivals,
            &mut flush_at,
            &mut failures,
            timing(),
            &mut sender,
        )
        .await;
        absorb(
            added(2),
            &store,
            &mut arrivals,
            &mut flush_at,
            &mut failures,
            timing(),
            &mut sender,
        )
        .await;
        assert_eq!(arrivals.len(), 1);
        assert_eq!(arrivals.get(&work.0).map(|a| a.count), Some(5));
        assert!(flush_at.is_some());

        // The batched announcement names the work once.
        announce_arrivals(&arrivals, &mut sender).await;
        let sent = record.lock().await.clone();
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert!(sent[0].contains("5 new"), "{sent:?}");
        assert!(sent[0].contains("Worm"), "{sent:?}");

        // A failed poll is announced once; an immediate second one is not.
        let failed = |error: &str| {
            Event::new(
                EventKind::SourcePolled,
                json!(wf_core::events::SourcePolledData {
                    health: SourceHealth::RateLimited,
                    changed: false,
                    duration_ms: 1,
                    error: Some(error.to_owned())
                }),
            )
            .source(source)
        };
        absorb(
            failed("timeout"),
            &store,
            &mut arrivals,
            &mut flush_at,
            &mut failures,
            timing(),
            &mut sender,
        )
        .await;
        absorb(
            failed("timeout"),
            &store,
            &mut arrivals,
            &mut flush_at,
            &mut failures,
            timing(),
            &mut sender,
        )
        .await;
        let sent = record.lock().await.clone();
        assert_eq!(sent.len(), 2, "arrival + one failure: {sent:?}");
        assert!(sent[1].contains("royalroad · Worm"), "{sent:?}");
        assert!(sent[1].contains("timeout"), "{sent:?}");
    }

    fn timing() -> Timing {
        Timing {
            window: Duration::from_secs(30),
            quiet: Duration::from_secs(DEFAULT_FAILURE_QUIET_SECS),
        }
    }

    #[tokio::test]
    async fn the_dispatcher_exits_cleanly_when_unconfigured() {
        let (store, _work, _source, _dir) = store_with().await;
        let bus = crate::bus::EventBus::new(store.clone(), 8);
        let token = CancellationToken::new();
        token.cancel();
        run_dispatcher(NotifyConfig::default(), store, bus, token).await;
    }

    #[tokio::test]
    async fn the_dispatcher_forwards_a_live_failure() {
        let (store, _work, source, _dir) = store_with().await;
        let record = std::sync::Arc::new(tokio::sync::Mutex::new(Vec::new()));
        let (sender, url) = sender_with(std::sync::Arc::clone(&record)).await;
        drop(sender);
        let bus = crate::bus::EventBus::new(store.clone(), 8);
        let token = CancellationToken::new();
        let task = tokio::spawn(run_dispatcher(
            NotifyConfig {
                enabled: true,
                matrix_url: url,
                matrix_room: "!room:example.org".into(),
                matrix_token: "tok".into(),
                batch_window_secs: 1,
                failure_quiet_secs: 1,
            },
            store.clone(),
            bus.clone(),
            token.clone(),
        ));
        // The dispatcher subscribes after the latest recorded sequence, so
        // publish this failure after a beat to make sure it is live.
        tokio::time::sleep(Duration::from_millis(150)).await;
        bus.publish(
            Event::new(
                EventKind::SourcePolled,
                json!(wf_core::events::SourcePolledData {
                    health: SourceHealth::Restricted,
                    changed: false,
                    duration_ms: 1,
                    error: Some("cookies expired".to_owned())
                }),
            )
            .source(source),
        )
        .await
        .unwrap();
        for _ in 0..40 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            if !record.lock().await.is_empty() {
                break;
            }
        }
        let sent = record.lock().await.clone();
        assert!(
            sent.iter().any(|m| m.contains("cookies expired")),
            "{sent:?}"
        );
        token.cancel();
        let _ = task.await;
    }
}
