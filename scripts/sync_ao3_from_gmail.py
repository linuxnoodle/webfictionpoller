#!/usr/bin/env python3
"""Sync AO3 email notifications from Gmail into webfictionpoller."""

import argparse
import json
import re
import subprocess
import time
import urllib.error
import urllib.request
from pathlib import Path

# Credentials and state live outside this repository; nothing is hardcoded.
# Pass --creds/--state, or set WFP_URL/WFP_TOKEN to skip the creds file.
DEFAULT_CREDS = Path(
    __import__("os").environ.get("WFP_CREDS", "~/.secrets/webfictionpoller.json")
).expanduser()
DEFAULT_STATE = Path(
    __import__("os").environ.get("WFP_STATE", "~/.secrets/ao3_gmail_sync_state.json")
).expanduser()


def api_request(base: str, token: str, method: str, path: str, body: dict | None = None) -> tuple[int, dict]:
    data = json.dumps(body).encode() if body is not None else None
    headers = {
        "Authorization": f"Bearer {token}",
        "User-Agent": "wfp-ao3-email-sync/1.0",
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


def fetch_ao3_emails(query: str, max_results: int) -> str:
    res = subprocess.run(
        ["gmail", "readonly", "read", query, "--max", str(max_results)],
        capture_output=True,
        text=True,
        check=True,
    )
    return res.stdout


def parse_ao3_notifications(raw_text: str) -> list[dict]:
    items = []
    for msg in raw_text.split("--- Message ")[1:]:
        m_title = re.search(r'posted (?:a new chapter of|a new work) "(.+?)"', msg)
        m_url = re.search(r"https://archiveofourown\.org/works/(\d+)", msg)
        m_ch = re.search(r"Chapters:\s*([^\r\n]+)", msg)
        m_date = re.search(r"Date:\s*([^\r\n]+)", msg)
        if not m_url:
            continue
        work_id = m_url.group(1)
        items.append({
            "ao3_id": work_id,
            "url": f"https://archiveofourown.org/works/{work_id}",
            "title": m_title.group(1) if m_title else f"AO3 Work {work_id}",
            "chapters": m_ch.group(1).strip() if m_ch else "",
            "date": m_date.group(1).strip() if m_date else "",
        })
    return items


def main() -> int:
    parser = argparse.ArgumentParser(description="Sync AO3 subscription emails from Gmail to webfictionpoller")
    parser.add_argument("--query", default="from:archiveofourown.org newer_than:7d", help="Gmail search query")
    parser.add_argument("--max", type=int, default=50, help="Max emails to inspect")
    parser.add_argument("--creds", type=Path, default=DEFAULT_CREDS, help="JSON file with 'url' and 'token'")
    parser.add_argument("--state", type=Path, default=DEFAULT_STATE, help="Where the sync report is written")
    parser.add_argument("--dry-run", action="store_true", help="Parse the emails and report; call nothing")
    args = parser.parse_args()

    if args.dry_run:
        raw = fetch_ao3_emails(args.query, args.max)
        notifs = parse_ao3_notifications(raw)
        by_ao3: dict[str, dict] = {}
        for n in notifs:
            by_ao3.setdefault(n["ao3_id"], n)
        print(f"dry-run: {len(by_ao3)} distinct AO3 works found in {args.max} emails")
        for ao3_id, info in list(by_ao3.items())[:10]:
            print(f"  - {info['title']} ({info['url']}) chapters={info['chapters']!r}")
        return 0

    creds = json.loads(args.creds.read_text())
    base = creds["url"].rstrip("/")
    token = creds["token"]

    raw = fetch_ao3_emails(args.query, args.max)
    notifs = parse_ao3_notifications(raw)
    # Deduplicate by ao3_id, keeping the latest (first seen in Gmail order)
    by_ao3: dict[str, dict] = {}
    for n in notifs:
        by_ao3.setdefault(n["ao3_id"], n)

    added = 0
    already = 0
    for ao3_id, info in by_ao3.items():
        code, resp = api_request(base, token, "POST", "/api/v2/library", {
            "url": info["url"],
            "title": info["title"],
        })
        if code == 202:
            job_id = resp.get("job_id")
            for _ in range(15):
                _, jresp = api_request(base, token, "GET", f"/api/v2/jobs/{job_id}")
                if jresp.get("finished"):
                    break
                time.sleep(0.1)
            # Get work_id and mark new subscribed works as plan_to_read
            c2, r2 = api_request(base, token, "POST", "/api/v2/library", {
                "url": info["url"],
                "title": info["title"],
            })
            if c2 == 409:
                wid = (r2.get("error") or {}).get("details", {}).get("work_id")
                if wid is not None:
                    api_request(base, token, "POST", f"/api/v2/works/{wid}/status", {"status": "plan_to_read"})
            added += 1
        elif code == 409:
            already += 1

    # Trigger a poll sweep if any new or updated notifications were seen
    if by_ao3:
        api_request(base, token, "POST", "/api/v2/poll", {})

    args.state.write_text(json.dumps({
        "last_sync": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "checked_works": len(by_ao3),
        "added": added,
        "already_tracked": already,
    }, indent=2))
    print(f"AO3 Gmail sync complete: {len(by_ao3)} distinct works in emails, added={added}, already_tracked={already}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
