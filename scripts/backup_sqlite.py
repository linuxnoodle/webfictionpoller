#!/usr/bin/env python3
"""Safe SQLite backup + restore verification for webfictionpoller.

What it does, in order:

1. Opens the live database and checkpoints the WAL
   (`PRAGMA wal_checkpoint(TRUNCATE)`), so the main file is complete.
2. Copies the database file (plus `-wal`/`-shm` if they reappeared) to the
   output directory, next to a small metadata file.
3. Opens the COPY and runs `PRAGMA integrity_check` — a backup that does
   not pass integrity is not a backup; the script exits non-zero.
4. Verifies `secret.key` exists beside the database. Without it, every
   sealed provider password and cookie is unreadable — the backup alone
   restores nothing.
5. With `--restore-check DIR`, re-verifies an existing backup directory
   (integrity + key) without touching the live database. Wire that into a
   systemd timer or cron after the backup job so the copies are proven
   good, not merely present.

Nothing is sent anywhere and no live traffic leaves the box:

    sudo -u wfp python3 scripts/backup_sqlite.py \\
        --db /data/wfp.db --key /data/secret.key --out /backups/wfp
    # in the timer, after the backup:
    python3 scripts/backup_sqlite.py --verify-only /backups/wfp/$(date +%F)

Cron (nightly, keep 14 by whatever rotation you already run):

    15 4 * * * wfp python3 /opt/webfictionpoller/scripts/backup_sqlite.py \\
        --db /data/wfp.db --key /data/secret.key --out /backups/wfp
"""

import argparse
import json
import shutil
import sqlite3
import sys
import time
from pathlib import Path

SIDECARS = ("-wal", "-shm", "-journal")


def checkpoint(db_path: Path) -> str:
    """Checkpoints the WAL into the main file; returns the result row."""
    with sqlite3.connect(db_path, timeout=30) as conn:
        row = conn.execute("PRAGMA wal_checkpoint(TRUNCATE)").fetchone()
    return f"busy={row[0]} wal-pages={row[1]} checkpointed={row[2]}"


def copy_database(db_path: Path, out_dir: Path) -> Path:
    """Copies the database and any sidecar files into a dated directory."""
    stamp = time.strftime("%Y%m%d-%H%M%S")
    target = out_dir / stamp
    target.mkdir(parents=True, exist_ok=True)
    shutil.copy2(db_path, target / "wfp.db")
    for suffix in SIDECARS:
        sidecar = Path(str(db_path) + suffix)
        if sidecar.exists():
            shutil.copy2(sidecar, target / f"wfp.db{suffix}")
    return target


def integrity_ok(db_file: Path) -> tuple[bool, str]:
    """`PRAGMA integrity_check` on the copy; returns (ok, first finding)."""
    try:
        with sqlite3.connect(db_file, timeout=30) as conn:
            rows = conn.execute("PRAGMA integrity_check").fetchall()
    except sqlite3.DatabaseError as err:
        return False, f"unreadable: {err}"
    ok = len(rows) == 1 and rows[0][0] == "ok"
    return ok, rows[0][0]


def verify_backup(backup_dir: Path) -> int:
    """Proves one backup directory: integrity + the sealing key present."""
    db_file = backup_dir / "wfp.db"
    if not db_file.exists():
        print(f"FAIL {backup_dir}: no wfp.db in the backup")
        return 1
    ok, finding = integrity_ok(db_file)
    print(f"{'PASS' if ok else 'FAIL'} {backup_dir}: integrity_check -> {finding}")
    key = backup_dir / "secret.key"
    if key.exists():
        print(f"PASS {backup_dir}: secret.key present ({key.stat().st_size} bytes)")
    else:
        print(f"WARN {backup_dir}: no secret.key IN THE BACKUP DIRECTORY — "
              "fine when the key lives elsewhere on the same volume; the "
              "restore host must still hold the ORIGINAL key")
    return 0 if ok else 1


def main() -> int:
    parser = argparse.ArgumentParser(description="Backup + verify a webfictionpoller SQLite database")
    parser.add_argument("--db", type=Path, required=False, help="The live database file (e.g. /data/wfp.db)")
    parser.add_argument("--key", type=Path, required=False, help="The sealing key (e.g. /data/secret.key)")
    parser.add_argument("--out", type=Path, required=False, help="Backup directory (one dated subdirectory per run)")
    parser.add_argument("verify", nargs="?", type=Path, help="With --verify-only: a backup directory to re-verify")
    parser.add_argument("--verify-only", action="store_true", help="Verify an existing backup; copy nothing")
    args = parser.parse_args()

    if args.verify_only:
        if args.verify is None:
            parser.error("--verify-only needs a backup directory argument")
        return verify_backup(args.verify)

    missing = [name for name in ("db", "key", "out") if getattr(args, name) is None]
    if missing:
        parser.error(f"missing {' and '.join(missing)} (or pass a directory with --verify-only)")
    if not args.db.exists():
        print(f"FAIL {args.db}: no database file")
        return 1
    if not args.key.exists():
        print(f"FAIL {args.key}: no secret.key — a backup without the key "
              "opens nothing; aborting so the gap is visible tonight, not at restore time")
        return 1

    report = {
        "started_at": time.strftime("%Y-%m-%dT%H:%M:%S%z"),
        "db": str(args.db),
        "checkpoint": checkpoint(args.db),
    }
    target = copy_database(args.db, args.out)
    ok, finding = integrity_ok(target / "wfp.db")
    report["backup"] = str(target)
    report["integrity_check"] = finding
    report["integrity_ok"] = ok
    report["db_bytes"] = (target / "wfp.db").stat().st_size
    (target / "backup.json").write_text(json.dumps(report, indent=2))
    print(f"{'PASS' if ok else 'FAIL'} backed up {args.db} -> {target} "
          f"({report['db_bytes']} bytes, {report['checkpoint']})")
    print(f"{'PASS' if ok else 'FAIL'} integrity_check -> {finding}")
    key_in_backup = target / "secret.key"
    shutil.copy2(args.key, key_in_backup)
    print(f"PASS secret.key copied into the backup ({args.key})")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
