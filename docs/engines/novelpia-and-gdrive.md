# Design note: Novelpia and Google Drive sources

Two source gaps worth having, and why neither is built yet. Both would fit
the existing engine architecture (`wf-engine::Engine`, one module per site
in `wf-engines/`, `ListState` validators, `Error::Restricted` for
credential problems); both fail the "can I test it cleanly" bar today.
This note is the scoped record of what each would need, so the work can
start from evidence instead of guessing.

## Novelpia (novelpia.com)

Korean web-novel storefront. What an engine needs:

1. **Chapter list without brittle scraping.** The site is a JavaScript
   SPA; the listing and per-chapter endpoints are JSON-ish but unversioned
   and paired with an aggressive session/anti-bot layer (Cloudflare plus
   age-gate cookies on adult titles). A hand-rolled HTML engine would
   break on every markup change; a declarative TOML provider
   (`docs/provider.example.toml`) could cover the JSON endpoints, but only
   once we have a *pinned sample* of each endpoint's response shape.
2. **Credentials.** Most of the catalogue sits behind login and an
   adult-verification cookie. The engine would be `Error::Restricted`
   until `provider set novelpia --cookies …` is run, which is fine — but
   untestable in CI without real cookies. The fixtures directory has no
   Novelpia samples.
3. **Suggested order of work, when taken up:**
   - Capture real samples of the public listing and chapter-page
     responses (with the owner's consent and their session), store them
     under `crates/wf-engines/fixtures/novelpia/`.
   - Write the parser first, against those fixtures only (`record.rs`
     test kit), with `ListState` validators from the response's own
     pagination fields.
   - Then a fixture-driven engine; only then network work behind
     `WFP_HTTP__FETCHING=false` rehearsals.

**Decision:** stop here. No fixture parser is written because there is no
fixture to parse — writing one against guessed shapes would be exactly
the brittle scraping this note exists to avoid.

## Google Drive folder polling

The owner keeps some EPUBs in a Drive folder; "new file in the folder"
should become a new work/edition. What an engine needs:

1. **Credentials, necessarily.** Drive is an authenticated API. A
   service account or OAuth refresh token would have to be sealed with
   `secret.key` and provided via `provider set gdrive …`. There is no
   public, unauthenticated read path for a folder, so there is no
   fixture-only development mode: every test run touches Google.
2. **API scope is modest and clean** (`drive.readonly` on one folder).
   The shape fits the engine model well: a folder id is a natural
   `ext_id`, file mtimes map onto `ListState.newest_key`, each new EPUB
   becomes a chapter whose content is the file itself, and the existing
   EPUB import path (`wf-content::epub`) consumes it unchanged.
3. **What is missing before it is worth building:** the owner's decision
   on which auth they will actually maintain (service account with a
   shared drive vs. personal OAuth), and one sample of the folder-listing
   JSON (a `files.list` response) as a fixture.

**Decision:** stop here. The integration is clean and worth doing, but
every line of it requires live credentials; writing the client before
holding a token and a sample response would be guessing.

## What *is* in place for non-polled sources

Published books and manually imported EPUBs (the reading-tracker import)
come in as works whose sources are `enabled: false`. The scheduler only
sweeps enabled sources, so these never poll, never fail, and never appear
in the Inbox, the Library, or `/admin`'s attention list. See
`scripts/README.md` and the `a_static_work_is_never_attention` test.
