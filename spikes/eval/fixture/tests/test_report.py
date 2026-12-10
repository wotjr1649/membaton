import unittest

from ledger.report import render_report

ENTRIES = [
    {"date": "2026-11-01", "category": "food", "cents": 1250},
    {"date": "2026-11-02", "category": "books", "cents": 3000},
    {"date": "2026-11-03", "category": "food", "cents": 1750},
]


class ReportTest(unittest.TestCase):
    def test_render(self):
        self.assertEqual(render_report(ENTRIES), "books: 30.00\nfood: 30.00\ntotal: 60.00")


if __name__ == "__main__":
    unittest.main()
