#!/usr/bin/env python3
r"""One-time, explicit-ID cleanup of erroneous importer categories.

Dry-run is the default. The script never selects categories heuristically and
never deletes materials, files, tags, download events, or importer history.
It moves material links and source fallbacks to an existing "Other" category,
then deletes only the explicitly selected category rows.

Examples:
    python scripts/cleanup_import_categories.py --db /data/rustdepot.db --list
    python scripts/cleanup_import_categories.py --db /data/rustdepot.db \
        --category-id 41 --category-id 42
    python scripts/cleanup_import_categories.py --db /data/rustdepot.db \
        --category-id 41 --category-id 42 --apply

Stop the bot before --apply. A consistent backup is created first. Python 3.10+
and no third-party packages are required; the bot itself is not modified.
"""

from __future__ import annotations

import argparse
import sqlite3
import sys
from datetime import datetime, timezone
from pathlib import Path
from urllib.parse import quote

OTHER_ALIASES = frozenset(
    {
        "other",
        "other models",
        "другие",
        "другое",
        "другие модели",
        "прочее",
        "інші",
        "інше",
        "інші моделі",
    }
)
PROTECTED_FAMILY_NAMES = frozenset(
    {
        "chatgpt",
        "claude",
        "gemini",
        "glm",
        "deepseek",
        "qwen",
        "mistral",
        "grok",
        "kimi",
        "llama",
    }
)
PRESERVED_TABLES = (
    "materials",
    "media_files",
    "tags",
    "material_tags",
    "import_sources",
    "import_items",
    "import_item_files",
    "import_runs",
    "import_ai_usage",
    "download_events",
    "audit_log",
)


class CleanupError(RuntimeError):
    """A safe-cleanup validation or invariant failure."""


def is_other_name(name: str) -> bool:
    return name.strip().casefold() in OTHER_ALIASES


def is_protected_name(name: str) -> bool:
    return name.strip().casefold() in PROTECTED_FAMILY_NAMES or is_other_name(name)


def connect_db(path: Path, *, readonly: bool) -> sqlite3.Connection:
    if not path.is_file():
        raise CleanupError(f"database does not exist: {path}")
    if readonly:
        uri = "file:" + quote(path.resolve().as_posix(), safe="/:") + "?mode=ro"
        conn = sqlite3.connect(uri, uri=True, timeout=5)
    else:
        conn = sqlite3.connect(str(path), timeout=5)
    conn.row_factory = sqlite3.Row
    conn.isolation_level = None
    conn.execute("PRAGMA foreign_keys = ON")
    conn.execute("PRAGMA busy_timeout = 5000")
    if readonly:
        conn.execute("PRAGMA query_only = ON")
    return conn


def placeholders(values: list[int]) -> str:
    return ",".join("?" for _ in values)


def find_other(conn: sqlite3.Connection, other_id: int | None) -> sqlite3.Row:
    if other_id is not None:
        row = conn.execute("SELECT * FROM categories WHERE id = ?", (other_id,)).fetchone()
        if row is None:
            raise CleanupError(f"destination category {other_id} does not exist")
        if row["parent_id"] is not None or not is_other_name(row["name"]):
            raise CleanupError(
                f"destination {other_id} must be a root category named like 'Other'/'Другие'"
            )
        return row
    matches = [
        row
        for row in conn.execute("SELECT * FROM categories WHERE parent_id IS NULL ORDER BY id")
        if is_other_name(row["name"])
    ]
    if not matches:
        raise CleanupError("existing root category 'Other'/'Другие' was not found; nothing changed")
    if len(matches) > 1:
        ids = ", ".join(str(row["id"]) for row in matches)
        raise CleanupError(f"multiple 'Other' categories found ({ids}); pass --other-id")
    return matches[0]


def table_counts(conn: sqlite3.Connection) -> dict[str, int]:
    return {
        table: conn.execute(f"SELECT COUNT(*) FROM {table}").fetchone()[0]
        for table in PRESERVED_TABLES
    }


def prepare_plan(
    conn: sqlite3.Connection,
    category_ids: list[int],
    other_id: int | None,
    reparent_children: bool,
) -> dict[str, object]:
    ids = list(dict.fromkeys(category_ids))
    if not ids:
        raise CleanupError("at least one explicit --category-id is required")
    other = find_other(conn, other_id)
    if other["id"] in ids:
        raise CleanupError("the destination 'Other' category is protected and cannot be deleted")
    marks = placeholders(ids)
    rows = list(
        conn.execute(
            "SELECT c.*, "
            "(SELECT COUNT(*) FROM material_categories mc WHERE mc.category_id = c.id) AS material_links, "
            "(SELECT COUNT(*) FROM categories ch WHERE ch.parent_id = c.id) AS child_count "
            f"FROM categories c WHERE c.id IN ({marks}) ORDER BY c.id",
            ids,
        )
    )
    found = {row["id"] for row in rows}
    missing = [category_id for category_id in ids if category_id not in found]
    if missing:
        raise CleanupError(f"categories do not exist: {missing}")
    for row in rows:
        if is_protected_name(row["name"]):
            raise CleanupError(
                f"category {row['id']} ({row['name']}) is protected; refusing to delete it"
            )
    children = list(
        conn.execute(
            f"SELECT * FROM categories WHERE parent_id IN ({marks}) ORDER BY id", ids
        )
    )
    if children and not reparent_children:
        raise CleanupError(
            "selected categories have children; review them and rerun with "
            "--reparent-children to move those children under 'Other'"
        )
    material_ids = [
        row[0]
        for row in conn.execute(
            "SELECT DISTINCT material_id FROM material_categories "
            f"WHERE category_id IN ({marks}) ORDER BY material_id",
            ids,
        )
    ]
    fallback_count = conn.execute(
        f"SELECT COUNT(*) FROM import_sources WHERE fallback_category_id IN ({marks})", ids
    ).fetchone()[0]
    unaffected_links = [
        tuple(row)
        for row in conn.execute(
            "SELECT material_id, category_id, status_id FROM material_categories "
            f"WHERE category_id NOT IN ({marks}) "
            "ORDER BY material_id, category_id",
            ids,
        )
    ]
    return {
        "ids": ids,
        "other": other,
        "categories": rows,
        "children": children,
        "material_ids": material_ids,
        "fallback_count": fallback_count,
        "unaffected_links": unaffected_links,
        "counts": table_counts(conn),
        "category_count": conn.execute("SELECT COUNT(*) FROM categories").fetchone()[0],
    }


def plan_signature(plan: dict[str, object]) -> tuple[object, ...]:
    return (
        plan["other"]["id"],
        tuple(plan["ids"]),
        tuple(plan["material_ids"]),
        tuple(row["id"] for row in plan["children"]),
        plan["fallback_count"],
        tuple(sorted(plan["counts"].items())),
        plan["category_count"],
    )


def print_list(conn: sqlite3.Connection) -> None:
    print("Categories (read-only; nothing is selected automatically):")
    rows = conn.execute(
        "SELECT c.*, "
        "(SELECT COUNT(*) FROM material_categories mc WHERE mc.category_id = c.id) AS materials, "
        "(SELECT COUNT(*) FROM categories ch WHERE ch.parent_id = c.id) AS children "
        "FROM categories c ORDER BY c.position, c.id"
    )
    for row in rows:
        protection = "protected" if is_protected_name(row["name"]) else "explicit-id required"
        print(
            f"  id={row['id']} parent={row['parent_id']} materials={row['materials']} "
            f"children={row['children']} {protection} name={row['name']}"
        )
    print("Dry-run a selection with --category-id ID; apply only after reviewing it.")


def print_plan(plan: dict[str, object], db_path: Path, *, dry_run: bool) -> None:
    other = plan["other"]
    print("DRY-RUN: no changes will be written." if dry_run else "Cleanup plan:")
    print(f"Database: {db_path}")
    print(f"Destination: {other['name']} (id={other['id']})")
    for row in plan["categories"]:
        print(
            f"  select id={row['id']} parent={row['parent_id']} "
            f"materials={row['material_links']} children={row['child_count']} name={row['name']}"
        )
    print(f"Affected materials: {len(plan['material_ids'])}")
    print(f"Import source fallbacks to move: {plan['fallback_count']}")
    print(f"Children to move under destination: {len(plan['children'])}")
    counts = plan["counts"]
    print(
        "Preserved rows: "
        + ", ".join(
            f"{table}={counts[table]}"
            for table in (
                "materials",
                "media_files",
                "import_items",
                "import_item_files",
                "import_runs",
                "download_events",
            )
        )
    )


def default_backup_path(db_path: Path) -> Path:
    stamp = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    return db_path.with_name(f"{db_path.name}.pre-category-cleanup-{stamp}.bak")


def create_backup(conn: sqlite3.Connection, db_path: Path, requested: Path | None) -> Path:
    backup = (requested or default_backup_path(db_path)).expanduser().resolve()
    if backup == db_path.resolve():
        raise CleanupError("backup path must differ from the database path")
    if backup.exists():
        raise CleanupError(f"backup already exists: {backup}")
    backup.parent.mkdir(parents=True, exist_ok=True)
    destination = sqlite3.connect(str(backup))
    try:
        conn.backup(destination)
        destination.close()
    except Exception:
        destination.close()
        backup.unlink(missing_ok=True)
        raise
    return backup


def build_search_index(conn: sqlite3.Connection, material_id: int) -> str:
    material = conn.execute(
        "SELECT title, description, version FROM materials WHERE id = ?", (material_id,)
    ).fetchone()
    if material is None:
        raise CleanupError(f"material {material_id} disappeared during cleanup")
    parts = [material["title"].lower(), material["description"].lower()]
    if material["version"] is not None:
        parts.append(material["version"].lower())
    parts.extend(
        row[0].lower()
        for row in conn.execute(
            "SELECT t.name FROM material_tags mt JOIN tags t ON t.id = mt.tag_id "
            "WHERE mt.material_id = ? ORDER BY t.name",
            (material_id,),
        )
    )
    parts.extend(
        row[0].lower()
        for row in conn.execute(
            "SELECT c.name FROM material_categories mc JOIN categories c ON c.id = mc.category_id "
            "WHERE mc.material_id = ? ORDER BY c.position, c.id",
            (material_id,),
        )
    )
    return " ".join(part for part in parts if part.strip())


def verify_invariants(conn: sqlite3.Connection, plan: dict[str, object]) -> None:
    ids = plan["ids"]
    marks = placeholders(ids)
    for table, expected in plan["counts"].items():
        actual = conn.execute(f"SELECT COUNT(*) FROM {table}").fetchone()[0]
        if actual != expected:
            raise CleanupError(f"preservation invariant failed for {table}: {expected} != {actual}")
    expected_categories = plan["category_count"] - len(ids)
    actual_categories = conn.execute("SELECT COUNT(*) FROM categories").fetchone()[0]
    if actual_categories != expected_categories:
        raise CleanupError("category-count invariant failed")
    if conn.execute(
        f"SELECT 1 FROM material_categories WHERE category_id IN ({marks}) LIMIT 1", ids
    ).fetchone():
        raise CleanupError("a deleted category still has material links")
    if conn.execute(
        f"SELECT 1 FROM import_sources WHERE fallback_category_id IN ({marks}) LIMIT 1", ids
    ).fetchone():
        raise CleanupError("a deleted category is still an import-source fallback")
    remaining_links = {
        tuple(row)
        for row in conn.execute(
            "SELECT material_id, category_id, status_id FROM material_categories "
            f"WHERE category_id NOT IN ({marks}) ORDER BY material_id, category_id",
            ids,
        )
    }
    previous_links = set(plan["unaffected_links"])
    missing_links = previous_links - remaining_links
    added_links = remaining_links - previous_links
    other_id = plan["other"]["id"]
    affected = set(plan["material_ids"])
    if missing_links or any(
        row[0] not in affected or row[1] != other_id for row in added_links
    ):
        raise CleanupError("an unrelated material/category link changed")
    for material_id in plan["material_ids"]:
        if not conn.execute(
            "SELECT 1 FROM material_categories WHERE material_id = ? AND category_id = ?",
            (material_id, other_id),
        ).fetchone():
            raise CleanupError(f"material {material_id} was not moved to 'Other'")
    violation = conn.execute("PRAGMA foreign_key_check").fetchone()
    if violation is not None:
        raise CleanupError(f"foreign-key check failed: {tuple(violation)}")


def run_apply(
    conn: sqlite3.Connection,
    db_path: Path,
    category_ids: list[int],
    other_id: int | None,
    reparent_children: bool,
    backup_arg: Path | None,
) -> None:
    initial = prepare_plan(conn, category_ids, other_id, reparent_children)
    backup = create_backup(conn, db_path, backup_arg)
    try:
        conn.execute("BEGIN IMMEDIATE")
        plan = prepare_plan(conn, category_ids, other_id, reparent_children)
        if plan_signature(plan) != plan_signature(initial):
            raise CleanupError("database changed while the backup was created; retry the cleanup")
        ids = plan["ids"]
        other_id = plan["other"]["id"]
        marks = placeholders(ids)
        conn.execute(
            f"UPDATE import_sources SET fallback_category_id = ? "
            f"WHERE fallback_category_id IN ({marks})",
            [other_id, *ids],
        )
        # An existing destination link wins (INSERT OR IGNORE). Otherwise keep
        # the source override only when all non-NULL overrides agree; conflicting
        # verification results become NULL rather than picking a silent winner.
        conn.execute(
            "INSERT OR IGNORE INTO material_categories (material_id, category_id, status_id) "
            "SELECT material_id, ?, "
            "CASE WHEN COUNT(DISTINCT status_id) = 1 THEN MIN(status_id) ELSE NULL END "
            "FROM material_categories "
            f"WHERE category_id IN ({marks}) GROUP BY material_id",
            [other_id, *ids],
        )
        conn.execute(f"DELETE FROM material_categories WHERE category_id IN ({marks})", ids)
        if plan["children"]:
            conn.execute(
                f"UPDATE categories SET parent_id = ?, updated_at = ? "
                f"WHERE parent_id IN ({marks})",
                [other_id, int(datetime.now(timezone.utc).timestamp()), *ids],
            )
        conn.execute(f"DELETE FROM categories WHERE id IN ({marks})", ids)
        for material_id in plan["material_ids"]:
            conn.execute(
                "UPDATE materials SET search_index = ? WHERE id = ?",
                (build_search_index(conn, material_id), material_id),
            )
        verify_invariants(conn, plan)
        conn.execute("COMMIT")
    except Exception:
        if conn.in_transaction:
            conn.execute("ROLLBACK")
        raise
    print(f"APPLIED: backup created at {backup}")
    print(f"Deleted only explicit category ids: {plan['ids']}")
    print(
        f"Moved {len(plan['material_ids'])} material(s) and "
        f"{plan['fallback_count']} source fallback(s) to '{plan['other']['name']}'"
    )
    print(f"Reparented {len(plan['children'])} child categories; no materials were deleted")
    print("Preservation and foreign-key invariants verified before COMMIT")


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("--db", required=True, type=Path, help="path to rustdepot.db")
    parser.add_argument(
        "--category-id",
        action="append",
        type=int,
        default=[],
        help="explicit category id to clean; repeat for multiple categories",
    )
    parser.add_argument("--other-id", type=int, help="disambiguate the root 'Other' category")
    parser.add_argument("--list", action="store_true", dest="list_categories", help="list categories read-only")
    parser.add_argument("--apply", action="store_true", help="apply the reviewed plan (default is dry-run)")
    parser.add_argument("--backup", type=Path, help="backup path for --apply (default: timestamped beside DB)")
    parser.add_argument(
        "--reparent-children",
        action="store_true",
        help="allow selected parents; move their children under 'Other'",
    )
    return parser


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    if args.list_categories and (args.apply or args.category_id or args.backup or args.reparent_children):
        parser.error("--list cannot be combined with cleanup options")
    if not args.list_categories and not args.category_id:
        parser.error("pass --list or at least one explicit --category-id")
    if args.backup and not args.apply:
        parser.error("--backup requires --apply")
    for stream in (sys.stdout, sys.stderr):
        if hasattr(stream, "reconfigure"):
            stream.reconfigure(encoding="utf-8")
    conn: sqlite3.Connection | None = None
    try:
        db_path = args.db.expanduser().resolve()
        conn = connect_db(db_path, readonly=not args.apply)
        if args.list_categories:
            print_list(conn)
            return 0
        if not args.apply:
            plan = prepare_plan(conn, args.category_id, args.other_id, args.reparent_children)
            print_plan(plan, db_path, dry_run=True)
            return 0
        run_apply(
            conn,
            db_path,
            args.category_id,
            args.other_id,
            args.reparent_children,
            args.backup,
        )
        return 0
    except (CleanupError, sqlite3.Error, OSError) as error:
        print(f"ERROR: {error}", file=sys.stderr)
        return 2
    finally:
        if conn is not None:
            conn.close()


if __name__ == "__main__":
    raise SystemExit(main())
