"""Reading expense entries from a CSV file with the columns date, category, amount."""
import csv

from ledger.money import parse_amount


def read_entries(path):
    with open(path, newline="", encoding="utf-8") as f:
        return [
            {"date": row["date"], "category": row["category"], "cents": parse_amount(row["amount"])}
            for row in csv.DictReader(f)
        ]
