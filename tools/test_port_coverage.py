"""Tests for tools/port-coverage.py: python -I tools/test_port_coverage.py"""
import importlib.util
import pathlib
import tempfile
import unittest

HERE = pathlib.Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("port_coverage", HERE / "port-coverage.py")
pc = importlib.util.module_from_spec(spec)
spec.loader.exec_module(pc)


class PortCoverage(unittest.TestCase):
    def write(self, text):
        f = tempfile.NamedTemporaryFile("w", suffix=".txt", delete=False, newline="\n")
        f.write(text)
        f.close()
        self.addCleanup(pathlib.Path(f.name).unlink)
        return f.name

    def test_host_impl_ranges(self):
        d = tempfile.mkdtemp()
        p = pathlib.Path(d) / "t.rs"
        p.write_text("fn a() {}\nimpl Host for G<'_> {\n    fn call(&mut self) {\n        x();\n    }\n}\nfn b() {}\n")
        self.assertEqual(pc.host_impl_ranges(p), [(2, 6)])

    def test_oracle_lines_are_sorted_into_kinds(self):
        f = self.write(
            "D\tbattle\t0x0079a0c0\tcrates/ffx-oracle/tests/nonexistent.rs:10\n"
            "C\tbattle\t0x0079a0d0\tsrc/harvest.rs:608\n"
            "E\tbattle\t0x0079a0e0\t-\n"
            "garbage\n"
        )
        o = pc.Oracle([f])
        self.assertEqual(set(o.direct), {0x0079A0C0})
        self.assertEqual(set(o.callback), {0x0079A0D0})
        self.assertEqual(set(o.entered), {0x0079A0E0})

    def test_play_files_sum_counts_and_runs(self):
        a = self.write("address\tname\tcalls\n0x00401000\tf\t5\n")
        b = self.write("address\tname\tcalls\n0x00401000\tf\t7\n0x00402000\tg\t1\n")
        play = pc.read_play([a, b])
        self.assertEqual(play[0x00401000], ("f", 12, 2))
        self.assertEqual(play[0x00402000], ("g", 1, 1))

    def test_hook_map_loads_under_the_default_codepage(self):
        rows = pc.load_hook_map()
        self.assertGreater(len(rows), 1000)
        self.assertTrue(all("tests" in r for r in rows.values()))

    def test_enclosing_call_skips_balanced_tuples(self):
        text = "r24_log_stubs(a, b, &[(0x0088_6eb0, 1), (0x0086_39e0, 2)]);"
        self.assertEqual(pc.enclosing_call(text, text.index("0x0086")), "r24_log_stubs")
        text = "let d = [(\"n\", 0x0074_c570u32, t::T)];"
        self.assertEqual(pc.enclosing_call(text, text.index("0x0074")), "")
        text = "let mut rng = Xorshift(0x0075_0620);"
        self.assertEqual(pc.enclosing_call(text, text.index("0x0075")), "Xorshift")

    def test_thunk_needs_the_same_binary_and_a_real_call_site(self):
        entry = {"tests": ["script.rs"]}
        stub_only = pc.Oracle([self.write("E\tscript-0123456789abcdef\t0x008639e0\t-\n")])
        # script.rs names 0x0086_39e0 only in r24_log_stubs and has no check_deep helper
        self.assertIsNone(pc.thunk_evidence(0x008639E0, entry, stub_only))
        self.assertEqual(pc.status(0x008639E0, entry, stub_only), "callee")
        other = pc.Oracle([self.write("E\tscript-0123456789abcdef\t0x0075a3a0\t-\n")])
        self.assertEqual(pc.status(0x0075A3A0, {"tests": ["vfx.rs"]}, other), "callee")
        same = pc.Oracle([self.write("E\tvfx-0123456789abcdef\t0x00737770\t-\n")])
        self.assertEqual(pc.status(0x00737770, {"tests": ["vfx.rs"]}, same), "thunk")


if __name__ == "__main__":
    unittest.main()
