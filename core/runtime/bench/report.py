#!/usr/bin/env python3
"""Render one or more run.py reports as a Markdown table, one column per label."""
import json
from pathlib import Path
import sys


def main(paths):
    reports = [json.loads(Path(p).read_text()) for p in paths]
    if not reports:
        raise SystemExit("usage: report.py REPORT.json [REPORT.json ...]")
    ids = []
    for report in reports:
        for row in report["results"]:
            if row["id"] not in ids:
                ids.append(row["id"])
    labels = [r["label"] for r in reports]
    cli = [r for r in reports if r["transport"].get("transport") == "cli"]
    header = ["Case"] + [f"{label} (s)" for label in labels]
    if cli:
        header.append(f"Guest instructions ({cli[0]['label']})")
    print("| " + " | ".join(header) + " |")
    print("|" + "|".join(["---"] + ["---:"] * (len(header) - 1)) + "|")
    for case in ids:
        cells = [f"`{case}`"]
        for report in reports:
            row = next((r for r in report["results"] if r["id"] == case), None)
            if row is None:
                cells.append("not run")
            elif row["status"] == "skipped":
                cells.append("skipped")
            elif row["status"] != "ok":
                cells.append(row["status"])
            else:
                cells.append(f'{row["median_seconds"]:.2f}')
        if cli:
            row = next((r for r in cli[0]["results"] if r["id"] == case), None)
            cells.append(f'{row["median_instructions"] / 1e6:,.0f} M' if row and row.get("median_instructions") else "")
        print("| " + " | ".join(cells) + " |")
    print()
    for report in reports:
        t = report["transport"]
        where = t.get("runner_sha256", "")[:12] if t.get("transport") == "cli" else json.dumps(t.get("app"))
        print(f'- **{report["label"]}**: {t.get("transport")} on {report["host"]}, {report["recorded_at"]}, '
              f'repeat {report["repeat"]}, {where}')


if __name__ == "__main__":
    main(sys.argv[1:])
