#!/usr/bin/env python3
"""Import published literature (and remaining non-polled fics) from Reading Tracker.md via /api/v2/import/backup."""

import argparse
import json
import re
import time
import urllib.request
from pathlib import Path
from urllib.parse import urlparse

# Paths come from the arguments (or the environment); nothing is hardcoded.
DEFAULT_TRACKER = Path(
    __import__("os").environ.get("WFP_TRACKER", "~/school/readings/Reading Tracker.md")
).expanduser()
DEFAULT_CREDS = Path(
    __import__("os").environ.get("WFP_CREDS", "~/.secrets/webfictionpoller.json")
).expanduser()
SUPPORTED_HOSTS = {
    "archiveofourown.org",
    "www.archiveofourown.org",
    "fanfiction.net",
    "www.fanfiction.net",
    "forums.spacebattles.com",
}


def parse_lit_rows(section_text: str, status: str) -> list[dict]:
    entries = []
    for line in section_text.splitlines():
        if not line.startswith("|"):
            continue
        protected = re.sub(r"\[\[([^\]]+)\]\]", lambda m: "[[" + m.group(1).replace("|", "\x00") + "]]", line)
        cols = [c.strip().replace("\x00", "|") for c in protected.strip("|").split("|")]
        if len(cols) < 7 or cols[0] in ("#", ":-:") or cols[0].startswith("-"):
            continue
        m_title = re.search(r"\[\[[^|\]]+\\?\|([^\]]+)\]\]", cols[1])
        title = m_title.group(1).strip() if m_title else cols[1]
        author = cols[2]
        fmt = cols[3]
        pages = cols[4]
        priority = cols[5]
        link_cell = cols[-1]
        m_url = re.search(r"\((https?://[^)]+)\)", link_cell)
        m_gr = re.search(r"\[([0-9.]+/5)\]", link_cell)
        if not m_url:
            continue
        url = m_url.group(1).strip()
        gr_rating = m_gr.group(1) if m_gr else ""
        # Extract Goodreads numeric ID if present
        m_gid = re.search(r"/book/show/(\d+)", url)
        ext_id = m_gid.group(1) if m_gid else re.sub(r"[^a-zA-Z0-9_-]+", "-", title.lower()).strip("-")
        notes_parts = [f"Format: {fmt}", f"Pages: {pages}", f"Priority: {priority}"]
        if gr_rating:
            notes_parts.append(f"Goodreads: {gr_rating}")
        entries.append({
            "title": title,
            "author": author,
            "description": f"{fmt} ({pages} pages) — {priority}",
            "kind": "text",
            "publish_status": "completed",
            "legacy": None,
            "sources": [{
                "provider": "goodreads",
                "ext_id": ext_id,
                "url": url,
                "is_primary": True,
                "enabled": False,
                "priority": 100,
            }],
            "library": {
                "status": status,
                "rating": -1.0,
                "notes": " | ".join(notes_parts),
                "archive_policy": "none",
                "pinned": False,
            },
            "chapters": [],
        })
    return entries


def parse_nonstandard_fics(section_text: str, status: str) -> list[dict]:
    entries = []
    for line in section_text.splitlines():
        if not line.startswith("|"):
            continue
        protected = re.sub(r"\[\[([^\]]+)\]\]", lambda m: "[[" + m.group(1).replace("|", "\x00") + "]]", line)
        cols = [c.strip().replace("\x00", "|") for c in protected.strip("|").split("|")]
        if len(cols) < 7 or cols[0] in ("#", ":-:") or cols[0].startswith("-"):
            continue
        m_title = re.search(r"\[\[[^|\]]+\\?\|([^\]]+)\]\]", cols[1])
        title = m_title.group(1).strip() if m_title else cols[1]
        author = cols[2]
        pairing = cols[3]
        words = cols[4]
        chapters = cols[5]
        link_cell = cols[-1]
        m_url = re.search(r"\((https?://[^)]+)\)", link_cell)
        if not m_url:
            continue
        url = m_url.group(1).strip()
        host = urlparse(url).netloc.lower()
        if host in SUPPORTED_HOSTS or "goodreads.com" in host:
            continue
        provider = host.replace("www.", "").split(".")[0]
        ext_id = re.sub(r"[^a-zA-Z0-9_-]+", "-", title.lower()).strip("-")
        entries.append({
            "title": title,
            "author": author,
            "description": f"Pairing: {pairing} | {words} words | {chapters} chapters",
            "kind": "text",
            "publish_status": "completed",
            "legacy": None,
            "sources": [{
                "provider": provider,
                "ext_id": ext_id,
                "url": url,
                "is_primary": True,
                "enabled": False,
                "priority": 100,
            }],
            "library": {
                "status": status,
                "rating": -1.0,
                "notes": f"Author: {author} | Pairing: {pairing} | Words: {words} | Chapters: {chapters}",
                "archive_policy": "none",
                "pinned": False,
            },
            "chapters": [],
        })
    return entries


def main() -> int:
    parser = argparse.ArgumentParser(description="Import published literature via /api/v2/import/backup")
    parser.add_argument("--tracker", type=Path, default=DEFAULT_TRACKER, help="The Reading Tracker.md to read")
    parser.add_argument("--creds", type=Path, default=DEFAULT_CREDS, help="JSON file with 'url' and 'token'")
    parser.add_argument("--dry-run", action="store_true", help="Build the backup document and report; send nothing")
    args = parser.parse_args()

    text = args.tracker.read_text(encoding="utf-8")
    sec1 = text.split("## 1. Completed Works")[1].split("## 2. In-Progress Readings")[0]
    sec2 = text.split("## 2. In-Progress Readings")[1].split("## 3. To Be Read")[0]
    sec3_1 = text.split("### 3.1 Fanfiction & Serialized Fiction Queue")[1].split("### 3.2 Published Literature")[0]
    sec3_2 = text.split("### 3.2 Published Literature")[1].split("### 3.3 Emma Watson Curated Collection")[0]
    sec3_3 = text.split("### 3.3 Emma Watson Curated Collection")[1].split("## 4. Reading History Backlog")[0]

    # For Whom the Bell Tolls (in-progress)
    bell_tolls = {
        "title": "For Whom the Bell Tolls",
        "author": "Ernest Hemingway",
        "description": "Novel (~174,000 words) — Active Read",
        "kind": "text",
        "publish_status": "completed",
        "legacy": None,
        "sources": [{
            "provider": "goodreads",
            "ext_id": "46170",
            "url": "https://www.goodreads.com/book/show/46170.For_Whom_the_Bell_Tolls",
            "is_primary": True,
            "enabled": False,
            "priority": 100,
        }],
        "library": {
            "status": "reading",
            "rating": -1.0,
            "notes": "Format: Novel | Words: ~174,000 | Chapters: 43/43 | Goodreads: 3.99/5",
            "archive_policy": "none",
            "pinned": False,
        },
        "chapters": [],
    }

    works = (
        [bell_tolls]
        + parse_lit_rows(sec3_2, "plan_to_read")
        + parse_lit_rows(sec3_3, "plan_to_read")
        + parse_nonstandard_fics(sec1, "completed")
        + parse_nonstandard_fics(sec3_1, "plan_to_read")
    )
    print(f"Prepared {len(works)} works for backup import")
    if args.dry_run:
        for w in works[:10]:
            print(f"  - {w['title']} — {w['sources'][0]['provider']} ({w['library']['status']})")
        print("dry-run: nothing was sent")
        return 0

    creds = json.loads(args.creds.read_text())
    base = creds["url"].rstrip("/")
    token = creds["token"]

    backup = {
        "version": 2,
        "exported_at": int(time.time() * 1_000_000),
        "works": works,
        "settings": [],
    }
    req = urllib.request.Request(
        f"{base}/api/v2/import/backup",
        data=json.dumps(backup).encode("utf-8"),
        headers={
            "Authorization": f"Bearer {token}",
            "Content-Type": "application/json",
            "User-Agent": "wfp-lit-import/1.0",
        },
        method="POST",
    )
    with urllib.request.urlopen(req, timeout=30) as resp:
        print("Import response:", resp.status, resp.read().decode("utf-8"))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
