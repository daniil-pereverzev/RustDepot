from __future__ import annotations

import contextlib
import importlib.util
import io
import sqlite3
import tempfile
import unittest
from pathlib import Path

SPEC = importlib.util.spec_from_file_location(
    "cleanup_import_categories", Path(__file__).with_name("cleanup_import_categories.py")
)
assert SPEC is not None and SPEC.loader is not None
cleanup = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(cleanup)

MIGRATIONS = Path(__file__).resolve().parents[1] / "migrations"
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


class CleanupImportCategoriesTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temp = tempfile.TemporaryDirectory()
        self.root = Path(self.temp.name)
        self.db_path = self.root / "rustdepot.db"
        conn = self.connect()
        for migration in sorted(MIGRATIONS.glob("*.sql")):
            conn.executescript(migration.read_text(encoding="utf-8"))
        conn.commit()
        conn.close()

    def tearDown(self) -> None:
        self.temp.cleanup()

    def connect(self) -> sqlite3.Connection:
        conn = sqlite3.connect(self.db_path)
        conn.row_factory = sqlite3.Row
        conn.execute("PRAGMA foreign_keys = ON")
        return conn

    def run_cli(self, *args: str) -> tuple[int, str, str]:
        stdout = io.StringIO()
        stderr = io.StringIO()
        with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
            try:
                rc = cleanup.main(list(args))
            except SystemExit as error:
                rc = int(error.code)
        return rc, stdout.getvalue(), stderr.getvalue()

    def category(self, conn: sqlite3.Connection, name: str, parent: int | None = None) -> int:
        cursor = conn.execute(
            "INSERT INTO categories (parent_id, name, description, position, created_at, updated_at) "
            "VALUES (?, ?, '', 0, 0, 0)",
            (parent, name),
        )
        return int(cursor.lastrowid)

    def status(self, conn: sqlite3.Connection, name: str) -> int:
        cursor = conn.execute(
            "INSERT INTO statuses (name, position, created_at) VALUES (?, 0, 0)", (name,)
        )
        return int(cursor.lastrowid)

    def material(self, conn: sqlite3.Connection, title: str = "Material") -> int:
        cursor = conn.execute(
            "INSERT INTO materials "
            "(title, description, version, status_id, is_published, published_at, downloads, "
            "search_index, created_at, updated_at) VALUES (?, 'Description', NULL, NULL, 1, 0, 0, '', 0, 0)",
            (title,),
        )
        return int(cursor.lastrowid)

    def link(self, conn: sqlite3.Connection, material: int, category: int, status: int | None = None) -> None:
        conn.execute(
            "INSERT INTO material_categories (material_id, category_id, status_id) VALUES (?, ?, ?)",
            (material, category, status),
        )

    def add_file_and_history(self, conn: sqlite3.Connection, material: int, fallback: int) -> None:
        conn.execute(
            "INSERT INTO media_files "
            "(material_id, file_id, file_unique_id, file_name, mime_type, size_bytes, kind, position, created_at) "
            "VALUES (?, 'telegram-file', 'unique-file', 'prompt.txt', 'text/plain', 12, 'document', 0, 0)",
            (material,),
        )
        source = conn.execute(
            "INSERT INTO import_sources (chat_id, fallback_category_id, created_at, updated_at) "
            "VALUES (-100, ?, 0, 0)",
            (fallback,),
        ).lastrowid
        item = conn.execute(
            "INSERT INTO import_items (source_id, source_message_id, material_id, created_at) "
            "VALUES (?, 55, ?, 0)",
            (source, material),
        ).lastrowid
        conn.execute(
            "INSERT INTO import_item_files (item_id, sha256, created_at) VALUES (?, 'abc', 0)",
            (item,),
        )
        conn.execute(
            "INSERT INTO import_runs (source_id, started_at) VALUES (?, 0)", (source,)
        )

    def counts(self, conn: sqlite3.Connection) -> dict[str, int]:
        return {
            table: conn.execute(f"SELECT COUNT(*) FROM {table}").fetchone()[0]
            for table in PRESERVED_TABLES
        }

    def table_rows(self, conn: sqlite3.Connection, table: str) -> list[tuple]:
        return [tuple(row) for row in conn.execute(f"SELECT * FROM {table} ORDER BY id")]

    def test_dry_run_and_list_never_write(self) -> None:
        conn = self.connect()
        other = self.category(conn, "Other models")
        junk = self.category(conn, "## Кто ты")
        material = self.material(conn)
        self.link(conn, material, junk)
        self.add_file_and_history(conn, material, junk)
        conn.commit()
        before = self.counts(conn)
        conn.close()

        rc, out, err = self.run_cli(
            "--db", str(self.db_path), "--category-id", str(junk)
        )
        self.assertEqual(0, rc, err)
        self.assertIn("DRY-RUN", out)
        self.assertIn("## Кто ты", out)

        rc, out, err = self.run_cli("--db", str(self.db_path), "--list")
        self.assertEqual(0, rc, err)
        self.assertIn("Other models", out)
        self.assertIn("## Кто ты", out)

        conn = self.connect()
        self.assertEqual(before, self.counts(conn))
        self.assertIsNotNone(conn.execute("SELECT 1 FROM categories WHERE id = ?", (junk,)).fetchone())
        self.assertEqual(
            junk,
            conn.execute(
                "SELECT category_id FROM material_categories WHERE material_id = ?", (material,)
            ).fetchone()[0],
        )
        self.assertIsNotNone(conn.execute("SELECT 1 FROM categories WHERE id = ?", (other,)).fetchone())
        conn.close()
        self.assertEqual([], list(self.root.glob("*.bak")))

    def test_apply_moves_links_and_fallback_but_preserves_content_and_history(self) -> None:
        conn = self.connect()
        other = self.category(conn, "Other models")
        chatgpt = self.category(conn, "ChatGPT")
        gemini = self.category(conn, "Gemini")
        correct = self.category(conn, "Gemini 4 Neon", gemini)
        junk_one = self.category(conn, "## Кто ты")
        junk_two = self.category(conn, "ровный пацан с района")
        status = self.status(conn, "Tested")
        material = self.material(conn)
        untouched = self.material(conn, "Correct material")
        self.link(conn, material, junk_one, status)
        self.link(conn, material, junk_two)
        self.link(conn, untouched, correct)
        self.add_file_and_history(conn, material, junk_one)
        conn.commit()
        before = self.counts(conn)
        before_files = self.table_rows(conn, "media_files")
        before_items = self.table_rows(conn, "import_items")
        before_item_files = self.table_rows(conn, "import_item_files")
        before_runs = self.table_rows(conn, "import_runs")
        before_materials = [
            tuple(row)
            for row in conn.execute(
                "SELECT id, title, description, version, status_id, is_published, "
                "published_at, downloads, created_at, updated_at FROM materials ORDER BY id"
            )
        ]
        conn.close()
        backup = self.root / "before-cleanup.bak"

        rc, out, err = self.run_cli(
            "--db",
            str(self.db_path),
            "--category-id",
            str(junk_one),
            "--category-id",
            str(junk_two),
            "--apply",
            "--backup",
            str(backup),
        )

        self.assertEqual(0, rc, err)
        self.assertIn("APPLIED", out)
        self.assertTrue(backup.exists())
        conn = self.connect()
        self.assertEqual(before, self.counts(conn))
        self.assertEqual(before_files, self.table_rows(conn, "media_files"))
        self.assertEqual(before_items, self.table_rows(conn, "import_items"))
        self.assertEqual(before_item_files, self.table_rows(conn, "import_item_files"))
        self.assertEqual(before_runs, self.table_rows(conn, "import_runs"))
        self.assertEqual(
            before_materials,
            [
                tuple(row)
                for row in conn.execute(
                    "SELECT id, title, description, version, status_id, is_published, "
                    "published_at, downloads, created_at, updated_at FROM materials ORDER BY id"
                )
            ],
        )
        self.assertIsNone(conn.execute("SELECT 1 FROM categories WHERE id IN (?, ?)", (junk_one, junk_two)).fetchone())
        for preserved in (other, chatgpt, gemini, correct):
            self.assertIsNotNone(conn.execute("SELECT 1 FROM categories WHERE id = ?", (preserved,)).fetchone())
        self.assertEqual(
            correct,
            conn.execute(
                "SELECT category_id FROM material_categories WHERE material_id = ?", (untouched,)
            ).fetchone()[0],
        )
        links = conn.execute(
            "SELECT category_id, status_id FROM material_categories WHERE material_id = ?",
            (material,),
        ).fetchall()
        self.assertEqual([(other, status)], [(row[0], row[1]) for row in links])
        self.assertEqual(
            other,
            conn.execute("SELECT fallback_category_id FROM import_sources").fetchone()[0],
        )
        search_index = conn.execute(
            "SELECT search_index FROM materials WHERE id = ?", (material,)
        ).fetchone()[0]
        self.assertIn("other models", search_index)
        self.assertNotIn("кто ты", search_index)
        self.assertNotIn("ровный пацан", search_index)
        conn.close()

    def test_existing_other_link_deduplicates_and_keeps_destination_status(self) -> None:
        conn = self.connect()
        other = self.category(conn, "Other models")
        junk = self.category(conn, "Правая рука Morn")
        old_status = self.status(conn, "Old")
        new_status = self.status(conn, "New")
        material = self.material(conn)
        self.link(conn, material, junk, old_status)
        self.link(conn, material, other, new_status)
        conn.commit()
        conn.close()

        rc, _, err = self.run_cli(
            "--db", str(self.db_path), "--category-id", str(junk), "--apply"
        )

        self.assertEqual(0, rc, err)
        conn = self.connect()
        links = conn.execute(
            "SELECT category_id, status_id FROM material_categories WHERE material_id = ?",
            (material,),
        ).fetchall()
        self.assertEqual([(other, new_status)], [(row[0], row[1]) for row in links])
        self.assertEqual(1, conn.execute("SELECT COUNT(*) FROM materials").fetchone()[0])
        conn.close()

    def test_conflicting_source_statuses_are_not_arbitrarily_chosen(self) -> None:
        conn = self.connect()
        other = self.category(conn, "Other models")
        junk_one = self.category(conn, "## Кто ты")
        junk_two = self.category(conn, "ровный пацан с района")
        old_status = self.status(conn, "Old")
        new_status = self.status(conn, "New")
        material = self.material(conn)
        self.link(conn, material, junk_one, old_status)
        self.link(conn, material, junk_two, new_status)
        conn.commit()
        conn.close()

        rc, _, err = self.run_cli(
            "--db",
            str(self.db_path),
            "--category-id",
            str(junk_one),
            "--category-id",
            str(junk_two),
            "--apply",
        )

        self.assertEqual(0, rc, err)
        conn = self.connect()
        links = conn.execute(
            "SELECT category_id, status_id FROM material_categories WHERE material_id = ?",
            (material,),
        ).fetchall()
        conn.close()
        self.assertEqual(
            [(other, None)],
            [(row[0], row[1]) for row in links],
            "conflicting verification overrides must not pick a winner silently",
        )

    def test_missing_other_aborts_without_changes(self) -> None:
        conn = self.connect()
        junk = self.category(conn, "## Кто ты")
        material = self.material(conn)
        self.link(conn, material, junk)
        conn.commit()
        before = self.counts(conn)
        conn.close()

        rc, _, err = self.run_cli(
            "--db", str(self.db_path), "--category-id", str(junk), "--apply"
        )

        self.assertEqual(2, rc)
        self.assertIn("Other", err)
        conn = self.connect()
        self.assertEqual(before, self.counts(conn))
        self.assertIsNotNone(conn.execute("SELECT 1 FROM categories WHERE id = ?", (junk,)).fetchone())
        self.assertEqual(1, conn.execute("SELECT COUNT(*) FROM material_categories").fetchone()[0])
        conn.close()

    def test_protected_families_and_other_are_never_deleted(self) -> None:
        conn = self.connect()
        other = self.category(conn, "Other models")
        chatgpt = self.category(conn, "ChatGPT")
        conn.commit()
        conn.close()

        for category_id in (chatgpt, other):
            rc, _, err = self.run_cli(
                "--db", str(self.db_path), "--category-id", str(category_id), "--apply"
            )
            self.assertEqual(2, rc)
            self.assertIn("protected", err.lower())

        conn = self.connect()
        self.assertEqual(2, conn.execute("SELECT COUNT(*) FROM categories").fetchone()[0])
        conn.close()

    def test_children_require_flag_and_survive_reparenting(self) -> None:
        conn = self.connect()
        other = self.category(conn, "Other models")
        junk = self.category(conn, "# Morn Core")
        child = self.category(conn, "Correct child", junk)
        material = self.material(conn)
        self.link(conn, material, child)
        conn.commit()
        conn.close()

        rc, _, err = self.run_cli(
            "--db", str(self.db_path), "--category-id", str(junk), "--apply"
        )
        self.assertEqual(2, rc)
        self.assertIn("children", err.lower())

        rc, _, err = self.run_cli(
            "--db",
            str(self.db_path),
            "--category-id",
            str(junk),
            "--reparent-children",
            "--apply",
        )
        self.assertEqual(0, rc, err)
        conn = self.connect()
        self.assertIsNone(conn.execute("SELECT 1 FROM categories WHERE id = ?", (junk,)).fetchone())
        row = conn.execute("SELECT parent_id FROM categories WHERE id = ?", (child,)).fetchone()
        self.assertEqual(other, row[0])
        self.assertEqual(
            child,
            conn.execute("SELECT category_id FROM material_categories WHERE material_id = ?", (material,)).fetchone()[0],
        )
        conn.close()

    def test_error_rolls_back_every_change(self) -> None:
        conn = self.connect()
        other = self.category(conn, "Other models")
        junk = self.category(conn, "## Кто ты")
        material = self.material(conn)
        self.link(conn, material, junk)
        conn.execute(
            "CREATE TRIGGER block_search_update BEFORE UPDATE OF search_index ON materials "
            "BEGIN SELECT RAISE(ABORT, 'blocked search update'); END"
        )
        conn.commit()
        conn.close()

        rc, _, err = self.run_cli(
            "--db", str(self.db_path), "--category-id", str(junk), "--apply"
        )

        self.assertEqual(2, rc)
        self.assertIn("blocked search update", err)
        conn = self.connect()
        self.assertIsNotNone(conn.execute("SELECT 1 FROM categories WHERE id = ?", (junk,)).fetchone())
        self.assertEqual(
            junk,
            conn.execute("SELECT category_id FROM material_categories WHERE material_id = ?", (material,)).fetchone()[0],
        )
        self.assertIsNotNone(conn.execute("SELECT 1 FROM categories WHERE id = ?", (other,)).fetchone())
        conn.close()


if __name__ == "__main__":
    unittest.main()
