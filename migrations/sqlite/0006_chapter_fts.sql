-- Chapter-body full-text search (SQLite-specific): FTS5 over the visible
-- text of stored chapter content. The index is maintained by the store's
-- `index_body` method when content is stored — the text itself lives in
-- the blob store, so no trigger can maintain this by hand.
-- Postgres deployments fall back to work title/author search; see
-- `crates/wf-store/src/chapters.rs` (`search_body`).
CREATE VIRTUAL TABLE chapter_fts USING fts5(
    chapter_id UNINDEXED,
    work_id UNINDEXED,
    body
);
