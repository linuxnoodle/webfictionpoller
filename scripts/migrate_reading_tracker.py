#!/usr/bin/env python3
"""Migrate fanfiction entries from Obsidian Reading Tracker.md to webfictionpoller."""

import argparse
import json
import re
import sys
import time
import urllib.error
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


def api_request(base: str, token: str, method: str, path: str, body: dict | None = None) -> tuple[int, dict]:
    data = json.dumps(body).encode() if body is not None else None
    headers = {
        "Authorization": f"Bearer {token}",
        "User-Agent": "wfp-migrate/1.0",
    }
    if data is not None:
        headers["Content-Type"] = "application/json"
    req = urllib.request.Request(f"{base}{path}", data=data, headers=headers, method=method)
    try:
        with urllib.request.urlopen(req, timeout=20) as resp:
            raw = resp.read().decode("utf-8")
            return resp.status, json.loads(raw) if raw else {}
    except urllib.error.HTTPError as e:
        raw = e.read().decode("utf-8", errors="replace")
        try:
            return e.code, json.loads(raw)
        except json.JSONDecodeError:
            return e.code, {"raw": raw}


def parse_table_rows(section_text: str, status: str) -> list[dict]:
    entries = []
    for line in section_text.splitlines():
        if not line.startswith("|"):
            continue
        protected = re.sub(r"\[\[([^\]]+)\]\]", lambda m: "[[" + m.group(1).replace("|", "\x00") + "]]", line)
        cols = [c.strip().replace("\x00", "|") for c in protected.strip("|").split("|")]
        if len(cols) < 7:
            continue
        if cols[0] in ("#", ":-:") or cols[0].startswith("-"):
            continue
        # Title is in col 1: [[path|Title]] or [[path\|Title]]
        title_cell = cols[1]
        m_title = re.search(r"\[\[[^|\]]+\\?\|([^\]]+)\]\]", title_cell)
        title = m_title.group(1).strip() if m_title else title_cell
        author = cols[2]
        pairing = cols[3]
        words = cols[4]
        chapters = cols[5]
        link_cell = cols[-1]
        m_url = re.search(r"\((https?://[^)]+)\)", link_cell)
        if not m_url:
            continue
        url = m_url.group(1).strip()
        priority = cols[6] if status == "plan_to_read" and len(cols) >= 8 else ""
        entries.append({
            "title": title,
            "author": author,
            "pairing": pairing,
            "words": words,
            "chapters": chapters,
            "priority": priority,
            "status": status,
            "url": url,
        })
    return entries


def get_all_works_map(base: str, token: str) -> dict[str, int]:
    """Return mapping of normalized source url -> work_id."""
    by_url: dict[str, int] = {}
    cursor = None
    while True:
        q = "?limit=200" + (f"&cursor={cursor}" if cursor else "")
        code, resp = api_request(base, token, "GET", f"/api/v2/library{q}")
        if code != 200:
            break
        for item in resp.get("items", []):
            src = item.get("source") or {}
            lib = item.get("library") or {}
            wid = lib.get("work_id")
            if wid and src.get("url"):
                by_url[src["url"].rstrip("/")] = wid
        if not resp.get("has_more"):
            break
        cursor = resp.get("next_cursor")
    return by_url


def main() -> int:
    parser = argparse.ArgumentParser(description="Migrate Reading Tracker.md serials into webfictionpoller")
    parser.add_argument("--tracker", type=Path, default=DEFAULT_TRACKER, help="The Reading Tracker.md to read")
    parser.add_argument("--creds", type=Path, default=DEFAULT_CREDS, help="JSON file with 'url' and 'token'")
    parser.add_argument("--dry-run", action="store_true", help="Parse and report; call nothing")
    args = parser.parse_args()

    if args.dry_run:
        text = args.tracker.read_text(encoding="utf-8")
        sec1 = text.split("## 1. Completed Works")[1].split("## 2. In-Progress Readings")[0]
        sec2 = text.split("## 2. In-Progress Readings")[1].split("## 3. To Be Read")[0]
        sec3 = text.split("### 3.1 Fanfiction & Serialized Fiction Queue")[1].split("### 3.2 Published Literature")[0]
        entries = (
            parse_table_rows(sec1, "completed")
            + parse_table_rows(sec2, "reading")
            + parse_table_rows(sec3, "plan_to_read")
        )
        print(f"dry-run: {len(entries)} entries parsed")
        for e in entries[:10]:
            host = urlparse(e["url"]).netloc.lower()
            flag = "ok" if host in SUPPORTED_HOSTS else "skip (unsupported host)"
            print(f"  - [{e['status']}] {e['title']} — {e['url']} ({flag})")
        return 0

    creds = json.loads(args.creds.read_text())
    base = creds["url"].rstrip("/")
    token = creds["token"]

    text = args.tracker.read_text(encoding="utf-8")
    sec1 = text.split("## 1. Completed Works")[1].split("## 2. In-Progress Readings")[0]
    sec2 = text.split("## 2. In-Progress Readings")[1].split("## 3. To Be Read")[0]
    sec3 = text.split("### 3.1 Fanfiction & Serialized Fiction Queue")[1].split("### 3.2 Published Literature")[0]

    entries = (
        parse_table_rows(sec1, "completed")
        + parse_table_rows(sec2, "reading")
        + parse_table_rows(sec3, "plan_to_read")
    )
    print(f"Parsed {len(entries)} total entries from Reading Tracker.md")

    existing_by_url = get_all_works_map(base, token)
    migrated = 0
    already = 0
    skipped = []
    failed = []

    for e in entries:
        host = urlparse(e["url"]).netloc.lower()
        if host not in SUPPORTED_HOSTS:
            skipped.append((e["title"], e["url"]))
            continue

        code, resp = api_request(base, token, "POST", "/api/v2/library", {
            "url": e["url"],
            "title": e["title"],
        })
        work_id = None
        if code == 202:
            job_id = resp.get("job_id")
            # Wait briefly for track_source job to create work_id
            for _ in range(15):
                _, jresp = api_request(base, token, "GET", f"/api/v2/jobs/{job_id}")
                if jresp.get("finished"):
                    break
                time.sleep(0.1)
            migrated += 1
        elif code == 409:
            work_id = (resp.get("error") or {}).get("details", {}).get("work_id")
            already += 1
        else:
            failed.append((e["title"], e["url"], code, resp))
            continue

        # Refresh map if needed to get work_id
        if work_id is None:
            # Re-post or query library; easiest: POST again returns 409 with work_id!
            c2, r2 = api_request(base, token, "POST", "/api/v2/library", {
                "url": e["url"],
                "title": e["title"],
            })
            if c2 == 409:
                work_id = (r2.get("error") or {}).get("details", {}).get("work_id")

        if work_id is not None:
            api_request(base, token, "POST", f"/api/v2/works/{work_id}/status", {"status": e["status"]})
            note_parts = [f"Author: {e['author']}", f"Pairing: {e['pairing']}", f"Words: {e['words']}", f"Chapters: {e['chapters']}"]
            if e["priority"]:
                note_parts.append(f"Priority: {e['priority']}")
            api_request(base, token, "POST", f"/api/v2/works/{work_id}/notes", {"notes": " | ".join(note_parts)})

    print(f"Migration complete: newly added={migrated}, already tracked={already}, skipped unsupported={len(skipped)}, failed={len(failed)}")
    if skipped:
        print("Skipped (unsupported host):")
        for t, u in skipped:
            print(f"  - {t}: {u}")
    if failed:
        print("Failed:")
        for item in failed:
            print(" ", item)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
