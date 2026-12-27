//! Chapters: batched upserts, ordering, content bookkeeping and backlog.

use std::collections::{HashMap, HashSet};

use sqlx::{FromRow, Row};
use wf_core::Result;
use wf_core::ids::{ChapterId, SourceId, WorkId};
use wf_core::time::Timestamp;

use crate::row::*;
use crate::sources::SOURCE_WORK_OF;
use crate::support::{json_text, sql_err};

/// Rows per batched `INSERT` (13 columns each, safely under both engines'
/// parameter limits).
const UPSERT_CHUNK: usize = 300;

const CHAPTER_COLS: &str = "id, source_id, ch_key, url, title, ch_number, volume, \
    published_at, word_count, page_count, ord, progress, progress_at, read_at, \
    progress_origin, progress_anchor, content_key, content_hash, content_at, content_error, extras, \
    first_seen_at, is_backlog";

const CHAPTER_GET: &str = "SELECT id, source_id, ch_key, url, title, ch_number, volume, \
    published_at, word_count, page_count, ord, progress, progress_at, read_at, \
    progress_origin, progress_anchor, content_key, content_hash, content_at, content_error, extras, \
    first_seen_at, is_backlog FROM chapters WHERE id = ?";

const CHAPTER_BY_KEYS: &str =
    "SELECT ch_key, id, published_at, ord FROM chapters WHERE source_id = ?";

const CHAPTER_LIST_FOR_SOURCE: &str = "SELECT id, source_id, ch_key, url, title, ch_number, \
    volume, published_at, word_count, page_count, ord, progress, progress_at, read_at, \
    progress_origin, progress_anchor, content_key, content_hash, content_at, content_error, extras, \
    first_seen_at, is_backlog FROM chapters WHERE source_id = ? ORDER BY ord ASC, id ASC";

/// Chapters of a source discovered after an instant (the poll that runs
/// after an interrupted one finds what it left behind).
const CHAPTER_FIRST_SEEN_AFTER: &str = "SELECT id, source_id, ch_key, url, title, ch_number, \
    volume, published_at, word_count, page_count, ord, progress, progress_at, read_at, \
    progress_origin, progress_anchor, content_key, content_hash, content_at, content_error, extras, \
    first_seen_at, is_backlog FROM chapters WHERE source_id = ? AND first_seen_at > ? \
    ORDER BY first_seen_at ASC, id ASC";

/// Chapters of a work's sources that hold no stored content: a text chapter
/// without a content key, a comic chapter without a single page row. The
/// first parameter says whether chapters that already failed are included.
const CHAPTERS_LACKING_CONTENT: &str = "SELECT c.id, c.is_backlog FROM chapters c \
    JOIN sources s ON s.id = c.source_id WHERE s.work_id = ? AND c.content_key IS NULL \
    AND (? OR c.content_error IS NULL) \
    AND NOT (s.kind = 'comic' AND EXISTS (SELECT 1 FROM pages p WHERE p.chapter_id = c.id)) \
    ORDER BY c.ord ASC, c.id ASC";

const CHAPTER_PREV: &str = "SELECT c2.id, c2.source_id, c2.ch_key, c2.url, c2.title, \
    c2.ch_number, c2.volume, c2.published_at, c2.word_count, c2.page_count, c2.ord, \
    c2.progress, c2.progress_at, c2.read_at, c2.progress_origin, c2.progress_anchor, c2.content_key, \
    c2.content_hash, c2.content_at, c2.content_error, c2.extras, c2.first_seen_at, \
    c2.is_backlog \
    FROM chapters c JOIN chapters c2 ON c2.source_id = c.source_id \
    WHERE c.id = ? AND c2.ord < c.ord ORDER BY c2.ord DESC, c2.id DESC LIMIT 1";

const CHAPTER_NEXT: &str = "SELECT c2.id, c2.source_id, c2.ch_key, c2.url, c2.title, \
    c2.ch_number, c2.volume, c2.published_at, c2.word_count, c2.page_count, c2.ord, \
    c2.progress, c2.progress_at, c2.read_at, c2.progress_origin, c2.progress_anchor, c2.content_key, \
    c2.content_hash, c2.content_at, c2.content_error, c2.extras, c2.first_seen_at, \
    c2.is_backlog \
    FROM chapters c JOIN chapters c2 ON c2.source_id = c.source_id \
    WHERE c.id = ? AND c2.ord > c.ord ORDER BY c2.ord ASC, c2.id ASC LIMIT 1";

const CHAPTER_SET_CONTENT: &str = "UPDATE chapters SET content_key = ?, content_hash = ?, \
    content_at = ?, content_error = NULL, word_count = COALESCE(?, word_count) WHERE id = ?";

const CHAPTER_SET_CONTENT_ERROR: &str =
    "UPDATE chapters SET content_error = ?, content_at = ? WHERE id = ?";

const CHAPTER_UPDATE_ORD: &str =
    "UPDATE chapters SET ord = ? WHERE source_id = ? AND ch_key = ? AND ord <> ?";

const CHAPTER_BUMP_LAST_UPDATE: &str = "UPDATE library SET last_update_at = ?, \
    updated_at = ? WHERE work_id = (SELECT work_id FROM sources WHERE id = ?)";

const CHAPTER_MARK_BACKLOG: &str = "UPDATE chapters SET is_backlog = ? \
    WHERE is_backlog = ? AND source_id IN (SELECT id FROM sources WHERE work_id = ?)";

const CHAPTERS_WAITING: &str = "UPDATE chapters SET is_backlog = ? WHERE is_backlog = ? \
    AND id IN (SELECT id FROM chapters WHERE read_at IS NULL \
    AND source_id IN (SELECT id FROM sources WHERE work_id = ?) \
    ORDER BY ord DESC, id DESC LIMIT ?)";

row! {
    /// One known chapter key of a source (for in-memory diffing during polls).
    #[derive(Debug, Clone)]
    pub(crate) struct KnownKeyRow {
        pub ch_key: String = "ch_key",
        pub id: ChapterId = "id" viai parse_id_i,
        pub published_at: Option<Timestamp> = "published_at" viai_opt parse_ts_opt_i,
        pub ord: i64 = "ord",
    }
}

// --- one body, instantiated for both backends ------------------------------

crate::repo! {
    group Chapters;

    /// Upserts a poll's chapter list in one batched statement per chunk,
    /// deduplicating keys within the batch (Postgres rejects duplicate
    /// conflict targets in one statement). Returns the keys that were newly
    /// inserted; known chapters only get their `ord` refreshed. Updates the
    /// work's library counters in the same transaction when anything changed.
    async fn upsert_batch(
        pool: &Pool,
        source_id: SourceId,
        chapters: &[NewChapter],
        now: Timestamp,
    ) -> Result<Vec<String>> {
        let mut seen = HashSet::with_capacity(chapters.len());
        let mut rows = Vec::with_capacity(chapters.len());
        for ch in chapters {
            if seen.insert(ch.ch_key.as_str()) {
                let extras = json_text(&ch.extras)?;
                rows.push((ch, extras));
            }
        }

        let mut tx = begin(pool).await?;
        let mut inserted: Vec<String> = Vec::new();
        for chunk in rows.chunks(UPSERT_CHUNK) {
            let mut b = builder();
            b.push("INSERT INTO chapters (source_id, ch_key, url, title, ch_number, volume, \
                published_at, word_count, page_count, ord, extras, first_seen_at, is_backlog) ");
            b.push_values(chunk, |mut row, (ch, extras)| {
                row.push_bind(source_id.0);
                row.push_bind(&ch.ch_key);
                row.push_bind(ch.url.clone());
                row.push_bind(ch.title.clone());
                row.push_bind(ch.ch_number);
                row.push_bind(ch.volume.clone());
                row.push_bind(ch.published_at.map(Timestamp::as_micros));
                row.push_bind(ch.word_count);
                row.push_bind(ch.page_count);
                row.push_bind(ch.ord);
                row.push_bind(extras.clone());
                row.push_bind(ch.first_seen_at.as_micros());
                row.push_bind(ch.is_backlog);
            });
            b.push(" ON CONFLICT (source_id, ch_key) DO NOTHING RETURNING ch_key");
            let keys = b.build().fetch_all(&mut *tx).await.map_err(sql_err)?;
            for key in &keys {
                inserted.push(key.try_get::<String, _>("ch_key").map_err(sql_err)?);
            }
        }

        // Known keys only get their position refreshed.
        let inserted_keys: HashSet<&str> = inserted.iter().map(String::as_str).collect();
        for (ch, _) in &rows {
            if !inserted_keys.contains(ch.ch_key.as_str()) {
                q(CHAPTER_UPDATE_ORD)
                    .bind(ch.ord)
                    .bind(source_id.0)
                    .bind(&ch.ch_key)
                    .bind(ch.ord)
                    .execute(&mut *tx)
                    .await
                    .map_err(sql_err)?;
            }
        }
        if !inserted.is_empty() {
            let bump = now.as_micros();
            q(CHAPTER_BUMP_LAST_UPDATE)
                .bind(bump)
                .bind(bump)
                .bind(source_id.0)
                .execute(&mut *tx)
                .await
                .map_err(sql_err)?;
            let work_id = qs::<i64>(SOURCE_WORK_OF)
                .bind(source_id.0)
                .fetch_one(&mut *tx)
                .await
                .map_err(sql_err)?;
            recount_work_tx(&mut tx, work_id.0, bump).await?;
        }
        tx.commit().await.map_err(sql_err)?;
        Ok(inserted)
    }

    /// The source's known chapter keys with their ids, publication instants
    /// and positions (the diff input for the next poll).
    async fn known_keys(
        pool: &Pool,
        source_id: SourceId,
    ) -> Result<HashMap<String, KnownChapter>> {
        let rows = qa::<KnownKeyRow>(CHAPTER_BY_KEYS)
            .bind(source_id.0)
            .fetch_all(pool)
            .await
            .map_err(sql_err)?;
        Ok(rows
            .into_iter()
            .map(|r| {
                (
                    r.ch_key,
                    KnownChapter {
                        id: r.id,
                        published_at: r.published_at,
                        ord: r.ord,
                    },
                )
            })
            .collect())
    }

    /// Fetches one chapter by id.
    async fn get(pool: &Pool, id: ChapterId) -> Result<Option<Chapter>> {
        qa::<Chapter>(CHAPTER_GET).bind(id.0).fetch_optional(pool).await.map_err(sql_err)
    }

    /// Fetches chapters by ids (chunked `IN`, returned in the caller's order).
    async fn by_ids(pool: &Pool, ids: &[ChapterId]) -> Result<Vec<Chapter>> {
        let mut out = Vec::with_capacity(ids.len());
        for chunk in ids.chunks(500) {
            let mut b = builder();
            b.push("SELECT ");
            b.push(CHAPTER_COLS);
            b.push(" FROM chapters WHERE id IN (");
            let mut sep = b.separated(", ");
            for id in chunk {
                sep.push_bind(id.0);
            }
            sep.push_unseparated(")");
            let rows = b.build().fetch_all(pool).await.map_err(sql_err)?;
            for row in &rows {
                out.push(Chapter::from_row(row).map_err(sql_err)?);
            }
        }
        let by_id: HashMap<i64, Chapter> = out.into_iter().map(|c| (c.id.0, c)).collect();
        Ok(ids
            .iter()
            .filter_map(|id| by_id.get(&id.0).cloned())
            .collect())
    }

    /// All chapters of a source in reading order (oldest first).
    async fn list_for_source(pool: &Pool, source_id: SourceId) -> Result<Vec<Chapter>> {
        qa::<Chapter>(CHAPTER_LIST_FOR_SOURCE)
            .bind(source_id.0)
            .fetch_all(pool)
            .await
            .map_err(sql_err)
    }

    /// Chapters of a source first seen after `since`, earliest discovery
    /// first. A poll uses this to find chapters an interrupted earlier poll
    /// inserted but never announced.
    async fn first_seen_after(
        pool: &Pool,
        source_id: SourceId,
        since: Timestamp,
    ) -> Result<Vec<Chapter>> {
        qa::<Chapter>(CHAPTER_FIRST_SEEN_AFTER)
            .bind(source_id.0)
            .bind(since.as_micros())
            .fetch_all(pool)
            .await
            .map_err(sql_err)
    }

    /// The chapters of a work that hold no stored content, in reading order,
    /// each with whether it already existed when the work was tracked.
    /// Chapters that failed before are included only with `include_failed`.
    async fn lacking_content(
        pool: &Pool,
        work_id: WorkId,
        include_failed: bool,
    ) -> Result<Vec<(ChapterId, bool)>> {
        let rows: Vec<(i64, bool)> = qa(CHAPTERS_LACKING_CONTENT)
            .bind(work_id.0)
            .bind(include_failed)
            .fetch_all(pool)
            .await
            .map_err(sql_err)?;
        Ok(rows.into_iter().map(|(id, backlog)| (ChapterId(id), backlog)).collect())
    }

    /// The chapter before this one within its source.
    async fn prev(pool: &Pool, id: ChapterId) -> Result<Option<Chapter>> {
        qa::<Chapter>(CHAPTER_PREV)
            .bind(id.0)
            .fetch_optional(pool)
            .await
            .map_err(sql_err)
    }

    /// The chapter after this one within its source.
    async fn next(pool: &Pool, id: ChapterId) -> Result<Option<Chapter>> {
        qa::<Chapter>(CHAPTER_NEXT)
            .bind(id.0)
            .fetch_optional(pool)
            .await
            .map_err(sql_err)
    }

    /// Stores fetched content: blob key, hash, word count; clears any error.
    async fn set_content(
        pool: &Pool,
        id: ChapterId,
        content_key: &str,
        content_hash: &str,
        word_count: Option<i64>,
        at: Timestamp,
    ) -> Result<()> {
        q(CHAPTER_SET_CONTENT)
            .bind(content_key)
            .bind(content_hash)
            .bind(at.as_micros())
            .bind(word_count)
            .bind(id.0)
            .execute(pool)
            .await
            .map_err(sql_err)?;
        Ok(())
    }

    /// Records a content-fetch failure.
    async fn set_content_error(pool: &Pool, id: ChapterId, error: &str, at: Timestamp) -> Result<()> {
        q(CHAPTER_SET_CONTENT_ERROR)
            .bind(error)
            .bind(at.as_micros())
            .bind(id.0)
            .execute(pool)
            .await
            .map_err(sql_err)?;
        Ok(())
    }

    /// Marks a work's existing chapters as backlog (everything that existed
    /// when the work was added) and refreshes the library counters.
    async fn mark_backlog(pool: &Pool, work_id: WorkId, now: Timestamp) -> Result<()> {
        let mut tx = begin(pool).await?;
        q(CHAPTER_MARK_BACKLOG)
            .bind(true)
            .bind(false)
            .bind(work_id.0)
            .execute(&mut *tx)
            .await
            .map_err(sql_err)?;
        recount_work_tx(&mut tx, work_id.0, now.as_micros()).await?;
        tx.commit().await.map_err(sql_err)?;
        Ok(())
    }

    /// Makes the newest `at_most` chapters of a work that are unread into
    /// arrivals — as each had been discovered after the work was tracked —
    /// and refreshes the library counters. What the legacy app left unread
    /// in a serial the owner follows is what they are waiting for; older
    /// unread chapters stay catch-up reading. Answers how many changed.
    async fn waiting_arrivals(
        pool: &Pool,
        work_id: WorkId,
        at_most: i64,
        now: Timestamp,
    ) -> Result<u64> {
        let mut tx = begin(pool).await?;
        let changed = q(CHAPTERS_WAITING)
            .bind(false)
            .bind(true)
            .bind(work_id.0)
            .bind(at_most.max(0))
            .execute(&mut *tx)
            .await
            .map_err(sql_err)?
            .rows_affected();
        recount_work_tx(&mut tx, work_id.0, now.as_micros()).await?;
        tx.commit().await.map_err(sql_err)?;
        Ok(changed)
    }

    /// Updates chapter metadata. `None` leaves a field untouched;
    /// `Some(None)` clears a nullable field.
    async fn update(
        pool: &Pool,
        id: ChapterId,
        update: &ChapterUpdate,
        now: Timestamp,
    ) -> Result<()> {
        let _ = now; // chapters carry no updated_at column (DESIGN §6)
        if update.title.is_none()
            && update.url.is_none()
            && update.ch_number.is_none()
            && update.volume.is_none()
            && update.published_at.is_none()
            && update.word_count.is_none()
            && update.page_count.is_none()
        {
            return Ok(());
        }
        let mut b = builder();
        b.push("UPDATE chapters SET ");
        let mut first = true;
        macro_rules! set_clause {
            ($sql:expr, $value:expr) => {{
                if !first {
                    b.push(", ");
                }
                first = false;
                b.push($sql);
                b.push_bind($value);
            }};
        }
        if let Some(v) = &update.title {
            set_clause!("title = ", v.clone());
        }
        if let Some(v) = &update.url {
            set_clause!("url = ", v.clone());
        }
        if let Some(v) = &update.ch_number {
            set_clause!("ch_number = ", *v);
        }
        if let Some(v) = &update.volume {
            set_clause!("volume = ", v.clone());
        }
        if let Some(v) = &update.published_at {
            set_clause!("published_at = ", v.map(Timestamp::as_micros));
        }
        if let Some(v) = &update.word_count {
            set_clause!("word_count = ", *v);
        }
        if let Some(v) = &update.page_count {
            set_clause!("page_count = ", *v);
        }
        let _ = first; // silence unused-assignment on the last clause
        b.push(" WHERE id = ");
        b.push_bind(id.0);
        b.build().execute(pool).await.map_err(sql_err)?;
        Ok(())
    }
}

// --- chapter-body full-text search (backend dialects stay out of the portable core) ---

/// One body-search hit.
#[derive(Debug, Clone, PartialEq)]
pub struct ChapterSearchHit {
    /// The chapter whose body matched.
    pub chapter_id: ChapterId,
    /// The work it belongs to.
    pub work_id: WorkId,
    /// The work's title.
    pub work_title: String,
    /// The chapter's title.
    pub chapter_title: String,
    /// A marked-up excerpt around the first match (`<b>…</b>`, `…` gaps).
    pub snippet: String,
}

pub(crate) mod sqlite_chapter_search {
    use super::*;
    use crate::support::sqlite::q;
    use sqlx::Row;

    pub(crate) async fn index_body(
        pool: &sqlx::SqlitePool,
        chapter: ChapterId,
        work: WorkId,
        text: &str,
    ) -> Result<()> {
        // Reindexing replaces the chapter's row; FTS5 keeps one row per
        // chapter id.
        q("DELETE FROM chapter_fts WHERE chapter_id = ?")
            .bind(chapter.0)
            .execute(pool)
            .await
            .map_err(sql_err)?;
        q("INSERT INTO chapter_fts (chapter_id, work_id, body) VALUES (?, ?, ?)")
            .bind(chapter.0)
            .bind(work.0)
            .bind(text)
            .execute(pool)
            .await
            .map_err(sql_err)?;
        Ok(())
    }

    pub(crate) async fn search_body(
        pool: &sqlx::SqlitePool,
        query: &str,
        limit: i64,
    ) -> Result<Vec<ChapterSearchHit>> {
        let terms = crate::works::search_terms(query);
        if terms.is_empty() {
            return Ok(Vec::new());
        }
        let match_expr = terms
            .iter()
            .map(|t| format!("\"{t}\"*"))
            .collect::<Vec<_>>()
            .join(" ");
        let rows = sqlx::query(
            "SELECT f.chapter_id, f.work_id, w.title AS work_title, \
             COALESCE(c.title, '') AS chapter_title, \
             snippet(chapter_fts, 2, '<b>', '</b>', '…', 12) AS snippet \
             FROM chapter_fts f \
             JOIN chapters c ON c.id = f.chapter_id \
             JOIN works w ON w.id = f.work_id \
             WHERE chapter_fts MATCH ? ORDER BY rank LIMIT ?",
        )
        .bind(match_expr)
        .bind(limit)
        .fetch_all(pool)
        .await
        .map_err(sql_err)?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            out.push(ChapterSearchHit {
                chapter_id: ChapterId(row.try_get("chapter_id").map_err(sql_err)?),
                work_id: WorkId(row.try_get("work_id").map_err(sql_err)?),
                work_title: row.try_get("work_title").map_err(sql_err)?,
                chapter_title: row.try_get("chapter_title").map_err(sql_err)?,
                snippet: row.try_get("snippet").map_err(sql_err)?,
            });
        }
        Ok(out)
    }
}

pub(crate) mod pg_chapter_search {
    use super::*;

    /// Postgres has no FTS5 table: nothing is indexed and the search is
    /// served by the work title/author search instead (documented
    /// fallback; `works.search` covers both backends).
    /// Postgres has no FTS5 table: nothing is indexed and the search is
    /// served by the work title/author search instead (documented
    /// fallback; `works.search` covers both backends).
    pub(crate) fn index_body(_chapter: ChapterId, _work: WorkId, _text: &str) {}

    pub(crate) fn search_body(_query: &str, _limit: i64) -> Vec<ChapterSearchHit> {
        Vec::new()
    }
}

impl crate::Chapters<'_> {
    /// Indexes one chapter's visible text for body search. Called when
    /// content is stored; reindexing replaces the chapter's row.
    pub async fn index_body(&self, chapter: ChapterId, work: WorkId, text: &str) -> Result<()> {
        match self.0 {
            crate::Store::Sqlite(pool) => {
                sqlite_chapter_search::index_body(pool, chapter, work, text).await
            }
            crate::Store::Postgres(_) => {
                pg_chapter_search::index_body(chapter, work, text);
                Ok(())
            }
        }
    }

    /// Searches stored chapter bodies. SQLite: FTS5 with prefix matching
    /// and `snippet()` excerpts. Postgres: documented fallback — returns
    /// no hits; the caller falls back to [`crate::Works::search`].
    pub async fn search_body(&self, query: &str, limit: i64) -> Result<Vec<ChapterSearchHit>> {
        match self.0 {
            crate::Store::Sqlite(pool) => {
                sqlite_chapter_search::search_body(pool, query, limit).await
            }
            crate::Store::Postgres(_) => Ok(pg_chapter_search::search_body(query, limit)),
        }
    }
}
