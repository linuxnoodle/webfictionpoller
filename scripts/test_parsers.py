#!/usr/bin/env python3
"""Self-checks for the table parsers the migration scripts share.

Runs without a server or any credentials:

    python3 scripts/test_parsers.py
"""

import importlib.util
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
FIXTURE = """
## 1. Completed Works

| # | Title | Author | Pairing | Words | Chapters | Link |
| :-: | :--- | :--- | :--- | :--- | :--- | :--- |
| 1 | [[fic-note\\|Worm]] | Wildbow | — | 1.7M | 30 | [AO3](https://archiveofourown.org/works/10672157) |

### 3.2 Published Literature

| # | Title | Author | Format | Pages | Priority | Link |
| :-: | :--- | :--- | :--- | :--- | :--- | :--- |
| 1 | [[book-note\\|The Left Hand of Darkness]] | Ursula K. Le Guin | Novel | 207 | high | [GR](https://www.goodreads.com/book/show/18423824) |
"""


def load(name: str):
    spec = importlib.util.spec_from_file_location(name, HERE / f"{name}.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def main() -> int:
    tracker = load("migrate_reading_tracker")
    literature = load("migrate_literature")

    sec_completed = FIXTURE.split("## 1. Completed Works")[1].split("### 3.2")[0]
    fics = tracker.parse_table_rows(sec_completed, "completed")
    assert len(fics) == 1, fics
    fic = fics[0]
    assert fic["title"] == "Worm", fic
    # The link cell's URL is kept exactly; no trailing junk, no mangling.
    assert fic["url"] == "https://archiveofourown.org/works/10672157", fic
    assert fic["status"] == "completed", fic

    sec_lit = FIXTURE.split("### 3.2 Published Literature")[1]
    books = literature.parse_lit_rows(sec_lit, "plan_to_read")
    assert len(books) == 1, books
    book = books[0]
    assert book["title"] == "The Left Hand of Darkness", book
    # Non-polled import shape: the source is disabled and the provider is
    # goodreads, so the work never enters the poll sweep.
    source = book["sources"][0]
    assert source["enabled"] is False, source
    assert source["provider"] == "goodreads", source
    assert book["library"]["status"] == "plan_to_read", book
    # The Goodreads id became the external id.
    assert source["ext_id"] == "18423824", source

    print("scripts/test_parsers.py: all checks passed")
    return 0


if __name__ == "__main__":
    sys.exit(main())
