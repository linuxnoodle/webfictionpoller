-- Chapter-body full-text search: SQLite-only (FTS5 does not exist here).
-- The store's `search_body` returns nothing on Postgres, and clients fall
-- back to work title/author search, which both backends serve. Recorded as
-- a no-op migration so both backends share the same version sequence.
SELECT 1;
