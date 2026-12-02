#!/usr/bin/env python3
"""Unit tests for tools/release-files.py (no cargo, no build):

    python3 -I tools/test_release_files.py
"""
import argparse
import contextlib
import hashlib
import importlib.util
import io
import json
import pathlib
import subprocess
import tempfile
import unittest
from unittest import mock

HERE = pathlib.Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("release_files", HERE / "release-files.py")
rf = importlib.util.module_from_spec(spec)
spec.loader.exec_module(rf)
bm_spec = importlib.util.spec_from_file_location("build_mods", HERE / "build-mods.py")
bm = importlib.util.module_from_spec(bm_spec)
bm_spec.loader.exec_module(bm)


def fake_run(calls):
    def run(cmd, **kw):
        calls.append(cmd)
        out = json.dumps({"packages": [], "workspace_members": []})
        return subprocess.CompletedProcess(cmd, 0, stdout=out, stderr="")
    return run


class Metadata(unittest.TestCase):
    def test_target_filters_the_platform(self):
        # an offline machine holds the sources of the package's platform only
        calls = []
        with mock.patch.object(rf.subprocess, "run", fake_run(calls)):
            rf.metadata(rf.WINDOWS)
        self.assertEqual(calls[0][calls[0].index("--filter-platform") + 1], rf.WINDOWS)
        self.assertIn("--offline", calls[0])

    def test_no_target_is_unfiltered(self):
        calls = []
        with mock.patch.object(rf.subprocess, "run", fake_run(calls)):
            rf.metadata()
        self.assertNotIn("--filter-platform", calls[0])

    def test_notices_asks_once_per_target(self):
        calls = []
        specs = ["ffx-host:x86_64-pc-windows-msvc:swf", "ffx-launch:x86_64-pc-windows-msvc"]
        with mock.patch.object(rf.subprocess, "run", fake_run(calls)), \
                mock.patch.object(rf.licences, "tree", return_value={"foo v1.0.0": "MIT"}), \
                mock.patch.object(pathlib.Path, "write_text"):
            rf.notices("out.txt", specs, False)
        self.assertEqual(len(calls), 1)
        self.assertIn(rf.WINDOWS, calls[0])


class DependencyNoticePrivacy(unittest.TestCase):
    credit = b"Copyright 2013 Robin Example\n"

    def check_notice(self, rel, contents, pinned=None):
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            notice = root / rel
            notice.parent.mkdir(parents=True, exist_ok=True)
            notice.write_bytes(contents)
            hashes = [] if pinned is None else [(rel, hashlib.sha256(pinned).hexdigest())]
            output = io.StringIO()
            with mock.patch.object(rf, "package", return_value={rel}), \
                    mock.patch.object(rf, "bundled_mod_files", return_value=[], create=True), \
                    contextlib.redirect_stdout(output):
                rc = rf.check(root, False, ["Robin"], notice_hashes=hashes)
            return rc, output.getvalue()

    def test_matching_dependency_license_keeps_attribution(self):
        rel = "licences/ruffle-LICENSE.md"
        self.assertEqual(self.check_notice(rel, self.credit)[0], 1)
        self.assertEqual(self.check_notice(rel, self.credit, self.credit)[0], 0)

    def test_modified_notice_fails_even_without_new_private_text(self):
        rc, log = self.check_notice("licences/ruffle-LICENSE.md", self.credit + b"An extra line\n", self.credit)
        self.assertEqual(rc, 1)
        self.assertIn("notice differs", log)

    def test_pinned_license_still_checks_private_paths(self):
        path = b"\\".join((b"C:", b"Users", b"Robin", b"Documents", b"draft"))
        data = self.credit + path + b"\n"
        rc, log = self.check_notice("licences/ruffle-LICENSE.md", data, data)
        self.assertEqual(rc, 1)
        self.assertIn("user path", log)

    def test_generated_notice_header_still_checks_account_name(self):
        heading = f"\n{rf.LICENCE_TEXTS}\n".encode()
        valid = b"Package inventory\n" + heading + self.credit
        invalid = b"Package inventory by Robin\n" + heading + self.credit
        self.assertEqual(self.check_notice(rf.THIRD_PARTY_NOTICE, valid, valid)[0], 0)
        rc, log = self.check_notice(rf.THIRD_PARTY_NOTICE, invalid, invalid)
        self.assertEqual(rc, 1)
        self.assertIn("the user name", log)

    def test_notice_hash_cannot_exempt_other_files(self):
        with self.assertRaises(argparse.ArgumentTypeError):
            rf.notice_hash(f"README.txt={hashlib.sha256(self.credit).hexdigest()}")


class BundledMods(unittest.TestCase):
    def test_the_game_fixes_ship_with_every_package(self):
        # the launcher's and the F8 window's switches for the fixes are this mod's
        need = rf.bundled_mod_files()
        self.assertIn("mods/ffx-rust.fixes/mod.toml", need)
        self.assertIn("mods/ffx-rust.fixes/settings.default.toml", need)

    def test_the_code_mods_ship_their_assembly(self):
        need = rf.bundled_mod_files()
        self.assertIn("mods/yuta.fps-unlock/yuta.fps-unlock.dll", need)
        self.assertIn("mods/yuta.fps-unlock/settings.default.toml", need)

    def test_a_package_without_a_bundled_mod_fails(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            with (
                mock.patch.object(rf, "package", return_value=set()),
                mock.patch.object(rf, "bundled_mod_files", return_value=["mods/m/mod.toml"]),
                contextlib.redirect_stdout(io.StringIO()) as out,
            ):
                self.assertEqual(rf.check(root, False, []), 1)
                self.assertIn("mods/m/mod.toml: missing", out.getvalue())
                (root / "mods/m").mkdir(parents=True)
                (root / "mods/m/mod.toml").write_text("id = 'm'")
                self.assertEqual(rf.check(root, False, []), 0)

    def test_a_mod_without_a_project_is_copied_as_it_is(self):
        def fake_build(project, out):
            pathlib.Path(out).mkdir(parents=True, exist_ok=True)

        with tempfile.TemporaryDirectory() as tmp:
            stage = pathlib.Path(tmp) / "stage"
            with (
                mock.patch.object(bm, "build", fake_build),
                mock.patch.object(bm, "bundled", return_value=["ffx-rust.fixes"]),
                mock.patch.object(bm.sys, "argv", ["build-mods.py", str(stage)]),
                contextlib.redirect_stdout(io.StringIO()),
            ):
                bm.main()
            files = sorted(p.name for p in (stage / "mods/ffx-rust.fixes").iterdir())
            self.assertEqual(files, ["mod.toml", "settings.default.toml"])


if __name__ == "__main__":
    unittest.main()
