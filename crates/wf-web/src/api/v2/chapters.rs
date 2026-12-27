//! Chapter reads, content (with on-demand fetch and push-cache) and
//! progress writes.

use std::sync::Arc;
use std::time::Duration;

use crate::web_json::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use serde::Deserialize;
use serde_json::json;
use url::Url;
use wf_content::blob::{BlobKind, BlobMeta};
use wf_core::Error;
use wf_core::ids::ChapterId;

use crate::api::common;
use crate::dto;
use crate::error::ApiError;
use crate::state::WebState;

/// Loads a chapter or fails with `404`.
pub(crate) async fn chapter_or_404(
    state: &WebState,
    id: ChapterId,
) -> Result<wf_store::Chapter, Error> {
    state
        .store
        .chapters()
        .get(id)
        .await?
        .ok_or_else(|| Error::NotFound(format!("chapter {}", id.0)))
}

/// The source of a chapter or `404`.
pub(crate) async fn source_of(
    state: &WebState,
    chapter: &wf_store::Chapter,
) -> Result<wf_store::Source, Error> {
    state
        .store
        .sources()
        .get(chapter.source_id)
        .await?
        .ok_or_else(|| Error::NotFound(format!("source {}", chapter.source_id.0)))
}

/// `GET /api/v2/chapters/{id}` — one chapter with its read state and
/// content availability.
pub async fn get(
    State(state): State<Arc<WebState>>,
    Path(id): Path<i64>,
) -> Result<Response, ApiError> {
    let chapter = chapter_or_404(&state, ChapterId(id))
        .await
        .map_err(ApiError::from)?;
    let source = source_of(&state, &chapter).await.map_err(ApiError::from)?;
    let dto = dto::ChapterDto::from_row(&chapter);
    Ok((
        StatusCode::OK,
        Json(json!({
            "chapter": dto,
            "source": dto::SourceDto::from_row(&source),
        })),
    )
        .into_response())
}

/// `GET /api/v2/chapters/{id}/content` — the sanitised HTML of a chapter.
///
/// - cached: the blob is served with the content hash as `ETag` (`304` on
///   match);
/// - uncached text chapter: a single-flight fetch runs through the
///   `ContentOnDemand` port under the configured deadline; on failure the
///   response is `200` with `{"html": null, "url", "provider"}` so the
///   client can fetch it itself and `POST /cache` (the legacy push-cache
///   flow);
/// - uncached premium chapter: `402` with the same pointers.
pub async fn content(
    State(state): State<Arc<WebState>>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<Response, ApiError> {
    let chapter = chapter_or_404(&state, ChapterId(id))
        .await
        .map_err(ApiError::from)?;
    let source = source_of(&state, &chapter).await.map_err(ApiError::from)?;
    let premium = chapter
        .extras
        .get("premium")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);

    if let Some(key) = chapter.content_key.as_deref()
        && let Some(bytes) = state.blobs.get(key).map_err(ApiError::from)?
    {
        let hash = chapter
            .content_hash
            .clone()
            .unwrap_or_else(|| key.to_owned());
        let etag = format!("\"{hash}\"");
        if common::etag_matches(&headers, &etag) {
            return Ok(common::not_modified(&etag));
        }
        return Ok(common::stamp_etag(
            (
                StatusCode::OK,
                [(
                    header::CACHE_CONTROL,
                    common::api_cache_control().to_owned(),
                )],
                Json(json!({
                    "id": id,
                    "html": String::from_utf8_lossy(&bytes),
                    "content_hash": hash,
                    "word_count": chapter.word_count,
                    "cached": true,
                })),
            )
                .into_response(),
            &etag,
        ));
    }

    // Uncached: try the on-demand port (bounded by the configured deadline).
    if let Some(port) = state.ports.content.clone() {
        let deadline = Duration::from_secs(state.config.content_deadline.as_secs().max(1));
        let _ = port.fetch_content(ChapterId(id), deadline).await;
        // Re-check the store: success means content now exists.
        let fresh = state
            .store
            .chapters()
            .get(ChapterId(id))
            .await
            .map_err(ApiError::from)?;
        let fetched = fresh.and_then(|fresh| {
            let key = fresh.content_key.clone()?;
            Some((fresh, key))
        });
        if let Some((fresh, key)) = fetched
            && let Some(bytes) = state.blobs.get(&key).map_err(ApiError::from)?
        {
            return Ok((
                StatusCode::OK,
                Json(json!({
                    "id": id,
                    "html": String::from_utf8_lossy(&bytes),
                    "content_hash": fresh.content_hash,
                    "word_count": fresh.word_count,
                    "cached": true,
                })),
            )
                .into_response());
        }
    }

    // Still nothing: hand the URL to the client (premium is a paywall case).
    let body = json!({
        "id": id,
        "html": serde_json::Value::Null,
        "url": chapter.url,
        "provider": source.provider,
        "premium": premium,
        "cached": false,
    });
    let status = if premium {
        StatusCode::PAYMENT_REQUIRED
    } else {
        StatusCode::OK
    };
    Ok((status, Json(body)).into_response())
}

/// Body of `POST /api/v2/chapters/{id}/cache` (the mobile push-cache: the
/// client fetched the HTML itself and pushes it into the store).
#[derive(Debug, Clone, Deserialize)]
pub struct PushCacheBody {
    /// Raw chapter HTML; sanitised before storage, always.
    pub html: String,
    /// Client-computed word count; recomputed from the sanitised text
    /// unless absent.
    pub word_count: Option<u32>,
}

/// `POST /api/v2/chapters/{id}/cache` — sanitise and store chapter content.
/// The stored blob is content-addressed; the chapter row records key, hash
/// and word count.
pub async fn push_cache(
    State(state): State<Arc<WebState>>,
    Path(id): Path<i64>,
    Json(body): Json<PushCacheBody>,
) -> Result<Response, ApiError> {
    let chapter = chapter_or_404(&state, ChapterId(id))
        .await
        .map_err(ApiError::from)?;
    let source = source_of(&state, &chapter).await.map_err(ApiError::from)?;
    let base = Url::parse(chapter.url.as_deref().unwrap_or(source.url.as_str()))
        .or_else(|_| Url::parse(source.url.as_str()))
        .map_err(|_| {
            ApiError::from(Error::InvalidInput(
                "chapter has no usable base URL".to_owned(),
            ))
        })?;

    let cleaned = wf_content::sanitize::clean_chapter_html(&body.html, &base);
    let word_count = body
        .word_count
        .unwrap_or(cleaned.word_count)
        .max(cleaned.word_count);
    store_content(&state, ChapterId(id), cleaned.html.as_bytes(), word_count).await?;
    Ok((
        StatusCode::OK,
        Json(json!({ "ok": true, "word_count": word_count })),
    )
        .into_response())
}

/// Stores sanitised chapter bytes into the blob store and updates the
/// chapter row. Shared with the v1 shim.
pub(crate) async fn store_content(
    state: &WebState,
    chapter_id: ChapterId,
    html: &[u8],
    word_count: u32,
) -> Result<(String, String), ApiError> {
    let mut meta = BlobMeta::new();
    meta.set("chapter_id", chapter_id.0.to_string());
    let blob = state
        .blobs
        .put(BlobKind::Text, "text/html; charset=utf-8", html, &meta)
        .map_err(ApiError::from)?;
    let hash = crate::util::sha256_hex(html);
    state
        .store
        .chapters()
        .set_content(
            chapter_id,
            &blob.key,
            &hash,
            Some(i64::from(word_count)),
            common::now(),
        )
        .await
        .map_err(ApiError::from)?;
    // Index the visible text for body search. Logged, never fatal: the
    // chapter content is already stored by the time this runs.
    if let Ok(Some(chapter)) = state.store.chapters().get(chapter_id).await {
        let work = state
            .store
            .sources()
            .get(chapter.source_id)
            .await
            .ok()
            .flatten()
            .map(|source| source.work_id);
        if let Some(work_id) = work {
            let text = String::from_utf8_lossy(html).into_owned();
            if let Err(err) = state
                .store
                .chapters()
                .index_body(chapter_id, work_id, &wf_content::text::extract_text(&text))
                .await
            {
                tracing::warn!(chapter = chapter_id.0, error = %err, "chapter body not indexed");
            }
        }
    }
    Ok((blob.key, hash))
}

/// `GET /api/v2/search/chapters?q=` — full-text search over stored chapter
/// bodies. SQLite deployments: FTS5 with prefix matching and `snippet()`
/// excerpts. Postgres deployments: documented fallback — no body index
/// exists, so the response carries the matched work titles via the work
/// search instead (`"fallback": "title"`), keeping the contract stable.
pub async fn search_chapters(
    State(state): State<Arc<WebState>>,
    Query(params): Query<SearchParams>,
) -> Result<Response, ApiError> {
    let query = params.q.as_deref().unwrap_or_default().trim();
    if query.is_empty() {
        return Err(ApiError::invalid_input("missing `q`"));
    }
    let limit = params.limit.unwrap_or(20).clamp(1, 100);
    let hits = state
        .store
        .chapters()
        .search_body(query, limit)
        .await
        .map_err(ApiError::from)?;
    if !hits.is_empty() || state.store.backend_name() == "sqlite" {
        let items: Vec<serde_json::Value> = hits
            .into_iter()
            .map(|hit| {
                json!({
                    "chapter_id": hit.chapter_id.0,
                    "work_id": hit.work_id.0,
                    "work_title": hit.work_title,
                    "chapter_title": hit.chapter_title,
                    "snippet": hit.snippet,
                })
            })
            .collect();
        return Ok((StatusCode::OK, Json(json!({ "hits": items }))).into_response());
    }
    // Postgres fallback: title/author matches in the same shape, with the
    // body field left out.
    let works = state
        .store
        .works()
        .search(query, limit)
        .await
        .map_err(ApiError::from)?;
    let items: Vec<serde_json::Value> = works
        .into_iter()
        .map(|work| {
            json!({
                "work_id": work.id.0,
                "work_title": work.title,
                "chapter_title": serde_json::Value::Null,
                "snippet": serde_json::Value::Null,
            })
        })
        .collect();
    Ok((
        StatusCode::OK,
        Json(json!({ "hits": items, "fallback": "title" })),
    )
        .into_response())
}

/// The `?q=` and `?limit=` of `/api/v2/search/chapters`.
#[derive(Debug, Default, Deserialize)]
pub struct SearchParams {
    pub q: Option<String>,
    pub limit: Option<i64>,
}

/// `POST /api/v2/chapters/{id}/read`.
pub async fn mark_read(
    State(state): State<Arc<WebState>>,
    Path(id): Path<i64>,
) -> Result<Response, ApiError> {
    let chapter = chapter_or_404(&state, ChapterId(id))
        .await
        .map_err(ApiError::from)?;
    state
        .store
        .progress()
        .mark_read(ChapterId(id), common::now())
        .await
        .map_err(ApiError::from)?;
    common::announce_progress(&state, &chapter, 1.0, true).await;
    Ok((StatusCode::OK, Json(common::ok_json())).into_response())
}

/// `POST /api/v2/chapters/{id}/unread`.
pub async fn mark_unread(
    State(state): State<Arc<WebState>>,
    Path(id): Path<i64>,
) -> Result<Response, ApiError> {
    let chapter = chapter_or_404(&state, ChapterId(id))
        .await
        .map_err(ApiError::from)?;
    state
        .store
        .progress()
        .mark_unread(ChapterId(id), common::now())
        .await
        .map_err(ApiError::from)?;
    common::announce_progress(&state, &chapter, 0.0, false).await;
    Ok((StatusCode::OK, Json(common::ok_json())).into_response())
}

/// The most an anchor may be long: the first words of a passage, not the
/// passage.
const ANCHOR_MAX: usize = 512;

/// Body of `POST /api/v2/chapters/{id}/progress`.
#[derive(Debug, Clone, Deserialize)]
pub struct ProgressBody {
    /// Position inside the chapter, 0..1. Reaching 1 marks the chapter read.
    pub progress: f64,
    /// The first words of the passage in view. Kept beside the fraction,
    /// so that the place is found again after a change of type size, on
    /// whichever browser or device opens the chapter. Optional.
    pub anchor: Option<String>,
}

/// `POST /api/v2/chapters/{id}/progress` — where the reader is: the
/// scroll/page fraction, and with it the first words of the passage in
/// view; `progress >= 1` marks the chapter read (end of chapter is read).
pub async fn set_progress(
    State(state): State<Arc<WebState>>,
    Path(id): Path<i64>,
    Json(body): Json<ProgressBody>,
) -> Result<Response, ApiError> {
    if !(0.0..=1.0).contains(&body.progress) {
        return Err(ApiError::invalid_input("progress must be within 0..1"));
    }
    if body
        .anchor
        .as_ref()
        .is_some_and(|anchor| anchor.chars().count() > ANCHOR_MAX)
    {
        return Err(ApiError::invalid_input(format!(
            "anchor must be at most {ANCHOR_MAX} characters"
        )));
    }
    let anchor = body
        .anchor
        .as_deref()
        .map(str::trim)
        .filter(|a| !a.is_empty());
    let chapter = chapter_or_404(&state, ChapterId(id))
        .await
        .map_err(ApiError::from)?;
    state
        .store
        .progress()
        .set_position(ChapterId(id), body.progress, anchor, common::now())
        .await
        .map_err(ApiError::from)?;
    common::announce_progress(&state, &chapter, body.progress, body.progress >= 1.0).await;
    Ok((
        StatusCode::OK,
        Json(json!({ "ok": true, "progress": body.progress, "anchor": anchor })),
    )
        .into_response())
}

/// `GET /api/v2/chapters/{id}/pages` — the comic page manifest.
pub async fn page_manifest(
    State(state): State<Arc<WebState>>,
    Path(id): Path<i64>,
) -> Result<Response, ApiError> {
    let pages = state
        .store
        .pages()
        .list(ChapterId(id))
        .await
        .map_err(ApiError::from)?;
    Ok((
        StatusCode::OK,
        Json(json!({
            "chapter_id": id,
            "pages": pages.iter().map(dto::PageDto::from_row).collect::<Vec<_>>(),
        })),
    )
        .into_response())
}

/// `GET /api/v2/chapters/{id}/pages/{index}` — one page image.
pub async fn page_image(
    State(state): State<Arc<WebState>>,
    headers: HeaderMap,
    Path((id, index)): Path<(i64, i64)>,
) -> Result<Response, ApiError> {
    let page = state
        .store
        .pages()
        .get(ChapterId(id), index)
        .await
        .map_err(ApiError::from)?
        .ok_or_else(|| ApiError::from(Error::NotFound(format!("page {id}/{index}"))))?;
    let Some(blob_key) = page.blob_key.clone() else {
        return Err(ApiError::from(Error::NotFound(format!(
            "page {id}/{index} is not downloaded"
        ))));
    };
    let etag = format!("\"{blob_key}\"");
    if common::etag_matches(&headers, &etag) {
        return Ok(common::not_modified(&etag));
    }
    let bytes = state
        .blobs
        .get(&blob_key)
        .map_err(ApiError::from)?
        .ok_or_else(|| ApiError::from(Error::NotFound(format!("page {id}/{index} blob"))))?;
    Ok((
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, page.content_type),
            // The blob key is a content address: one key, one byte
            // sequence, for ever.
            (header::ETAG, etag),
            (
                header::CACHE_CONTROL,
                "private, max-age=31536000, immutable".to_owned(),
            ),
        ],
        Bytes::from(bytes),
    )
        .into_response())
}
