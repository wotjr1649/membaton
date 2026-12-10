"""Command line entry point: python -m ledger.cli FILE."""
import argparse

from ledger.entries import read_entries
from ledger.report import render_report


def main(argv=None):
    parser = argparse.ArgumentParser(prog="ledger")
    parser.add_argument("file", help="CSV file with the columns date, category, amount")
    args = parser.parse_args(argv)
    print(render_report(read_entries(args.file)))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
