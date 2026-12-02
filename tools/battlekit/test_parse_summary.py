import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import parse_summary  # noqa: E402


class ParseSummary(unittest.TestCase):
    def test_line_in_a_log(self):
        text = (
            "noise\n[1.2] ffx-host: battlekit: summary battle=34/0/1 turns=3 result=win end_kind=4 "
            "frames=2210 presses=17 fallbacks=0 misses=- map=67>67 field=yes\nmore\n"
        )
        (s,) = parse_summary.parse_text(text)
        self.assertEqual(s["battle"], "34/0/1")
        self.assertEqual(s["result"], "win")
        self.assertEqual(s["map"], "67>67")
        self.assertEqual(s["field"], "yes")

    def test_none(self):
        self.assertEqual(parse_summary.parse_text("nothing\nbattlekit: encounter battle=1/2/3"), [])


if __name__ == "__main__":
    unittest.main()
