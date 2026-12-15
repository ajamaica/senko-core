#!/usr/bin/env python3
"""Produces every per-file number in docs/design/docs-wordcraft/quality-report.md (D1c).

    cargo build --release --manifest-path src/shared/core/Cargo.toml -p senko-docs-engine --example measure
    python3 src/shared/core/docs/engine/scripts/quality_report.py <out dir> [measure binary]

(with RUSTUP_TOOLCHAIN and CARGO_TARGET_DIR from src/shared/core/scripts/env.sh; the binary
defaults to $CARGO_TARGET_DIR/release/examples/measure, else deps/.cache/core-target/...).

1. `measure generate <out>/generated` writes the five generated documents (examples/measure/
   documents.rs).
2. For each input (Docs' fixtures/, edge/, wordcraft/, then the generated ones):
   `measure <file> audit` (package, text, timings: examples/measure/audit.rs), and every stage
   under `/usr/bin/time -l` in its own process for the peak memory footprint and resident size.
3. Writes <out>/results.json and prints the report's tables as Markdown.

Run it on an otherwise quiet Mac: the timings are wall-clock.
"""
import json
import os
import re
import statistics
import subprocess
import sys

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "../../../../../.."))
DOCS = os.path.join(ROOT, "src/shared/docs")
# The password of wordcraft/d02-encrypted.docx (see src/shared/docs/wordcraft/README.md).
PASSWORDS = {"d02-encrypted.docx": "Senko-D1a"}
STAGES = ["base", "open", "pages", "display", "raster", "docx", "pdf", "md", "odt", "rtf", "html", "txt"]
STEPS = ["open", "layout", "display", "raster", "docx", "pdf", "md", "odt", "rtf", "html", "txt"]


def inputs(generated):
    files = []
    for folder in ["fixtures", "edge"]:
        for name in sorted(os.listdir(os.path.join(DOCS, folder))):
            if name.endswith(".docx"):
                files.append((f"{folder}/{name}", os.path.join(DOCS, folder, name)))
    for name in sorted(os.listdir(os.path.join(DOCS, "wordcraft"))):
        if name.endswith((".doc", ".docx")):
            files.append((f"wordcraft/{name}", os.path.join(DOCS, "wordcraft", name)))
    for name in sorted(os.listdir(generated)):
        files.append((f"generated/{name}", os.path.join(generated, name)))
    return files


def peak(measure, path, stage, password):
    """(peak memory footprint, max resident size) in bytes, and whether the stage succeeded."""
    args = ["/usr/bin/time", "-l", measure, path, stage] + ([password] if password else [])
    run = subprocess.run(args, capture_output=True, text=True)
    def field(label):
        m = re.search(r"^\s*(\d+)\s+" + label + r"\s*$", run.stderr, re.M)
        return int(m.group(1)) if m else None
    return {"footprint": field("peak memory footprint"), "rss": field("maximum resident set size"), "ok": run.returncode == 0}


def mib(n):
    return "" if n is None else f"{n / 1048576:.0f}"


def fmt_ms(v):
    return f"{v:.1f}" if v < 10 else f"{v:.0f}"


def ms(step):
    """The median of the 5 runs, then the first (cold) run in brackets."""
    if step is None:
        return ""
    if "error" in step:
        return "fails"
    return f"{fmt_ms(statistics.median(step['ms']))} ({fmt_ms(step['ms'][0])})"


# Attribute keys left out of the losses table (results.json keeps them): Word's revision-save ids
# and the markup-compatibility namespace list, which every writer sets its own way.
NOISE = re.compile(r"@w:rsid|@mc:Ignorable$")
# Most items shown per cell; the rest are counted.
SHOWN = 12


def cell(items):
    items = list(items)
    if not items:
        return "–"
    more = f" … +{len(items) - SHOWN} more" if len(items) > SHOWN else ""
    return ", ".join(items[:SHOWN]) + more


def losses_rows(label, losses):
    rows = []
    for part, found in losses.items():
        elements = [f"`{k}` {v[0]}→{v[1]}" for k, v in found["elements"].items()]
        gone = [f"`{k}` ×{n}" for k, n in found["attributes"].items() if not NOISE.search(k)]
        values = [f"`{k}` {'/'.join(v['lost'])}→{'/'.join(v['gained']) or '–'}"
                  for k, v in found["values"].items() if not NOISE.search(k)]
        if not (elements or gone or values):
            continue
        if part.startswith("word/theme/"):
            # A theme is replaced wholesale; list sizes, not every DrawingML attribute.
            rows.append(f"| {label} | `{part}` | {len(elements)} element names | {len(gone)} attributes | {len(values)} values |")
            continue
        rows.append(f"| {label} | `{part}` | {cell(elements)} | {cell(gone)} | {md_escape(cell(values))} |")
    return rows


def md_escape(s):
    return s.replace("|", "\\|").replace("\n", "⏎").replace("\t", "⇥").replace("\f", "␌")


def tables(results):
    out = []
    opened = [r for r in results if "refused" not in r["audit"]]
    out.append("### Files\n")
    out.append("| File | Bytes | Pages | Open |")
    out.append("|---|---:|---:|---|")
    for r in results:
        a = r["audit"]
        if "refused" in a:
            f = a["refused"]
            state = f"refused: `{f['code']}`/`{f['reason']}`"
        else:
            state = "opened" + (" (password)" if a["encrypted"] else "") + ("; warning" if a["warnings"] else "")
        pages = a.get("timings", {}).get("pages", "")
        out.append(f"| {r['label']} | {a['bytes']:,} | {pages if pages is not None else ''} | {state} |")
    out.append("\n### Package after one open and .docx save\n")
    out.append("| File | Parts before | Kept | Regenerated | Dropped | Added | Dropped parts | Application | Compatibility mode |")
    out.append("|---|---:|---:|---:|---:|---:|---|---|---|")
    for r in opened:
        p = r["audit"]["package"]
        app = " → ".join(str(v or "none") for v in p.get("application", []))
        compat = " → ".join(str(v or "none") for v in p.get("compatibilityMode", []))
        if p.get("before") is None:
            out.append(f"| {r['label']} | – | – | – | – | {p.get('after', '')} | not a package: saved as a new .docx | {app} | {compat} |")
            continue
        dropped = ", ".join(f"`{d['part']}`" for d in p["dropped"]) or "–"
        out.append(f"| {r['label']} | {p['before']} | {len(p['kept'])} | {len(p['regenerated'])} | {len(p['dropped'])} | "
                   f"{len(p['added'])} | {dropped} | {app} | {compat} |")
    out.append("\n### Losses inside regenerated parts\n")
    out.append("Per part: element names that occur fewer times (before→after), attributes gone from every "
               "element (×count before), and attribute values that occur fewer times (lost→gained, lower-cased). "
               "`w:rsid*` and `mc:Ignorable` are left out; themes are summarized; cells show at most "
               f"{SHOWN} items (all of them are in results.json).\n")
    out.append("| File | Part | Elements lost | Attributes gone | Values lost → gained |")
    out.append("|---|---|---|---|---|")
    for r in opened:
        p = r["audit"]["package"]
        if p.get("before") is not None:
            out.extend(losses_rows(r["label"], p["losses"]))
    out.append("\n### Text after one and two round trips\n")
    out.append("| File | Body chars | One trip: body | One trip: other stories | Two trips | Comments, revisions, stories, media (before → after) | Second save against first |")
    out.append("|---|---:|---|---|---|---|---|")
    for r in opened:
        t = r["audit"]["text"]
        if "error" in t:
            out.append(f"| {r['label']} | | {t['error']} | | | | |")
            continue
        def d(v):
            if v == "identical":
                return "identical"
            return f"differs at char {v['prefix']}: «{md_escape(v['before'])}» → «{md_escape(v['after'])}»"
        two = t["two"]
        two_s = two.get("error") or ("identical" if two["body"] == "identical" and two["stories"] == "identical"
                                     else f"body: {d(two['body'])}; stories: {d(two['stories'])}")
        c = t["counts"]
        cb, ca = c["before"], c["after"]
        counts = f"{cb['comments']}, {cb['revisions']}, {cb['stories']}, {cb['media']} → {ca['comments']}, {ca['revisions']}, {ca['stories']}, {ca['media']}"
        rs = t["resave"]
        if "error" in rs:
            resave = rs["error"]
        elif rs["sameBytes"]:
            resave = "same bytes"
        else:
            resave = "; ".join(f"`{c['part']}` {c['first']}→{c['second']} B" for c in rs["changed"]) or "same parts, other zip bytes"
        out.append(f"| {r['label']} | {t['chars']:,} | {d(t['one']['body'])} | {d(t['one']['stories'])} | {two_s} | {counts} | {resave} |")
    out.append("\n### Timings (ms: median of 5 in one process, then the first, cold, run in brackets; release build, Mac)\n")
    out.append("| File | " + " | ".join(STEPS) + " |")
    out.append("|---|" + "---:|" * len(STEPS))
    for r in opened:
        s = r["audit"]["timings"]["steps"]
        out.append(f"| {r['label']} | " + " | ".join(ms(s.get(k)) for k in STEPS) + " |")
    out.append("\n### Peak memory footprint (MiB, one process per stage, each stage includes the ones before it)\n")
    out.append("| File | " + " | ".join(STAGES) + " |")
    out.append("|---|" + "---:|" * len(STAGES))
    for r in results:
        m = r["memory"]
        cells = []
        for k in STAGES:
            if k not in m:
                cells.append("")
            else:
                cells.append(mib(m[k]["footprint"]) + ("" if m[k]["ok"] else " (fails)"))
        out.append(f"| {r['label']} | " + " | ".join(cells) + " |")
    out.append("\n### Peak resident size (MiB, same runs)\n")
    out.append("| File | " + " | ".join(STAGES) + " |")
    out.append("|---|" + "---:|" * len(STAGES))
    for r in results:
        m = r["memory"]
        out.append(f"| {r['label']} | " + " | ".join(mib(m[k]["rss"]) if k in m else "" for k in STAGES) + " |")
    return "\n".join(out)


def main():
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    out = os.path.abspath(sys.argv[1])
    target = os.environ.get("CARGO_TARGET_DIR", os.path.join(ROOT, "deps/.cache/core-target"))
    measure = sys.argv[2] if len(sys.argv) > 2 else os.path.join(target, "release/examples/measure")
    generated = os.path.join(out, "generated")
    subprocess.run([measure, "generate", generated], check=True, stdout=sys.stderr)
    results = []
    for label, path in inputs(generated):
        password = PASSWORDS.get(os.path.basename(path))
        print(f"{label} …", file=sys.stderr)
        run = subprocess.run([measure, path, "audit"] + ([password] if password else []), capture_output=True, text=True, check=True)
        audit = json.loads(run.stdout)
        stages = STAGES if "refused" not in audit else ["base", "open"]
        memory = {stage: peak(measure, path, stage, password) for stage in stages}
        results.append({"label": label, "audit": audit, "memory": memory})
    scripts = script_memory(measure, os.path.join(out, "scripts"))
    with open(os.path.join(out, "results.json"), "w") as f:
        json.dump({"files": results, "scripts": scripts}, f, indent=1, ensure_ascii=False)
    print(tables(results))
    print("\n### Font memory by script on the Mac (one-paragraph HTML documents; MiB footprint)\n")
    print("| Script | pages | pdf | pdf − pages | Faces the PDF embeds |")
    print("|---|---:|---:|---:|---|")
    for name, m in scripts.items():
        pages, pdf = m["pages"]["footprint"], m["pdf"]["footprint"]
        delta = "" if pages is None or pdf is None else f"{(pdf - pages) / 1048576:+.0f}"
        print(f"| {name} | {mib(pages)} | {mib(pdf)} | {delta} | {', '.join(m['embedded'])} |")


# One short paragraph per script (the sentences of examples/measure/documents.rs). On the Mac,
# WordCraft loads whole system font families from its catalog the first time a character needs
# them, so this shows what each script's fallback costs there (iOS and Android load only what the
# host feeds instead; see the report).
SCRIPT_SAMPLES = {
    "Latin": "The quarterly report is ready for review.",
    "Cyrillic, Greek": "Квартальный отчёт готов к проверке. Η τριμηνιαία έκθεση είναι έτοιμη για έλεγχο.",
    "Arabic, Hebrew": "التقرير الفصلي جاهز للمراجعة. הדוח הרבעוני מוכן לבדיקה.",
    "Devanagari": "त्रैमासिक रिपोर्ट समीक्षा के लिए तैयार है।",
    "Thai": "รายงานรายไตรมาสพร้อมสำหรับการตรวจทานแล้ว",
    "Japanese": "四半期報告書のレビューの準備ができました。",
    "Korean": "분기 보고서를 검토할 준비가 되었습니다.",
    "Simplified Chinese": "季度报告已准备好供审阅。",
    "Emoji": "Status: ✅ done, 📈 growth, ☕ coffee.",
}


def script_memory(measure, folder):
    os.makedirs(folder, exist_ok=True)
    out = {}
    for i, (name, text) in enumerate(SCRIPT_SAMPLES.items()):
        path = os.path.join(folder, f"s{i:02d}.html")
        with open(path, "w", encoding="utf-8") as f:
            f.write(f"<!DOCTYPE html><html><head><meta charset=\"utf-8\"></head><body><p>{text}</p></body></html>")
        out[name] = {stage: peak(measure, path, stage, None) for stage in ["pages", "pdf"]}
        # The faces the PDF embeds (subset names, prefix dropped): which font files it copied.
        pdf = path[:-5] + ".pdf"
        subprocess.run([measure, path, "roundtrip", pdf], check=True, capture_output=True)
        with open(pdf, "rb") as f:
            names = re.findall(rb"/BaseFont\s*/[A-Z]{6}\+([A-Za-z0-9_.-]+)", f.read())
        out[name]["embedded"] = sorted({n.decode() for n in names if not n.endswith(b"-Identity-H")})
    return out


if __name__ == "__main__":
    main()
