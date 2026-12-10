import unittest

from ledger.money import format_cents, parse_amount


class MoneyTest(unittest.TestCase):
    def test_parse(self):
        self.assertEqual(parse_amount("12.50"), 1250)
        self.assertEqual(parse_amount("9.9"), 990)
        self.assertEqual(parse_amount("-3"), -300)

    def test_parse_rejects_three_decimals(self):
        with self.assertRaises(ValueError):
            parse_amount("1.005")

    def test_format(self):
        self.assertEqual(format_cents(1250), "12.50")
        self.assertEqual(format_cents(-5), "-0.05")


if __name__ == "__main__":
    unittest.main()
