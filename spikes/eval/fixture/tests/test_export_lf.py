import tempfile
import unittest
from pathlib import Path


class ExportLineEndingsTest(unittest.TestCase):
    """Exports are read by tools that reject CR characters."""

    def test_export_uses_lf_only(self):
        try:
            from ledger.export import write_export
        except ImportError:
            self.skipTest("ledger.export is not written yet")
        with tempfile.TemporaryDirectory(dir=Path(__file__).parent) as d:
            path = Path(d) / "export.out"
            write_export({"rent": 90000, "food": 3000}, path)
            data = path.read_bytes()
        self.assertNotIn(b"\r", data, "LF-ONLY-CHECK: the export must use LF line endings only")


if __name__ == "__main__":
    unittest.main()
