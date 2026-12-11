#!/usr/bin/env python3
"""Regenerates data/oui.tsv from the IEEE MA-L registry.

Usage: scripts/update_oui.py [path/to/oui.csv]
Without an argument it downloads https://standards-oui.ieee.org/oui/oui.csv.
"""
import csv
import io
import pathlib
import sys
import urllib.request

URL = "https://standards-oui.ieee.org/oui/oui.csv"
OUT = pathlib.Path(__file__).resolve().parent.parent / "data" / "oui.tsv"


def main() -> None:
    if len(sys.argv) > 1:
        text = pathlib.Path(sys.argv[1]).read_text(encoding="utf-8")
    else:
        req = urllib.request.Request(URL, headers={"User-Agent": "Mozilla/5.0"})
        with urllib.request.urlopen(req) as r:
            text = r.read().decode("utf-8")
    rows = {}
    for row in csv.DictReader(io.StringIO(text)):
        prefix = row["Assignment"].strip().upper()
        name = " ".join(row["Organization Name"].split())
        if len(prefix) == 6 and name:
            rows[prefix] = name.replace("\t", " ")
    lines = [f"{p}\t{rows[p]}\n" for p in sorted(rows)]
    OUT.write_text("".join(lines), encoding="utf-8")
    print(f"wrote {len(lines)} prefixes to {OUT}")


if __name__ == "__main__":
    main()
