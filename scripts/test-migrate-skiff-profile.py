"""Offline profile migration scenarios. All files and credential names are unique test fixtures."""
import ctypes
import importlib.util
import io
import os
from pathlib import Path
import sqlite3
import sys
import tempfile
import unittest
import uuid
from contextlib import closing, redirect_stdout

here = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("navak_migration", here / "migrate-skiff-profile.py")
migration = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = migration
spec.loader.exec_module(migration)


class Migration(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        base = Path(self.temp.name)
        self.old, self.new = [migration.layout(b, {b.upper() + "_HOME": str(base / b)}, sys.platform)
                              for b in ("Skiff", "Navak")]
        self.old.config.mkdir(parents=True)
        self.old.data.mkdir(parents=True)
        test_id = uuid.uuid4().hex
        self.prefixes = (f"NavakMigrationTest/{test_id}/before/", f"NavakMigrationTest/{test_id}/after/")

    def run_migration(self, apply=True):
        # These direct calls select a synthetic profile. No process, service or login setting is changed.
        with redirect_stdout(io.StringIO()) as output:
            migration.migrate(self.old, self.new, self.prefixes, apply, check_stopped=lambda: None)
        return output.getvalue()

    def test_wal_settings_paths_identity_closed_runtime_and_repeat(self):
        (self.old.config / "config.toml").write_text('language = "en"\n', encoding="utf8")
        (self.old.config / "mcp.toml").write_text('[servers.sample]\n', encoding="utf8")
        (self.old.data / "run").mkdir()
        (self.old.data / "run/mcp-client.json").write_text('ephemeral fixture')
        transcript = self.old.data / "provider-sessions/one/messages.jsonl"
        transcript.parent.mkdir(parents=True)
        transcript.write_text("A user wrote Skiff here.")
        external = str(Path(self.temp.name) / "project called Skiff")
        with closing(sqlite3.connect(self.old.data / "skiff-installation.sqlite3")) as db:
            db.execute("CREATE TABLE installation(id integer primary key, machine text)")
            db.execute("INSERT INTO installation VALUES(1, 'fixture-id')")
            db.commit()
        with closing(sqlite3.connect(self.old.data / "skiff.db")) as db:
            db.executescript("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;"
                             "CREATE TABLE sessions(id TEXT PRIMARY KEY, origin TEXT, "
                             "cwd TEXT, transcript_path TEXT, title TEXT);"
                             "CREATE TABLE queue_items(id INTEGER PRIMARY KEY, text TEXT);")
            db.execute("INSERT INTO sessions VALUES(?,?,?,?,?)",
                       ("s1", "skiff", external, str(transcript), "Skiff is a user's title"))
            db.execute("INSERT INTO queue_items VALUES(1,'Skiff literal in queue')")
            db.commit()
            self.assertTrue((self.old.data / "skiff.db-wal").stat().st_size > 0)
            self.run_migration(False)
            self.assertFalse(self.new.data.exists())
            self.run_migration()
            self.assertEqual(db.execute("SELECT origin FROM sessions").fetchone(), ("skiff",))
        with closing(sqlite3.connect(self.new.data / "navak.db")) as db:
            self.assertEqual(db.execute("SELECT * FROM sessions").fetchone(),
                             ("s1", "navak", external, str(self.new.data / transcript.relative_to(self.old.data)),
                              "Skiff is a user's title"))
            self.assertEqual(db.execute("SELECT text FROM queue_items").fetchone()[0], "Skiff literal in queue")
        with closing(sqlite3.connect(self.new.data / "navak-installation.sqlite3")) as db:
            self.assertEqual(db.execute("SELECT machine FROM installation").fetchone(), ("fixture-id",))
        self.assertFalse((self.new.data / "run").exists())
        self.assertFalse((self.new.data / "skiff.db-wal").exists())
        self.assertEqual((self.new.config / "mcp.toml").read_bytes(), (self.old.config / "mcp.toml").read_bytes())
        (self.new.config / "config.toml").write_text("new setting")
        self.assertIn("already migrated", self.run_migration())
        self.assertEqual((self.new.config / "config.toml").read_text(), "new setting")
        self.assertIn("language", (self.old.config / "config.toml").read_text())

    def test_existing_destination_and_live_engine_refused(self):
        self.new.data.mkdir(parents=True)
        key = self.new.data / "untouched"
        key.write_text("keep")
        with self.assertRaisesRegex(ValueError, "Destination already exists"):
            self.run_migration()
        self.assertFalse(self.new.config.exists())
        self.assertEqual(key.read_text(), "keep")
        def live():
            raise ValueError("engine is active")
        with self.assertRaisesRegex(ValueError, "engine is active"):
            migration.migrate(self.old, self.new, self.prefixes, True, check_stopped=live)

    def test_managed_worktree_refused_before_publish(self):
        work = self.old.data / "worktrees/a/repo"
        work.mkdir(parents=True)
        (work / ".git").write_text("gitdir: external")
        with self.assertRaisesRegex(ValueError, "Git worktrees"):
            self.run_migration()
        self.assertFalse(self.new.config.exists())
        self.assertFalse(self.new.data.exists())

    def test_external_paths_with_parent_segments_retain_their_spelling(self):
        outside = str(self.old.data / ".." / ".." / "external-record")
        self.assertEqual(migration.relocated(outside, self.old, self.new), outside)
        inside = str(self.old.data / "old-child" / ".." / "record")
        self.assertEqual(migration.relocated(inside, self.old, self.new), str(self.new.data / "record"))

    @unittest.skipUnless(os.name == "nt", "Windows verbatim drive and UNC paths")
    def test_verbatim_profile_paths_follow_the_copy(self):
        prefix = "\\\\?\\"
        path = prefix + str(self.old.data / "transcript.jsonl")
        self.assertEqual(migration.relocated(path, self.old, self.new), prefix + str(self.new.data / "transcript.jsonl"))
        old = Path(r"\\synthetic\share\Skiff")
        new = Path(r"\\synthetic\other\Navak")
        path = r"\\?\UNC\synthetic\share\Skiff\record"
        self.assertEqual(migration.relocated(path, migration.Layout(old, old, old), migration.Layout(new, new, new)),
                         r"\\?\UNC\synthetic\other\Navak\record")

    def test_xdg_and_macos_paths(self):
        env = {"HOME": str(self.old.data), "XDG_STATE_HOME": str(self.new.data)}
        linux = migration.layout("Skiff", env, "linux")
        self.assertEqual(linux.state, self.new.data / "skiff")
        self.assertEqual(linux.data, self.old.data / ".local/share/skiff")
        mac = migration.layout("Navak", env, "darwin")
        self.assertEqual(mac.config, self.old.data / "Library/Application Support/Navak/config")

    @unittest.skipUnless(sys.platform == "win32", "Windows Credential Manager")
    def test_binary_credentials_rollback_repeat_and_conflict(self):
        import windows_profile_credentials as wc
        old, new = self.prefixes
        targets = [p + s for p in (old, new) for s in ("mcp/demo/KEY", "provider/p-1/key")]
        delete = wc.api.CredDeleteW
        delete.argtypes, delete.restype = [wc.w.LPCWSTR, wc.w.DWORD, wc.w.DWORD], wc.w.BOOL
        for target in targets:
            self.addCleanup(delete, target, wc.GENERIC, 0)

        def store(target, value):
            raw = ctypes.create_string_buffer(value)
            entry = wc.Credential(Type=wc.GENERIC, TargetName=target, Persist=2,
                                  CredentialBlobSize=len(value), CredentialBlob=ctypes.addressof(raw))
            self.assertTrue(wc.api.CredWriteW(ctypes.byref(entry), 0))
        payload = b"test-only\0\xffbinary"
        for target in targets[:2]:
            store(target, payload)
        extra = new + "provider/unmapped/key"
        self.addCleanup(delete, extra, wc.GENERIC, 0)
        store(extra, b"left over from another profile")
        with self.assertRaisesRegex(ValueError, "absent from the source"):
            self.run_migration()
        self.assertFalse(self.new.data.exists())
        delete(extra, wc.GENERIC, 0)
        store(targets[-1], b"conflict")
        with self.assertRaisesRegex(ValueError, "different value"):
            self.run_migration()
        with wc.read(targets[2]) as item:
            self.assertIsNone(item)
        self.assertFalse(self.new.data.exists())
        delete(targets[-1], wc.GENERIC, 0)
        text = self.run_migration()
        self.assertNotIn("test-only", text)
        self.assertNotIn("p-1", text)
        for target in targets:
            with wc.read(target) as item:
                self.assertEqual(ctypes.string_at(item.CredentialBlob, item.CredentialBlobSize), payload)
        store(targets[2], b"new independent secret")
        self.run_migration()
        with wc.read(targets[0]) as item:
            self.assertEqual(ctypes.string_at(item.CredentialBlob, item.CredentialBlobSize), payload)


if __name__ == "__main__":
    unittest.main()
