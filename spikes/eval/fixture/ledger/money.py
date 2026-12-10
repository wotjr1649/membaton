"""Money helpers. Amounts are integer cents everywhere."""


def parse_amount(text):
    """'12.50' -> 1250, '-3' -> -300."""
    text = text.strip()
    sign = -1 if text.startswith("-") else 1
    whole, _, frac = text.lstrip("+-").partition(".")
    if len(frac) > 2:
        raise ValueError(f"too many decimals: {text}")
    return sign * (int(whole or "0") * 100 + int((frac + "00")[:2]))


def format_cents(cents):
    """1250 -> '12.50'."""
    sign = "-" if cents < 0 else ""
    cents = abs(cents)
    return f"{sign}{cents // 100}.{cents % 100:02d}"
