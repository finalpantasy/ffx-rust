#!/usr/bin/env python3
"""Unit tests for tools/release-files.py (no cargo, no build):

    python3 -I tools/test_release_files.py
"""
import importlib.util
import json
import pathlib
import subprocess
import unittest
from unittest import mock

HERE = pathlib.Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("release_files", HERE / "release-files.py")
rf = importlib.util.module_from_spec(spec)
spec.loader.exec_module(rf)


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


if __name__ == "__main__":
    unittest.main()
