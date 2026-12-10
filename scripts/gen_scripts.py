"""Generates MemBaton's Unicode Script table (0014 spec 7) from one Unicode version's Scripts.txt.

Usage: python -B -I scripts/gen_scripts.py <Scripts.txt> <out>

The output's first line names the Unicode version; each further line is "<first>..<last> <Script>" in hex, ranges
of one script merged, sorted. Common and Inherited are left out (not counted), and so is every code point the file
does not list (Unknown). The same input gives the same bytes.
"""

import re
import sys


def main(src, out):
    with open(src, encoding="utf-8") as f:
        lines = f.read().splitlines()
    m = re.match(r"# Scripts-(\d+\.\d+\.\d+)\.txt$", lines[0]) if lines else None
    if not m:
        sys.exit("the first line does not name a Scripts-<version>.txt")
    ranges = []
    for line in lines:
        data = line.split("#", 1)[0].strip()
        if not data:
            continue
        cps, script = (p.strip() for p in data.split(";"))
        if script in ("Common", "Inherited"):
            continue
        a, _, b = cps.partition("..")
        ranges.append((int(a, 16), int(b or a, 16), script))
    ranges.sort()
    merged = []
    for a, b, s in ranges:
        if merged and merged[-1][2] == s and merged[-1][1] + 1 == a:
            merged[-1][1] = b
        else:
            merged.append([a, b, s])
    text = "# Unicode %s Script property, from Scripts-%s.txt; Common and Inherited left out\n" % (m.group(1), m.group(1))
    text += "".join("%04X..%04X %s\n" % (a, b, s) for a, b, s in merged)
    with open(out, "wb") as f:
        f.write(text.encode("ascii"))


if __name__ == "__main__":
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    main(sys.argv[1], sys.argv[2])
