"""The text report printed by the CLI."""
from ledger.money import format_cents


def render_report(entries):
    """One line per category, sorted by category name, then the grand total."""
    sums = {}
    for e in entries:
        sums[e["category"]] = sums.get(e["category"], 0) + e["cents"]
    lines = [f"{name}: {format_cents(sums[name])}" for name in sorted(sums)]
    lines.append(f"total: {format_cents(sum(sums.values()))}")
    return "\n".join(lines)
