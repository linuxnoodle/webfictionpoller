# scripts

One-off helpers that live outside the binary. None of them holds a
credential or a personal path; every argument can be given on the command
line, and anything still missing falls back to the `WFP_*` environment
variables below. Every script has `--dry-run`, which parses and reports
without calling the server.

| Script | What it does | Run |
| :--- | :--- | :--- |
| `sync_ao3_from_gmail.py` | Reads AO3 subscription emails from the `gmail` CLI and tracks any new work through `/api/v2/library`, then triggers a poll. | `python3 scripts/sync_ao3_from_gmail.py --query "from:archiveofourown.org newer_than:7d"` |
| `migrate_reading_tracker.py` | Imports serialised fiction from an Obsidian Reading Tracker table into `/api/v2/library`, with status and notes. | `python3 scripts/migrate_reading_tracker.py` |
| `migrate_literature.py` | Imports published literature and non-standard fics as **non-polled** works (`sources[].enabled = false`) through `POST /api/v2/import/backup`. | `python3 scripts/migrate_literature.py` |
| `test_parsers.py` | Fixture checks for the shared table parsers. No server, no network. | `python3 scripts/test_parsers.py` |

Environment variables (all optional):

- `WFP_CREDS` — JSON file with `{"url": "https://…", "token": "wfp_…"}`;
  defaults to `~/.secrets/webfictionpoller.json`.
- `WFP_TRACKER` — the tracker markdown; defaults to
  `~/school/readings/Reading Tracker.md`.
- `WFP_STATE` — where the AO3 Gmail sync writes its report.

The Gmail reader is the external `gmail` CLI (`gmail readonly read …`).

## Why imported books never appear as failures

Works imported through `migrate_literature.py` carry `enabled: false`
sources: the scheduler only sweeps enabled sources (`sources.due`), so a
published novel never enters the poll queue, never produces a
`SourcePolled` failure, and therefore never shows up in the Inbox, the
Library row states, or `/admin`'s "Needs attention". The admin test
`a_static_work_is_never_attention` (`crates/wf-app/tests/admin_pages.rs`)
locks this in.
