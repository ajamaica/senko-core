#!/usr/bin/env python3
"""Writes the Senko Sheets test workbooks, made for the R1 plan (no third-party files).

    python3 src/shared/sheets/tools/make_test_files.py           # write files/, hostile/, structure/ and reader/
    python3 src/shared/sheets/tools/make_test_files.py --check   # rebuild in a temp dir, compare bytes

files/    small, valid workbooks for open, edit, save and reopen
hostile/  inputs the mobile limits must refuse, or that GridCraft must refuse without crashing
structure/ small, ordinary files for the package and routing checks (end records, sheet
          targets, .xls, CSV fields), each opening or refused for one structural reason
reader/   small, ordinary workbooks for Senko's GridCraft reader patches (parts shared by two
          sheets, conditional formats and hyperlinks, array formulas, two PivotTables on one
          cache, comments and threaded comments by the same people)

Every zip uses fixed timestamps, so a re-run reproduces the committed bytes. The big hostile
files are mostly zeros and compress to a few hundred KB each.
"""
import filecmp
import io
import pathlib
import random
import re
import struct
import sys
import tempfile
import warnings
import zipfile
import zlib

ROOT = pathlib.Path(__file__).resolve().parent.parent
MAIN = "http://schemas.openxmlformats.org/spreadsheetml/2006/main"
REL = "http://schemas.openxmlformats.org/officeDocument/2006/relationships"
PKG = "http://schemas.openxmlformats.org/package/2006/relationships"
CT = "http://schemas.openxmlformats.org/package/2006/content-types"
SML = "application/vnd.openxmlformats-officedocument.spreadsheetml"
DECL = '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>\n'
MIB = 1 << 20


def entry(name):
    info = zipfile.ZipInfo(name, date_time=(1980, 1, 1, 0, 0, 0))
    info.compress_type = zipfile.ZIP_DEFLATED
    info.external_attr = 0o644 << 16
    return info


def styles(num_fmts=(), xfs=(0,)):
    fmts = "".join(f'<numFmt numFmtId="{i}" formatCode="{code}"/>' for i, code in num_fmts)
    fmt_block = f'<numFmts count="{len(num_fmts)}">{fmts}</numFmts>' if num_fmts else ""
    cell_xfs = "".join(f'<xf numFmtId="{i}" fontId="0" fillId="0" borderId="0" xfId="0"'
                       + (' applyNumberFormat="1"/>' if i else "/>") for i in xfs)
    return (DECL + f'<styleSheet xmlns="{MAIN}">{fmt_block}'
            '<fonts count="1"><font><sz val="11"/><name val="Calibri"/></font></fonts>'
            '<fills count="2"><fill><patternFill patternType="none"/></fill><fill><patternFill patternType="gray125"/></fill></fills>'
            '<borders count="1"><border><left/><right/><top/><bottom/><diagonal/></border></borders>'
            '<cellStyleXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/></cellStyleXfs>'
            f'<cellXfs count="{len(xfs)}">{cell_xfs}</cellXfs>'
            '<cellStyles count="1"><cellStyle name="Normal" xfId="0" builtinId="0"/></cellStyles></styleSheet>')


def sheet(rows, extra_before="", extra_after=""):
    return (DECL + f'<worksheet xmlns="{MAIN}" xmlns:r="{REL}">{extra_before}<sheetData>{rows}</sheetData>'
            f'{extra_after}</worksheet>')


def workbook(sheets, names="", strings=None, style=None, macro=False, extra_parts=(), theme=None):
    """sheets: [(name, xml, state)]; returns the package bytes. `theme` is a theme part's XML."""
    main_ct = "application/vnd.ms-excel.sheet.macroEnabled.main+xml" if macro else f"{SML}.sheet.main+xml"
    overrides = [f'<Override PartName="/xl/workbook.xml" ContentType="{main_ct}"/>',
                 f'<Override PartName="/xl/styles.xml" ContentType="{SML}.styles+xml"/>']
    rels = [f'<Relationship Id="rIdS" Type="{REL}/styles" Target="styles.xml"/>']
    parts = {}
    sheet_xml = ""
    for i, (name, xml, state) in enumerate(sheets, start=1):
        parts[f"xl/worksheets/sheet{i}.xml"] = xml
        overrides.append(f'<Override PartName="/xl/worksheets/sheet{i}.xml" ContentType="{SML}.worksheet+xml"/>')
        rels.append(f'<Relationship Id="rId{i}" Type="{REL}/worksheet" Target="worksheets/sheet{i}.xml"/>')
        state_attr = f' state="{state}"' if state else ""
        sheet_xml += f'<sheet name="{name}" sheetId="{i}"{state_attr} r:id="rId{i}"/>'
    if strings is not None:
        items = "".join(f"<si><t>{s}</t></si>" for s in strings)
        parts["xl/sharedStrings.xml"] = DECL + f'<sst xmlns="{MAIN}" count="{len(strings)}" uniqueCount="{len(strings)}">{items}</sst>'
        overrides.append(f'<Override PartName="/xl/sharedStrings.xml" ContentType="{SML}.sharedStrings+xml"/>')
        rels.append(f'<Relationship Id="rIdT" Type="{REL}/sharedStrings" Target="sharedStrings.xml"/>')
    if theme is not None:
        parts["xl/theme/theme1.xml"] = theme
        overrides.append('<Override PartName="/xl/theme/theme1.xml" ContentType="application/vnd.openxmlformats-officedocument.theme+xml"/>')
        rels.append(f'<Relationship Id="rIdH" Type="{REL}/theme" Target="theme/theme1.xml"/>')
    if macro:
        overrides.append('<Override PartName="/xl/vbaProject.bin" ContentType="application/vnd.ms-office.vbaProject"/>')
        rels.append('<Relationship Id="rIdV" Type="http://schemas.microsoft.com/office/2006/relationships/vbaProject" Target="vbaProject.bin"/>')
        parts["xl/vbaProject.bin"] = bytes(range(256)) * 8
    defined = f"<definedNames>{names}</definedNames>" if names else ""
    parts["xl/workbook.xml"] = DECL + f'<workbook xmlns="{MAIN}" xmlns:r="{REL}"><sheets>{sheet_xml}</sheets>{defined}</workbook>'
    parts["xl/_rels/workbook.xml.rels"] = DECL + f'<Relationships xmlns="{PKG}">{"".join(rels)}</Relationships>'
    parts["xl/styles.xml"] = style or styles()
    content_types = (DECL + f'<Types xmlns="{CT}"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>'
                     '<Default Extension="xml" ContentType="application/xml"/><Default Extension="bin" ContentType="application/octet-stream"/>'
                     + "".join(overrides) + "</Types>")
    package_rels = (DECL + f'<Relationships xmlns="{PKG}"><Relationship Id="rId1" '
                    f'Type="{REL}/officeDocument" Target="xl/workbook.xml"/></Relationships>')
    out = io.BytesIO()
    with zipfile.ZipFile(out, "w") as z:
        z.writestr(entry("[Content_Types].xml"), content_types)
        z.writestr(entry("_rels/.rels"), package_rels)
        for name in ["xl/workbook.xml", "xl/_rels/workbook.xml.rels", "xl/styles.xml"] + sorted(
                n for n in parts if n not in ("xl/workbook.xml", "xl/_rels/workbook.xml.rels", "xl/styles.xml")):
            z.writestr(entry(name), parts[name])
        for name, data in extra_parts:
            with z.open(entry(name), "w", force_zip64=False) as w:
                for chunk in data:
                    w.write(chunk)
    return out.getvalue()


def c(ref, value=None, t=None, s=None, f=None, fx="", extra=""):
    """A cell. `f` is formula text; `fx` is a raw formula element (shared formulas)."""
    attrs = f' r="{ref}"' + (f' t="{t}"' if t else "") + (f' s="{s}"' if s else "")
    body = (fx or (f"<f>{f}</f>" if f else "")) + (f"<v>{value}</v>" if value is not None else "") + extra
    return f"<c{attrs}>{body}</c>" if body else f"<c{attrs}/>"


def row(n, *cells):
    return f'<row r="{n}">{"".join(cells)}</row>'


def zeros(total):
    block = bytes(MIB)
    for _ in range(total // MIB):
        yield block
    if total % MIB:
        yield bytes(total % MIB)


def mostly_zeros(total):
    """`total` bytes that compress about 500:1: 1 KiB of seeded noise in every MiB of zeros, so a
    size probe trips its size cap and never the ratio cap."""
    block = bytes(MIB - 1024) + random.Random(2).randbytes(1024)
    for _ in range(total // MIB):
        yield block
    if total % MIB:
        yield block[: total % MIB]


def plain_sheet():
    return [("Sheet1", sheet(row(1, c("A1", 1))), None)]


def patch_size(data, name, size):
    """Rewrites the uncompressed size of `name` in its local header and central directory record."""
    raw = bytearray(data)
    encoded = name.encode()
    local = raw.find(b"PK\x03\x04")
    while local != -1:
        n = struct.unpack_from("<H", raw, local + 26)[0]
        if raw[local + 30:local + 30 + n] == encoded:
            struct.pack_into("<I", raw, local + 22, size)
            break
        local = raw.find(b"PK\x03\x04", local + 4)
    central = raw.find(b"PK\x01\x02")
    while central != -1:
        n = struct.unpack_from("<H", raw, central + 28)[0]
        if raw[central + 46:central + 46 + n] == encoded:
            struct.pack_into("<I", raw, central + 24, size)
            break
        central = raw.find(b"PK\x01\x02", central + 4)
    return bytes(raw)


def to_zip64(data, entries=None):
    """Moves the end record's counts into ZIP64 records (the classic record then says 0xFFFF)."""
    at = data.rfind(b"PK\x05\x06")
    _, total, cd_size, cd_offset, _ = struct.unpack_from("<HHIIH", data, at + 8)
    entries = total if entries is None else entries
    record = struct.pack("<IQHHIIQQQQ", 0x06064B50, 44, 45, 45, 0, 0, entries, entries, cd_size, cd_offset)
    locator = struct.pack("<IIQI", 0x07064B50, 0, at, 1)
    end = struct.pack("<IHHHHIIH", 0x06054B50, 0, 0, 0xFFFF, 0xFFFF, cd_size, cd_offset, 0)
    return data[:at] + record + locator + end


def cell_flood(cell="<c/>"):
    """1,048,592 cells in 65,537 rows of 16. Empty cells keep the node count (elements plus
    attributes) under its cap, so the cell cap is what trips."""
    return "".join(f'<row r="{r}">' + cell * 16 + "</row>" for r in range(1, 65538))


def files(out):
    d = out / "files"
    d.mkdir(parents=True, exist_ok=True)
    # Values of every kind: shared strings, numbers, a boolean, an error, an inline string.
    (d / "f01-values.xlsx").write_bytes(workbook(
        [("Data", sheet(row(1, c("A1", 0, t="s"), c("B1", 42), c("C1", "0.1"))
                        + row(2, c("A2", 1, t="b"), c("B2", "#N/A", t="e"),
                              c("C2", t="inlineStr", extra="<is><t>inline</t></is>"))
                        + row(3, c("A3", 1, t="s"), c("B3", "-1234.5"))), None)],
        strings=["Name", "Total"]))
    # Formulas with cached results: a plain one, a SUM, and a shared group C1:C3.
    (d / "f02-formulas.xlsx").write_bytes(workbook(
        [("Formulas", sheet(row(1, c("A1", 1), c("B1", 2, f="A1*2"), c("C1", 2, fx='<f t="shared" ref="C1:C3" si="0">A1+1</f>'))
                            + row(2, c("A2", 2), c("B2", 6, f="SUM(A1:A3)"), c("C2", 3, fx='<f t="shared" si="0"/>'))
                            + row(3, c("A3", 3), c("C3", 4, fx='<f t="shared" si="0"/>'))), None)]))
    # Number formats: custom codes and built-in ids 14 (short date) and 15.
    (d / "f03-formats.xlsx").write_bytes(workbook(
        [("Formats", sheet(row(1, c("A1", "1234.5", s=1), c("B1", "0.125", s=2), c("C1", 45000, s=3), c("D1", 45000, s=4),
                               c("E1", "-5", s=5))), None)],
        style=styles(num_fmts=[(164, "#,##0.00"), (165, "0.0%"), (166, "[Red]0.00")], xfs=(0, 164, 165, 14, 15, 166))))
    # Layout: a merge, a frozen pane, and hidden and very hidden sheets.
    (d / "f04-layout.xlsx").write_bytes(workbook(
        [("Layout", sheet(row(1, c("A1", 0, t="s")) + row(2, c("B2", 7)),
                          extra_before='<sheetViews><sheetView workbookViewId="0"><pane xSplit="1" ySplit="1" '
                                       'topLeftCell="B2" activePane="bottomRight" state="frozen"/></sheetView></sheetViews>',
                          extra_after='<mergeCells count="1"><mergeCell ref="A1:C1"/></mergeCells>'), None),
         ("Hidden", sheet(""), "hidden"), ("Secret", sheet(""), "veryHidden")],
        strings=["Title"]))
    # A macro-enabled workbook with a (dummy) VBA project part.
    (d / "f05-macro.xlsm").write_bytes(workbook([("Sheet1", sheet(row(1, c("A1", 1))), None)], macro=True))
    # Defined names, workbook and sheet scope.
    (d / "f06-names.xlsx").write_bytes(workbook(
        [("Sheet1", sheet(row(1, c("A1", 10), c("A2", 20))), None)],
        names='<definedName name="Rate">0.07</definedName>'
              '<definedName name="Items" localSheetId="0">Sheet1!$A$1:$A$2</definedName>'))
    # Unicode in a sheet name and in strings.
    (d / "f07-unicode.xlsx").write_bytes(workbook(
        [("Données é", sheet(row(1, c("A1", 0, t="s"), c("B1", 1, t="s"))), None)],
        strings=["日本語", "✓ € 😀"]))
    (d / "f08-data.csv").write_bytes(b"Region,Sales\nNorth,10\nSouth,20.5\n")
    viewer_files(d)


def office_theme():
    """A theme part with Office's 2013-2022 colours, so theme colours resolve against the file."""
    slots = [("dk1", '<a:sysClr val="windowText" lastClr="000000"/>'), ("lt1", '<a:sysClr val="window" lastClr="FFFFFF"/>'),
             ("dk2", "44546A"), ("lt2", "E7E6E6"), ("accent1", "4472C4"), ("accent2", "ED7D31"), ("accent3", "A5A5A5"),
             ("accent4", "FFC000"), ("accent5", "5B9BD5"), ("accent6", "70AD47"), ("hlink", "0563C1"), ("folHlink", "954F72")]
    colors = "".join(f"<a:{n}>{v if v.startswith('<') else f'<a:srgbClr val=\"{v}\"/>'}</a:{n}>" for n, v in slots)
    return (DECL + '<a:theme xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" name="Office Theme"><a:themeElements>'
            f'<a:clrScheme name="Office">{colors}</a:clrScheme><a:fontScheme name="Office">'
            '<a:majorFont><a:latin typeface="Calibri Light"/><a:ea typeface=""/><a:cs typeface=""/></a:majorFont>'
            '<a:minorFont><a:latin typeface="Calibri"/><a:ea typeface=""/><a:cs typeface=""/></a:minorFont></a:fontScheme>'
            '</a:themeElements></a:theme>')


def styled_sheet_styles():
    """Fonts, fills, borders and alignments of every kind a viewer draws (f09-styles.xlsx)."""
    fonts = ['<font><sz val="11"/><name val="Calibri"/></font>',
             '<font><b/><i/><sz val="14"/><color rgb="FF1F4E79"/><name val="Arial"/></font>',
             '<font><strike/><u/><sz val="11"/><color theme="4" tint="0.39997558519241921"/><name val="Calibri"/></font>',
             '<font><u val="double"/><sz val="12"/><color theme="5" tint="-0.249977111117893"/><name val="Times New Roman"/></font>',
             '<font><sz val="11"/><color indexed="10"/><name val="Calibri"/></font>',
             '<font><sz val="11"/><color theme="1"/><name val="Calibri"/></font>']
    fills = ['<fill><patternFill patternType="none"/></fill>', '<fill><patternFill patternType="gray125"/></fill>',
             '<fill><patternFill patternType="solid"><fgColor rgb="FFFFFF00"/><bgColor indexed="64"/></patternFill></fill>',
             '<fill><patternFill patternType="solid"><fgColor theme="4" tint="0.79998168889431442"/><bgColor indexed="64"/></patternFill></fill>',
             '<fill><patternFill patternType="darkGrid"><fgColor rgb="FF00B050"/><bgColor rgb="FFFFFFFF"/></patternFill></fill>',
             '<fill><gradientFill degree="90"><stop position="0"><color rgb="FF5B9BD5"/></stop>'
             '<stop position="1"><color rgb="FFFFFFFF"/></stop></gradientFill></fill>',
             '<fill><patternFill patternType="solid"><fgColor indexed="44"/><bgColor indexed="64"/></patternFill></fill>']

    def side(tag, style=None, color=""):
        return f'<{tag} style="{style}">{color}</{tag}>' if style else f"<{tag}/>"

    borders = ['<border><left/><right/><top/><bottom/><diagonal/></border>',
               '<border>' + "".join(side(t, "thin") for t in ("left", "right", "top", "bottom")) + '<diagonal/></border>',
               '<border>' + side("left", "medium", '<color rgb="FFFF0000"/>') + side("right", "thick", '<color theme="9"/>')
               + side("top", "dashed", '<color indexed="12"/>') + side("bottom", "dotted", '<color auto="1"/>') + '<diagonal/></border>']
    rest = ["double", "hair", "mediumDashed", "dashDot", "mediumDashDot", "dashDotDot", "mediumDashDotDot", "slantDashDot"]
    borders += ['<border><left/><right/><top/>' + side("bottom", s, '<color rgb="FF7030A0"/>') + '<diagonal/></border>' for s in rest]

    def xf(font=0, fill=0, border=0, fmt=0, align=""):
        applied = (' applyFont="1"' if font else "") + (' applyFill="1"' if fill else "") + (' applyBorder="1"' if border else "") \
            + (' applyNumberFormat="1"' if fmt else "") + (' applyAlignment="1"' if align else "")
        body = f"<alignment {align}/>" if align else ""
        return (f'<xf numFmtId="{fmt}" fontId="{font}" fillId="{fill}" borderId="{border}" xfId="0"{applied}'
                + (f">{body}</xf>" if body else "/>"))

    xfs = [xf(), xf(font=1), xf(font=2), xf(font=3), xf(font=4)]                    # 0-4
    xfs += [xf(fill=f) for f in range(2, 7)]                                         # 5-9
    xfs += [xf(border=b) for b in range(1, 11)]                                      # 10-19
    xfs += [xf(align='horizontal="center" vertical="center"'),                       # 20
            xf(align='horizontal="right" vertical="top" wrapText="1"'),              # 21
            xf(align='horizontal="left" indent="2"'),                                # 22
            xf(align='textRotation="45"'), xf(align='textRotation="120"'),           # 23, 24
            xf(align='textRotation="255"'), xf(align='shrinkToFit="1"'),             # 25, 26
            xf(font=1, fmt=164),                                                     # 27
            xf(align='horizontal="justify" vertical="distributed"'),                 # 28
            xf(font=5)]                                                              # 29
    return (DECL + f'<styleSheet xmlns="{MAIN}"><numFmts count="1"><numFmt numFmtId="164" formatCode="[Red]0.00"/></numFmts>'
            f'<fonts count="{len(fonts)}">{"".join(fonts)}</fonts><fills count="{len(fills)}">{"".join(fills)}</fills>'
            f'<borders count="{len(borders)}">{"".join(borders)}</borders>'
            '<cellStyleXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/></cellStyleXfs>'
            f'<cellXfs count="{len(xfs)}">{"".join(xfs)}</cellXfs>'
            '<cellStyles count="1"><cellStyle name="Normal" xfId="0" builtinId="0"/></cellStyles></styleSheet>')


def viewer_files(d):
    """Ordinary workbooks for the native viewer's query (R2): styles, sizes, sheet tabs."""
    words = ["Bold Arial", "Underlined", "Double", "Red", "Automatic", "Theme fill", "Borders", "Center",
             "Wrap this long text in the cell", "Indent", "Up 45", "Down 30", "Stacked", "Shrink", "Justify", "Left"]
    s = {w: str(i) for i, w in enumerate(words)}
    # Styles: row 1 fonts, row 2 fills (empty filled cells are drawn too), row 3 borders, row 4
    # alignments, row 5 general alignment by kind with the default style.
    styled = (row(1, c("A1", s["Bold Arial"], t="s", s=1), c("B1", s["Underlined"], t="s", s=2), c("C1", s["Double"], t="s", s=3),
                  c("D1", s["Red"], t="s", s=4), c("E1", s["Automatic"], t="s", s=29))
              + row(2, c("A2", s=5), c("B2", s["Theme fill"], t="s", s=6), c("C2", s=7), c("D2", s=8), c("E2", 1, s=9))
              + row(3, c("A3", s=10), c("B3", s["Borders"], t="s", s=11), *[c(f"{chr(ord('C') + i)}3", s=12 + i) for i in range(8)])
              + row(4, c("A4", s["Center"], t="s", s=20), c("B4", s["Wrap this long text in the cell"], t="s", s=21),
                    c("C4", s["Indent"], t="s", s=22), c("D4", s["Up 45"], t="s", s=23), c("E4", s["Down 30"], t="s", s=24),
                    c("F4", s["Stacked"], t="s", s=25), c("G4", s["Shrink"], t="s", s=26), c("H4", "-5", s=27),
                    c("I4", s["Justify"], t="s", s=28))
              + row(5, c("A5", 42), c("B5", s["Left"], t="s"), c("C5", 1, t="b"), c("D5", "#DIV/0!", t="e"), c("F5", s=1)))
    (d / "f09-styles.xlsx").write_bytes(workbook([("Styles", sheet(styled), None)], strings=words,
                                                 style=styled_sheet_styles(), theme=office_theme()))
    # Sizes: custom and hidden rows and columns, frozen panes, right to left, no gridlines, zoom,
    # and tab colours on a visible, a hidden and a very hidden sheet.
    view = ('<sheetPr><tabColor theme="4" tint="-0.249977111117893"/></sheetPr>'
            '<sheetViews><sheetView rightToLeft="1" showGridLines="0" zoomScale="125" zoomScaleNormal="125" workbookViewId="0">'
            '<pane xSplit="2" ySplit="3" topLeftCell="C4" activePane="bottomRight" state="frozen"/></sheetView></sheetViews>'
            '<sheetFormatPr defaultRowHeight="15"/>'
            '<cols><col min="1" max="1" width="20.7109375" customWidth="1"/><col min="2" max="3" width="5.7109375" customWidth="1"/>'
            '<col min="4" max="4" width="8.7109375" hidden="1" customWidth="1"/><col min="5" max="5" width="9.140625" hidden="1"/>'
            '<col min="6" max="8" width="30.7109375" customWidth="1"/></cols>')
    sized = (row(1, c("A1", 0, t="s"), c("B1", 1, t="s")).replace('<row r="1">', '<row r="1" ht="30" customHeight="1">')
             + '<row r="2" ht="30" customHeight="1"/><row r="3" ht="15" hidden="1"/>'
             + row(4, c("A4", 10), c("F4", 20))
             + '<row r="5" ht="7.5" customHeight="1"/><row r="6" hidden="1"/><row r="7" hidden="1"/><row r="8" hidden="1"/>'
             + '<row r="10" ht="409.5" customHeight="1"/>')
    (d / "f10-sizes.xlsx").write_bytes(workbook(
        [("Sizes", sheet(sized, extra_before=view), None),
         ("Archive", sheet("", extra_before='<sheetPr><tabColor rgb="FF00B050"/></sheetPr>'), "hidden"),
         ("Vault", sheet("", extra_before='<sheetPr><tabColor indexed="10"/></sheetPr>'), "veryHidden")],
        strings=["Item", "Qty"], theme=office_theme()))
    # Workbooks whose Normal font isn't Calibri 11: Arial 10 (older Excel, Google Sheets) with a
    # default column width, and Aptos Narrow 11 (Excel 365). A bold header uses the same face.
    for name, face, size, scheme, sheet_format in (
            ("f12-arial-default.xlsx", "Arial", 10, "", '<sheetFormatPr defaultColWidth="12.7109375" defaultRowHeight="12.75"/>'),
            ("f13-aptos-default.xlsx", "Aptos Narrow", 11, '<scheme val="minor"/>',
             '<sheetFormatPr defaultColWidth="9.140625" defaultRowHeight="15"/>')):
        fonts = (f'<font><sz val="{size}"/><name val="{face}"/><family val="2"/>{scheme}</font>'
                 f'<font><b/><sz val="{size}"/><name val="{face}"/><family val="2"/>{scheme}</font>')
        style = (DECL + f'<styleSheet xmlns="{MAIN}"><fonts count="2">{fonts}</fonts>'
                 '<fills count="2"><fill><patternFill patternType="none"/></fill><fill><patternFill patternType="gray125"/></fill></fills>'
                 '<borders count="1"><border><left/><right/><top/><bottom/><diagonal/></border></borders>'
                 '<cellStyleXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/></cellStyleXfs>'
                 '<cellXfs count="2"><xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0"/>'
                 '<xf numFmtId="0" fontId="1" fillId="0" borderId="0" xfId="0" applyFont="1"/></cellXfs>'
                 '<cellStyles count="1"><cellStyle name="Normal" xfId="0" builtinId="0"/></cellStyles></styleSheet>')
        cells = (row(1, c("A1", 0, t="s", s=1), c("B1", 1, t="s", s=1)) + row(2, c("A2", 2, t="s"), c("B2", 10)))
        (d / name).write_bytes(workbook(
            [("Sales", sheet(cells, extra_before=sheet_format + '<cols><col min="1" max="1" width="20.7109375" customWidth="1"/></cols>'), None)],
            strings=["Region", "Sales", "North"], style=style))
    # More custom row heights than a layout lists (65,536 runs per axis): 65,537 rows whose
    # heights alternate, so each row is a run of its own.
    rows = "".join(f'<row r="{r}" ht="{18 if r % 2 else 21}" customHeight="1"/>' for r in range(2, 65539))
    (d / "f11-row-heights.xlsx").write_bytes(workbook(
        [("Rows", sheet('<row r="1" ht="21" customHeight="1"><c r="A1" t="s"><v>0</v></c></row>' + rows), None)],
        strings=["Heights"]))


def hostile(out):
    d = out / "hostile"
    d.mkdir(parents=True, exist_ok=True)
    good = workbook(plain_sheet())
    (d / "h01-not-a-zip.xlsx").write_bytes(b"This is plain text, not a workbook.\n")
    (d / "h02-truncated.xlsx").write_bytes(good[: len(good) // 2])
    (d / "h03-ole-not-a-workbook.xlsx").write_bytes(bytes.fromhex("D0CF11E0A1B11AE1") + bytes(504))
    # 200 MiB at about 500:1: over the 48 MiB total, under the 256 MiB part cap and the ratio cap.
    (d / "h04-zip-bomb.xlsx").write_bytes(workbook(plain_sheet(), extra_parts=[("xl/media/bomb.bin", mostly_zeros(200 * MIB))]))
    # 32 MiB of zeros: under every size cap, but compressed more than 1,000:1.
    (d / "h05-ratio.xlsx").write_bytes(workbook(plain_sheet(), extra_parts=[("xl/media/dense.bin", zeros(32 * MIB))]))
    # One part declared at 256 MiB plus one byte, at about 500:1.
    (d / "h06-part-over-256mib.xlsx").write_bytes(workbook(plain_sheet(), extra_parts=[("xl/media/big.bin", mostly_zeros(256 * MIB + 1))]))
    # 1,048,592 cells in one worksheet.
    h07 = workbook([("Big", sheet(cell_flood()), None)])
    (d / "h07-cell-flood.xlsx").write_bytes(h07)
    blob = workbook(plain_sheet(), extra_parts=[("xl/media/blob.bin", [bytes(range(256)) * 4])])
    (d / "h08-size-under-reported.xlsx").write_bytes(patch_size(blob, "xl/media/blob.bin", 100))
    (d / "h09-size-over-reported.xlsx").write_bytes(patch_size(blob, "xl/media/blob.bin", 8000))
    dup = io.BytesIO(good)
    with zipfile.ZipFile(dup, "a") as z:
        with warnings.catch_warnings():
            warnings.simplefilter("ignore")
            z.writestr(entry("xl/styles.xml"), "<duplicate/>")
    h10 = dup.getvalue()
    (d / "h10-duplicate-names.xlsx").write_bytes(h10)
    (d / "h11-duplicate-names-case.xlsx").write_bytes(workbook(plain_sheet(), extra_parts=[
        ("xl/media/image.bin", [b"one"]), ("xl/media/IMAGE.bin", [b"two"])]))
    deep = DECL + f'<workbook xmlns="{MAIN}">' + "<x>" * 100_000 + "</x>" * 100_000 + "</workbook>"
    deep_zip = io.BytesIO()
    with zipfile.ZipFile(io.BytesIO(good)) as src, zipfile.ZipFile(deep_zip, "w") as z:
        for info in src.infolist():
            z.writestr(entry(info.filename), deep if info.filename == "xl/workbook.xml" else src.read(info.filename))
    (d / "h12-deep-nesting.xlsx").write_bytes(deep_zip.getvalue())
    h13 = workbook(plain_sheet(), extra_parts=[(f"customXml/item{i}.xml", [b"<a/>"]) for i in range(10_001)])
    (d / "h13-too-many-entries.xlsx").write_bytes(h13)
    # Bytes before the archive: the zip crate finds it anyway and GridCraft opens it.
    (d / "h14-prefix-ratio.xlsx").write_bytes(b"x" + (d / "h05-ratio.xlsx").read_bytes())
    (d / "h15-prefix-cell-flood.xlsx").write_bytes(b"x" + h07)
    (d / "h16-prefix-entries.xlsx").write_bytes(b"x" + h13)
    # GridCraft reads any input that starts with a data-descriptor signature as a package.
    (d / "h17-descriptor-entries.csv").write_bytes(b"PK\x07\x08" + h13)
    # The cell flood in a worksheet part outside xl/worksheets/ (GridCraft follows the relationship).
    moved = workbook([("Big", sheet(cell_flood()), None)])
    (d / "h18-sheet-outside-worksheets.xlsx").write_bytes(rename_part(moved, "xl/worksheets/sheet1.xml", "xl/s1.xml"))
    # The cell flood with a non-ASCII namespace prefix on every cell.
    prefix = "é"
    (d / "h19-prefixed-cells.xlsx").write_bytes(workbook([("Big", sheet(cell_flood(f"<{prefix}:c/>")).replace(
        "<worksheet ", f'<worksheet xmlns:{prefix}="{MAIN}" ', 1), None)]))
    # 2,097,153 elements in one row, no cells: a DOM GridCraft would build in full.
    noise = random.Random(3)
    elements = "".join("<x/>" if i % 256 else "<x" + "".join(noise.choices("abcdefghijklmnopqrstuvwxyz", k=8)) + "/>"
                       for i in range(2_097_153))
    (d / "h20-element-flood.xlsx").write_bytes(workbook([("Wide", sheet(f"<row>{elements}</row>"), None)]))
    # An ODS whose repeats expand to 2,000,000 cells: GridCraft's own import cap refuses it.
    (d / "h21-ods-repeats.ods").write_bytes(ods_package(
        '<table:table table:name="Sheet1"><table:table-row table:number-rows-repeated="2000">'
        '<table:table-cell table:number-columns-repeated="1000" office:value-type="float" office:value="1"/>'
        "</table:table-row></table:table>"))
    # h10's exact duplicate behind ZIP64 end records.
    (d / "h22-zip64-duplicate-names.xlsx").write_bytes(to_zip64(h10))
    # xl/styles.xml and /xl/styles.xml: GridCraft drops the leading slash, so the names collide.
    (d / "h23-duplicate-names-slash.xlsx").write_bytes(workbook(plain_sheet(), extra_parts=[
        ("/xl/styles.xml", [b"<duplicate/>"])]))
    # h10 with a decoy end record in the real one's comment: the zip crate skips the decoy.
    real_end = h10.rfind(b"PK\x05\x06")
    _, total, _, _, _ = struct.unpack_from("<HHIIH", h10, real_end + 8)
    decoy = struct.pack("<IHHHHIIH", 0x06054B50, 0, 0, total - 1, total - 1, 0, len(h10) + 22, 0)
    (d / "h24-decoy-end-record.xlsx").write_bytes(
        h10[: real_end + 20] + struct.pack("<H", len(decoy)) + decoy)
    # ZIP64 end records that claim 1,300,000 entries over a six-entry directory.
    (d / "h25-zip64-entry-count.xlsx").write_bytes(to_zip64(good, entries=1_300_000))
    # A 200,001-character formula: GridCraft overflows an 8 MiB stack on it and aborts.
    (d / "h26-long-formula.xlsx").write_bytes(workbook([("Sheet1", sheet(row(1, c("A1", 1, f="1+" * 100_000 + "1"))), None)]))
    # A 30,001-character formula in runs of 6,000 split by comments, which GridCraft joins.
    split = "<!---->".join(["1+" * 3_000] * 5) + "1"
    (d / "h27-formula-split.xlsx").write_bytes(workbook([("Sheet1", sheet(row(1, c("A1", 1, f=split))), None)]))
    # An 8,000-character shared formula and 3,000 followers: GridCraft copies its tree into each.
    master = "A1+" * 2_666 + "A1"
    followers = "".join(row(r, c(f"B{r}", 1, fx='<f t="shared" si="0"/>')) for r in range(2, 3_002))
    (d / "h28-shared-formula-copies.xlsx").write_bytes(workbook([("Sheet1", sheet(
        row(1, c("B1", 1, fx=f'<f t="shared" ref="B1:B3001" si="0">{master}</f>')) + followers), None)]))
    # R5: the .xls shapes the BIFF pre-scan refuses (see the functions).
    (d / "h29-xls-shared-formula-copies.xls").write_bytes(xls_shared_formula_flood())
    (d / "h30-xls-formula-decoding.xls").write_bytes(xls_decoding_flood())
    (d / "h31-xls-record-walk.xls").write_bytes(xls_record_walk())
    (d / "h32-xls-many-books.xls").write_bytes(xls_many_books())


def add_stored(data, name, body):
    """Appends one part stored without compression, so its bytes appear in the file as they are."""
    out = io.BytesIO(data)
    info = entry(name)
    info.compress_type = zipfile.ZIP_STORED
    with zipfile.ZipFile(out, "a") as z:
        z.writestr(info, body)
    return out.getvalue()


def end_record(data):
    """The archive's own end record (no ZIP64, no comment), as 22 bytes."""
    at = data.rfind(b"PK\x05\x06")
    assert at == len(data) - 22, "the end record closes the file"
    return data[at:]


def compound_stream(stream):
    """A compound (OLE2) file, version 3 with 512-byte sectors, whose root storage holds one
    `Workbook` stream of any size (padded to at least 4,096 bytes, the smallest size kept in
    regular sectors, as Excel pads): FAT sectors first, then the directory, then the stream."""
    stream = stream.ljust(max(4096, -(-len(stream) // 512) * 512), b"\0")
    data_sectors = len(stream) // 512
    fat_count = 1
    while fat_count * 128 < fat_count + 1 + data_sectors:
        fat_count += 1
    assert fat_count <= 109, "the header's DIFAT holds 109 FAT sectors"
    free, end, fat_sector, none = 0xFFFFFFFF, 0xFFFFFFFE, 0xFFFFFFFD, 0xFFFFFFFF
    directory_at, stream_at = fat_count, fat_count + 1
    header = (bytes.fromhex("D0CF11E0A1B11AE1") + bytes(16)
              + struct.pack("<HHHHH", 0x003E, 3, 0xFFFE, 9, 6) + bytes(6)
              + struct.pack("<IIIIIIIII", 0, fat_count, directory_at, 0, 4096, end, 0, end, 0)
              + struct.pack(f"<{fat_count}I", *range(fat_count)) + struct.pack("<I", free) * (109 - fat_count))
    fat = [fat_sector] * fat_count + [end] + [stream_at + i + 1 for i in range(data_sectors - 1)] + [end]
    fat += [free] * (fat_count * 128 - len(fat))

    def directory_entry(name, kind, child, start, size):
        encoded = (name + "\0").encode("utf-16-le") if name else b""
        return struct.pack("<64sHBBIII16sIQQIQ", encoded, len(encoded), kind, 1, none, none, child,
                           bytes(16), 0, 0, 0, start, size)

    directory = (directory_entry("Root Entry", 5, 1, end, 0) + directory_entry("Workbook", 2, none, stream_at, len(stream))
                 + directory_entry("", 0, none, 0, 0) * 2)
    return header + struct.pack(f"<{len(fat)}I", *fat) + directory + stream


def biff(record_id, payload):
    """One BIFF8 record; a payload over 8,224 bytes goes on in Continue records."""
    out = struct.pack("<HH", record_id, min(len(payload), 8224)) + payload[:8224]
    for at in range(8224, len(payload), 8224):
        part = payload[at:at + 8224]
        out += struct.pack("<HH", 0x003C, len(part)) + part
    return out


def biff_bof(kind):
    """BOF: BIFF8, workbook globals (5) or a worksheet (16)."""
    return biff(0x0809, struct.pack("<HHHHII", 0x0600, kind, 0x0DBB, 0x07CC, 0, 0x06))


def biff_string(text, length="<B"):
    """A string with its count and a compressed (Latin-1) flag byte."""
    raw = text.encode("latin-1")
    return struct.pack(length, len(raw)) + b"\0" + raw


def biff_formula(row_, col, rgce, cached=0.0):
    """FORMULA: the cell, its cached number and its tokens."""
    return biff(0x0006, struct.pack("<HHH", row_, col, 0) + struct.pack("<d", cached) + struct.pack("<HIH", 0, 0, len(rgce)) + rgce)


def ptg_exp(row_, col):
    """PtgExp: this cell uses the shared formula whose first cell is (row, col)."""
    return struct.pack("<BHH", 0x01, row_, col)


def ptg_ref(row_, col, relative=False):
    """PtgRef (absolute) or PtgRefN (row and column offsets, in a shared formula)."""
    flags = 0xC000 if relative else 0
    return struct.pack("<BHH", 0x2C if relative else 0x24, row_ & 0xFFFF, (col & 0x3FFF) | flags)


def ptg_sum(count):
    """PtgFuncVar SUM over the `count` operands before it."""
    return struct.pack("<BBH", 0x22, count, 4)


def xls_workbook(sheets, strings=(), extra_globals=b""):
    """A BIFF8 Workbook stream: globals (sheets, shared strings, `extra_globals`), then each
    sheet's substream. `sheets` is [(name, records)]."""
    sst = b""
    if strings:
        sst = biff(0x00FC, struct.pack("<II", len(strings), len(strings)) + b"".join(biff_string(s, "<H") for s in strings))
    bound = lambda pos, name: biff(0x0085, struct.pack("<IBB", pos, 0, 0) + biff_string(name))
    head = biff_bof(5)
    tail = extra_globals + sst + biff(0x000A, b"")
    size = len(head) + sum(len(bound(0, name)) for name, _ in sheets) + len(tail)
    positions, bodies = [], []
    for _, records in sheets:
        positions.append(size + sum(len(b) for b in bodies))
        bodies.append(biff_bof(16) + records + biff(0x000A, b""))
    return head + b"".join(bound(pos, name) for pos, (name, _) in zip(positions, sheets)) + tail + b"".join(bodies)


def shared_formula_sheet(master, followers):
    """A sheet whose A1 holds a shared formula (`master`, its tokens) and A2 down to row
    `followers` + 1 use it, as Excel writes a filled-down formula."""
    records = biff_formula(0, 0, ptg_exp(0, 0))
    records += biff(0x04BC, struct.pack("<HHBBBB", 0, followers, 0, 0, 0, min(followers + 1, 255)) + struct.pack("<H", len(master)) + master)
    for r in range(1, followers + 1):
        records += biff_formula(r, 0, ptg_exp(0, 0))
    return records


def legacy_workbook():
    """An ordinary Excel 97-2003 workbook: on `Data`, values from the shared strings, a SUM, and a
    shared formula `B*Rate` filled down two rows (`Rate` a defined name for Data!$B$1); on
    `Summary`, a reference to Data!B4. Every formula kind the pre-scan charges, small."""
    strings = ["Item", "Qty", "Tea", "Rice", "Total"]
    label = lambda r, c, i: biff(0x00FD, struct.pack("<HHHI", r, c, 0, i))
    number = lambda r, c, v: biff(0x0203, struct.pack("<HHHd", r, c, 0, v))
    data = (label(0, 0, 0) + label(0, 1, 1) + number(0, 2, 1.5) + label(1, 0, 2) + number(1, 1, 3) + label(2, 0, 3) + number(2, 1, 5)
            + label(3, 0, 4) + biff_formula(3, 1, struct.pack("<BHHHH", 0x25, 1, 2, 1, 1) + struct.pack("<BBH", 0x19, 0x10, 0), 8))
    # C2:C3 = B * Rate, one shared formula (B is one column left of C).
    times_rate = ptg_ref(0, -1, relative=True) + struct.pack("<BI", 0x23, 1) + bytes([0x05])
    data += biff_formula(1, 2, ptg_exp(1, 2), 4.5) + biff(0x04BC, struct.pack("<HHBBBB", 1, 2, 2, 2, 0, 2)
                                                          + struct.pack("<H", len(times_rate)) + times_rate)
    data += biff_formula(2, 2, ptg_exp(1, 2), 7.5)
    summary = biff_formula(0, 0, struct.pack("<BHHH", 0x3A, 0, 3, 1), 8)
    links = (biff(0x01AE, struct.pack("<HH", 2, 0x0401)) + biff(0x0017, struct.pack("<Hhhh", 1, 0, 0, 0))
             + biff(0x0018, struct.pack("<HBBHHH4x", 0, 0, 4, 7, 0, 0) + b"\0Rate" + struct.pack("<BHHH", 0x3A, 0, 0, 2)))
    return compound_stream(xls_workbook([("Data", data), ("Summary", summary)], strings, links))


def xls_shared_formula_flood():
    """h29: the `.xls` shape the R1 review measured at 1.6 GB from 81 KB. A shared formula of 7,964
    characters, SUM of eight SUMs of 99 references to $IV$65536 (3,996 token bytes), is used by
    2,500 more cells (31 bytes each). Read, each cell keeps its own copy of the text and its tree
    (about 70 bytes per character: about 1.4 GB). The pre-scan charges each follower the master's
    characters and refuses the file at the 129th."""
    inner = ptg_ref(65535, 255) * 99 + ptg_sum(99)
    master = inner * 8 + ptg_sum(8)
    return compound_stream(xls_workbook([("Data", shared_formula_sheet(master, 2500))]))


def xls_decoding_flood():
    """h30: a shared formula that prints as `1` but is 16,379 token bytes (1, then 4,094
    PtgAttrSpace tokens), used by 601 cells: each would decode the whole master again (9.4 MiB of
    tokens, over the 8 MiB the pre-scan allows) while keeping almost nothing."""
    master = struct.pack("<BH", 0x1E, 1) + struct.pack("<BBH", 0x19, 0x40, 1) * 4094
    return compound_stream(xls_workbook([("Data", shared_formula_sheet(master, 600))]))


def xls_record_walk():
    """h31: 256 worksheets whose BoundSheet records point at 256 back-to-back BOFs, with no EOF,
    then 16,384 empty records (id 0, length 0) to the end of the stream (a 77 KB file). Each
    sheet's walk runs on to the end of the stream (the BOFs after it only nest deeper), so walking
    every sheet reads about 4.2 million records from 77 KB, and the walk grows with sheets times
    the tail. The pre-scan's record budget (twice what the stream can hold) refuses it while
    walking the second sheet."""
    sheets = 256
    # Names of one length keep every record on a 4-byte boundary, so the zero padding the
    # compound file adds reads as more empty records.
    bound = lambda pos, i: biff(0x0085, struct.pack("<IBB", pos, 0, 0) + biff_string(f"S{i:03}"))
    head = biff_bof(5)
    size = len(head) + sum(len(bound(0, i)) for i in range(sheets)) + 4
    bof = biff_bof(16)
    globals_ = head + b"".join(bound(size + i * len(bof), i) for i in range(sheets)) + biff(0x000A, b"")
    assert len(globals_) == size and size % 4 == 0
    return compound_stream(globals_ + bof * sheets + struct.pack("<HH", 0, 0) * 16_384)


def xls_many_books():
    """h32: 1,025 SupBook records (8 bytes each) in the globals of an otherwise empty workbook:
    one more external workbook than the pre-scan allows. The reader keeps a table for each, with
    no cap of its own (a 48 MiB stream of them is about 6 million tables)."""
    books = biff(0x01AE, struct.pack("<HH", 1, 0x0401)) * 1_025
    return compound_stream(xls_workbook([("Data", b"")], (), books))


def structure(out):
    """Small, ordinary files for the package and routing checks: each opens, or is refused for one
    structural reason. None of them is large or built to exhaust anything."""
    d = out / "structure"
    d.mkdir(parents=True, exist_ok=True)
    good = workbook(plain_sheet())
    # A normal workbook: one end record, and it validates.
    (d / "s01-one-end-record.xlsx").write_bytes(good)
    # A workbook with a small zip stored uncompressed inside it (an embedded package): the inner
    # zip's end record shows up in the outer file's bytes, but it doesn't point at the outer
    # directory, so it isn't counted.
    inner = io.BytesIO()
    with zipfile.ZipFile(inner, "w") as z:
        z.writestr(entry("note.txt"), "An embedded package.\n")
    (d / "s02-stored-zip-inside.xlsx").write_bytes(add_stored(good, "xl/embeddings/package.zip", inner.getvalue()))
    # A stored part that holds a copy of the archive's own end record: two valid end records.
    # The copy is the same length as a placeholder, so writing it again keeps every offset.
    placeholder = add_stored(good, "xl/embeddings/end.bin", bytes(22))
    copy = end_record(placeholder)
    two = add_stored(good, "xl/embeddings/end.bin", copy)
    assert end_record(two) == copy
    (d / "s03-two-end-records.xlsx").write_bytes(two)
    # Two sheets whose two relationships share one worksheet part.
    shared = workbook([("One", sheet(row(1, c("A1", 1))), None), ("Two", sheet(row(1, c("A1", 2))), None)])
    shared = retarget_sheet(shared, "worksheets/sheet2.xml", "worksheets/sheet1.xml")
    (d / "s04-shared-sheet-target.xlsx").write_bytes(shared)
    # An Excel 97-2003 workbook (R5: it opens, after the BIFF pre-scan).
    (d / "s05-legacy.xls").write_bytes(legacy_workbook())
    # 104 fields and no stored cells: four lines of 26 empty fields.
    (d / "s06-empty-fields.csv").write_bytes(b",,,,,,,,,,,,,,,,,,,,,,,,,\n" * 4)
    # A CSV whose text happens to hold the bytes of a zip end-record signature.
    (d / "s07-end-record-bytes.csv").write_bytes(b"Code,Note\nPK\x05\x06,control bytes in a field\n")
    # Tab-separated text named .xls, as banks and web sites export it: GridCraft reads it as CSV.
    (d / "s09-text-named.xls").write_bytes(b"Item\tQty\nTea\t3\nRice\t5\n")
    # A chart whose series formulas only look like literals (R5 review I2).
    (d / "s10-chart-formulas.xlsx").write_bytes(chart_formulas_workbook())
    # s01 plus a second sheet whose relationship is marked External but names s01's sheet part:
    # GridCraft looks an external target up in the package all the same.
    (d / "s08-external-sheet-target.xlsx").write_bytes(edit_parts(good, {
        "xl/workbook.xml": lambda t: t.replace("</sheets>", '<sheet name="Again" sheetId="2" r:id="rIdX"/></sheets>'),
        "xl/_rels/workbook.xml.rels": lambda t: t.replace("</Relationships>", f'<Relationship Id="rIdX" Type="{REL}/worksheet" '
                                                           'Target="xl/worksheets/sheet1.xml" TargetMode="External"/></Relationships>'),
    }))


def structure_properties(out):
    """Checks that each structural file still has the property its case relies on."""
    d = out / "structure"
    problems = []

    def valid_end_records(data):
        count, at = 0, data.find(b"PK\x05\x06")
        while at != -1:
            if at + 22 <= len(data):
                entries, size, offset = struct.unpack_from("<HII", data, at + 10)
                if entries and offset + size <= len(data) and data[offset:offset + 4] == b"PK\x01\x02":
                    count += 1
            at = data.find(b"PK\x05\x06", at + 1)
        return count

    for name, want in (("s01-one-end-record.xlsx", 1), ("s02-stored-zip-inside.xlsx", 1), ("s03-two-end-records.xlsx", 2)):
        data = (d / name).read_bytes()
        if valid_end_records(data) != want:
            problems.append(f"{name} has {valid_end_records(data)} valid end records, not {want}")
    if (d / "s02-stored-zip-inside.xlsx").read_bytes().count(b"PK\x05\x06") != 2:
        problems.append("s02 must hold the inner zip's end record bytes")
    if b"PK\x05\x06" not in (d / "s07-end-record-bytes.csv").read_bytes():
        problems.append("s07 must hold PK 05 06")
    with zipfile.ZipFile(d / "s04-shared-sheet-target.xlsx") as z:
        rels = z.read("xl/_rels/workbook.xml.rels").decode()
        if rels.count('Target="worksheets/sheet1.xml"') != 2 or "xl/worksheets/sheet2.xml" in z.namelist():
            problems.append("s04 must point both sheet relationships at one part")
    with zipfile.ZipFile(d / "s08-external-sheet-target.xlsx") as z:
        if 'Target="xl/worksheets/sheet1.xml" TargetMode="External"' not in z.read("xl/_rels/workbook.xml.rels").decode():
            problems.append("s08 must hold an external relationship to its own sheet part")
    if problems:
        sys.exit("structure files no longer hold their property: " + "; ".join(problems))


def edit_parts(data, edits):
    """Rewrites the text of the parts named in `edits` (name to function) and keeps the rest."""
    src = zipfile.ZipFile(io.BytesIO(data))
    out = io.BytesIO()
    with zipfile.ZipFile(out, "w") as z:
        for info in src.infolist():
            body = src.read(info.filename)
            if info.filename in edits:
                body = edits[info.filename](body.decode()).encode()
            z.writestr(entry(info.filename), body)
    return out.getvalue()


def retarget_sheet(data, old, new):
    """Points the relationship to worksheet `old` at `new` instead, and drops `old` and its content
    type, so two relationships share one target."""
    src = zipfile.ZipFile(io.BytesIO(data))
    out = io.BytesIO()
    with zipfile.ZipFile(out, "w") as z:
        for info in src.infolist():
            if info.filename == "xl/" + old:
                continue
            body = src.read(info.filename)
            if info.filename == "xl/_rels/workbook.xml.rels":
                body = body.replace(f'Target="{old}"'.encode(), f'Target="{new}"'.encode())
            elif info.filename == "[Content_Types].xml":
                body = body.replace(f'<Override PartName="/xl/{old}" ContentType="{SML}.worksheet+xml"/>'.encode(), b"")
            z.writestr(entry(info.filename), body)
    return out.getvalue()


def rename_part(data, old, new):
    """Moves one part to a new name and points the relationship and content type at it."""
    src = zipfile.ZipFile(io.BytesIO(data))
    out = io.BytesIO()
    with zipfile.ZipFile(out, "w") as z:
        for info in src.infolist():
            body = src.read(info.filename)
            if info.filename in ("[Content_Types].xml", "xl/_rels/workbook.xml.rels"):
                body = body.replace(old.encode(), new.encode()).replace(old.removeprefix("xl/").encode(), new.removeprefix("xl/").encode())
            z.writestr(entry(new if info.filename == old else info.filename), body)
    return out.getvalue()


def add_parts(data, parts, edits=None):
    """Adds `parts` (name to text) with their content types (name to (text, content type)), and
    rewrites the text of the parts named in `edits`."""
    edits = dict(edits or {})
    overrides = "".join(f'<Override PartName="/{n}" ContentType="{ct}"/>' for n, (_, ct) in parts.items() if ct)
    previous = edits.get("[Content_Types].xml", lambda t: t)
    edits["[Content_Types].xml"] = lambda t: previous(t).replace("</Types>", overrides + "</Types>")
    out = io.BytesIO(edit_parts(data, edits))
    with zipfile.ZipFile(out, "a") as z:
        for name, (body, _) in parts.items():
            z.writestr(entry(name), body)
    return out.getvalue()


def rels(*items):
    """A relationships part: (id, type, target) or (id, type, target, "External")."""
    body = "".join(f'<Relationship Id="{i[0]}" Type="{i[1]}" Target="{i[2]}"' + (' TargetMode="External"' if len(i) > 3 else "") + "/>"
                   for i in items)
    return DECL + f'<Relationships xmlns="{PKG}">{body}</Relationships>'


def reader(out):
    """Small, ordinary workbooks for the GridCraft reader patches (src/shared/core/patches/gridcraft):
    each holds what one patch changes how GridCraft reads, so its tests can pin that nothing else
    changes."""
    d = out / "reader"
    d.mkdir(parents=True, exist_ok=True)
    xdr = "http://schemas.openxmlformats.org/drawingml/2006/spreadsheetDrawing"
    a = "http://schemas.openxmlformats.org/drawingml/2006/main"
    chart_ns = "http://schemas.openxmlformats.org/drawingml/2006/chart"
    # Two sheets that use one drawing (a chart and a text box), one table and one comments part.
    stock = row(1, c("A1", 0, t="s"), c("B1", 1, t="s")) + row(2, c("A2", 2, t="s"), c("B2", 3)) + row(3, c("A3", 3, t="s"), c("B3", 5))
    parts = sheet(stock, extra_after='<drawing r:id="rIdD"/><tableParts count="1"><tablePart r:id="rIdT"/></tableParts>')
    shared = workbook([("One", parts, None), ("Two", parts, None)], strings=["Item", "Qty", "Pens", "Ink"])
    marker = lambda tag, col, row_: f"<xdr:{tag}><xdr:col>{col}</xdr:col><xdr:colOff>0</xdr:colOff><xdr:row>{row_}</xdr:row><xdr:rowOff>0</xdr:rowOff></xdr:{tag}>"
    drawing = (DECL + f'<xdr:wsDr xmlns:xdr="{xdr}" xmlns:a="{a}" xmlns:r="{REL}" xmlns:c="{chart_ns}">'
               f'<xdr:twoCellAnchor>{marker("from", 3, 1)}{marker("to", 8, 12)}<xdr:graphicFrame macro="">'
               '<xdr:nvGraphicFramePr><xdr:cNvPr id="2" name="Chart 1"/><xdr:cNvGraphicFramePr/></xdr:nvGraphicFramePr>'
               '<xdr:xfrm><a:off x="0" y="0"/><a:ext cx="0" cy="0"/></xdr:xfrm>'
               f'<a:graphic><a:graphicData uri="{chart_ns}"><c:chart r:id="rId1"/></a:graphicData></a:graphic>'
               '</xdr:graphicFrame><xdr:clientData/></xdr:twoCellAnchor>'
               f'<xdr:twoCellAnchor>{marker("from", 3, 14)}{marker("to", 6, 17)}<xdr:sp macro="" textlink="">'
               '<xdr:nvSpPr><xdr:cNvPr id="3" name="TextBox 2"/><xdr:cNvSpPr txBox="1"/></xdr:nvSpPr>'
               '<xdr:spPr><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></xdr:spPr>'
               '<xdr:txBody><a:bodyPr/><a:p><a:r><a:t>Counted on Monday</a:t></a:r></a:p></xdr:txBody>'
               '</xdr:sp><xdr:clientData/></xdr:twoCellAnchor></xdr:wsDr>')
    chart = (DECL + f'<c:chartSpace xmlns:c="{chart_ns}" xmlns:a="{a}"><c:chart><c:plotArea><c:barChart>'
             '<c:barDir val="col"/><c:grouping val="clustered"/><c:ser><c:idx val="0"/><c:order val="0"/>'
             "<c:cat><c:strRef><c:f>One!$A$2:$A$3</c:f></c:strRef></c:cat><c:val><c:numRef><c:f>One!$B$2:$B$3</c:f></c:numRef></c:val>"
             '</c:ser><c:axId val="1"/><c:axId val="2"/></c:barChart><c:catAx><c:axId val="1"/><c:crossAx val="2"/></c:catAx>'
             '<c:valAx><c:axId val="2"/><c:crossAx val="1"/></c:valAx></c:plotArea><c:legend><c:legendPos val="b"/></c:legend>'
             "</c:chart></c:chartSpace>")
    table = (DECL + f'<table xmlns="{MAIN}" id="1" name="Stock" displayName="Stock" ref="A1:B3"><autoFilter ref="A1:B3"/>'
             '<tableColumns count="2"><tableColumn id="1" name="Item"/><tableColumn id="2" name="Qty"/></tableColumns>'
             '<tableStyleInfo name="TableStyleMedium2" showFirstColumn="0" showLastColumn="0" showRowStripes="1" showColumnStripes="0"/></table>')
    comments = (DECL + f'<comments xmlns="{MAIN}"><authors><author>Ana</author></authors><commentList>'
                '<comment ref="B2" authorId="0"><text><r><rPr><b/></rPr><t>Ana:</t></r><r><t xml:space="preserve">\nRecount after delivery</t></r></text></comment>'
                "</commentList></comments>")
    sheet_rels = rels(("rIdD", f"{REL}/drawing", "../drawings/drawing1.xml"), ("rIdT", f"{REL}/table", "../tables/table1.xml"),
                      ("rIdC", f"{REL}/comments", "../comments1.xml"))
    (d / "r01-shared-parts.xlsx").write_bytes(add_parts(shared, {
        "xl/worksheets/_rels/sheet1.xml.rels": (sheet_rels, None),
        "xl/worksheets/_rels/sheet2.xml.rels": (sheet_rels, None),
        "xl/drawings/drawing1.xml": (drawing, "application/vnd.openxmlformats-officedocument.drawing+xml"),
        "xl/drawings/_rels/drawing1.xml.rels": (rels(("rId1", f"{REL}/chart", "../charts/chart1.xml")), None),
        "xl/charts/chart1.xml": (chart, "application/vnd.openxmlformats-officedocument.drawingml.chart+xml"),
        "xl/tables/table1.xml": (table, f"{SML}.table+xml"),
        "xl/comments1.xml": (comments, f"{SML}.comments+xml"),
    }))
    # Conditional formats (three rules over two ranges, and one more over a third) and hyperlinks
    # (an external link over three cells, and a link to a place in the workbook).
    dxfs = ('<dxfs count="2"><dxf><font><b/><color rgb="FF9C0006"/></font><fill><patternFill><bgColor rgb="FFFFC7CE"/></patternFill></fill></dxf>'
            '<dxf><font><i/></font></dxf></dxfs>')
    numbers = "".join(row(r, c(f"A{r}", r), c(f"B{r}", t="inlineStr", extra=f"<is><t>{'Docs ' + str(r) if r < 4 else 'Note'}</t></is>"),
                          c(f"C{r}", r * r)) for r in range(1, 7))
    cf = ('<conditionalFormatting sqref="A1:A6 C1:C6">'
          '<cfRule type="cellIs" dxfId="0" priority="1" operator="greaterThan"><formula>3</formula></cfRule>'
          '<cfRule type="expression" dxfId="1" priority="2"><formula>MOD(A1,2)=0</formula></cfRule>'
          '<cfRule type="colorScale" priority="3"><colorScale><cfvo type="min"/><cfvo type="max"/><color rgb="FFF8696B"/><color rgb="FF63BE7B"/></colorScale></cfRule>'
          '</conditionalFormatting>'
          '<conditionalFormatting sqref="B1:B6"><cfRule type="containsText" dxfId="0" priority="4" operator="containsText" text="Docs">'
          '<formula>NOT(ISERROR(SEARCH("Docs",B1)))</formula></cfRule></conditionalFormatting>')
    links = ('<hyperlinks><hyperlink ref="B1:B3" r:id="rIdH" tooltip="Senko help"/>'
             '<hyperlink ref="B6" location="Data!A6" display="Note"/></hyperlinks>')
    formats = workbook([("Data", sheet(numbers, extra_after=cf + links), None)], style=styles().replace("</styleSheet>", dxfs + "</styleSheet>"))
    (d / "r02-cf-hyperlinks.xlsx").write_bytes(add_parts(formats, {
        "xl/worksheets/_rels/sheet1.xml.rels": (rels(("rIdH", f"{REL}/hyperlink", "https://example.com/help", "External")), None),
    }))
    # Two legacy array formulas whose other cells hold stale cached values, next to plain cells
    # and formulas that read the arrays.
    arrays = (row(1, c("A1", 1), c("B1", 2, fx='<f t="array" ref="B1:B3">A1:A3*2</f>'), c("C1", 12, f="SUM(B1:B3)"), c("D1", 7))
              + row(2, c("A2", 2), c("B2", 999), c("E2", 5), c("F2", 2, fx='<f t="array" ref="F2:G3">A2:A3*{1,10}</f>'), c("G2", 999),
                    c("H2", 55, f="SUM(F2:G3)"))
              + row(3, c("A3", 3), c("B3", 999), c("E3", 6), c("F3", 999), c("G3", 999))
              + row(4, c("A4", 4), c("B4", 8, f="B3+2"), c("G4", 31, f="G3+1")))
    (d / "r03-array-formulas.xlsx").write_bytes(workbook([("Arrays", sheet(arrays), None)]))
    # Two PivotTables on one pivot cache: the first reaches it through its own relationship, the
    # second only through the workbook's cacheId.
    sales = row(1, c("A1", 0, t="s"), c("B1", 1, t="s")) + row(2, c("A2", 2, t="s"), c("B2", 10)) + row(3, c("A3", 3, t="s"), c("B3", 20))
    report = row(3, c("A3", 4, t="s"), c("B3", 5, t="s")) + row(4, c("A4", 2, t="s"), c("B4", 10)) + row(5, c("A5", 3, t="s"), c("B5", 20))
    pivots = workbook([("Data", sheet(sales), None), ("Report", sheet(report), None)], strings=["Region", "Sales", "North", "South", "Row Labels", "Sum of Sales"])
    cache = (DECL + f'<pivotCacheDefinition xmlns="{MAIN}" xmlns:r="{REL}" saveData="0" refreshOnLoad="1" recordCount="2">'
             '<cacheSource type="worksheet"><worksheetSource ref="A1:B3" sheet="Data"/></cacheSource><cacheFields count="2">'
             '<cacheField name="Region" numFmtId="0"><sharedItems count="2"><s v="North"/><s v="South"/></sharedItems></cacheField>'
             '<cacheField name="Sales" numFmtId="0"><sharedItems containsSemiMixedTypes="0" containsString="0" containsNumber="1" containsInteger="1" minValue="10" maxValue="20"/></cacheField>'
             "</cacheFields></pivotCacheDefinition>")

    def pivot_table(name, at, hidden):
        south = ' h="1"' if hidden else ""
        return (DECL + f'<pivotTableDefinition xmlns="{MAIN}" name="{name}" cacheId="1" dataCaption="Values" applyNumberFormats="0" '
                'applyBorderFormats="0" applyFontFormats="0" applyPatternFormats="0" applyAlignmentFormats="0" applyWidthHeightFormats="1" '
                f'updatedVersion="8" minRefreshableVersion="3" createdVersion="8" indent="0" outline="1" outlineData="1"><location ref="{at}" '
                'firstHeaderRow="1" firstDataRow="1" firstDataCol="1"/><pivotFields count="2"><pivotField axis="axisRow" showAll="0">'
                f'<items count="3"><item x="0"/><item x="1"{south}/><item t="default"/></items></pivotField><pivotField dataField="1" showAll="0"/>'
                '</pivotFields><rowFields count="1"><field x="0"/></rowFields><colItems count="1"><i/></colItems>'
                '<dataFields count="1"><dataField name="Sum of Sales" fld="1" baseField="0" baseItem="0"/></dataFields>'
                '<pivotTableStyleInfo name="PivotStyleLight16" showRowHeaders="1" showColHeaders="1" showRowStripes="0" showColStripes="0" showLastColumn="1"/>'
                "</pivotTableDefinition>")
    pivot_ct = f"{SML}.pivotTable+xml"
    (d / "r04-pivot-cache.xlsx").write_bytes(add_parts(pivots, {
        "xl/pivotCache/pivotCacheDefinition1.xml": (cache, f"{SML}.pivotCacheDefinition+xml"),
        "xl/pivotTables/pivotTable1.xml": (pivot_table("ByRegion", "A3:B5", False), pivot_ct),
        "xl/pivotTables/pivotTable2.xml": (pivot_table("NorthOnly", "D3:E4", True), pivot_ct),
        "xl/pivotTables/_rels/pivotTable1.xml.rels": (rels(("rId1", f"{REL}/pivotCacheDefinition", "../pivotCache/pivotCacheDefinition1.xml")), None),
        "xl/worksheets/_rels/sheet2.xml.rels": (rels(("rId1", f"{REL}/pivotTable", "../pivotTables/pivotTable1.xml"),
                                                     ("rId2", f"{REL}/pivotTable", "../pivotTables/pivotTable2.xml")), None),
    }, {
        "xl/workbook.xml": lambda t: t.replace("</workbook>", '<pivotCaches><pivotCache cacheId="1" r:id="rIdP"/></pivotCaches></workbook>'),
        "xl/_rels/workbook.xml.rels": lambda t: t.replace("</Relationships>", f'<Relationship Id="rIdP" Type="{REL}/pivotCacheDefinition" '
                                                           'Target="pivotCache/pivotCacheDefinition1.xml"/></Relationships>'),
    }))

    # Notes and threaded comments by the same people: two notes by Ana and one by Ben, and two
    # threads (one with a reply) by one person.
    tc_ns = "http://schemas.microsoft.com/office/spreadsheetml/2018/threadedcomments"
    notes = (DECL + f'<comments xmlns="{MAIN}"><authors><author>Ana</author><author>Ben</author></authors><commentList>'
             '<comment ref="A1" authorId="0"><text><t>First count</t></text></comment>'
             '<comment ref="A2" authorId="0"><text><t>Second count</t></text></comment>'
             '<comment ref="B1" authorId="1"><text><t>Price checked</t></text></comment></commentList></comments>')
    person = "{6B2D3C1A-0000-4000-8000-000000000001}"
    thread = lambda ref, at, id_, text, parent="": (
        f'<threadedComment ref="{ref}" dT="2026-10-0{at}T10:00:00.00" personId="{person}" id="{{6B2D3C1A-0000-4000-8000-00000000010{id_}}}"'
        + (f' parentId="{{6B2D3C1A-0000-4000-8000-00000000010{parent}}}"' if parent else "") + f"><text>{text}</text></threadedComment>")
    threads = (DECL + f'<ThreadedComments xmlns="{tc_ns}">' + thread("C1", 1, 1, "Is this total right?") + thread("C1", 2, 2, "Yes, recounted.", 1)
               + thread("C2", 3, 3, "Add the October rows.") + "</ThreadedComments>")
    persons = (DECL + f'<personList xmlns="{tc_ns}"><person displayName="Ana Ruiz" id="{person}" userId="ana@example.com" providerId="None"/></personList>')
    counts = row(1, c("A1", 4), c("B1", 9.5), c("C1", 38)) + row(2, c("A2", 6), c("C2", 57))
    authors = workbook([("Counts", sheet(counts), None)])
    office_rel = "http://schemas.microsoft.com/office/2017/10/relationships"
    (d / "r05-comment-authors.xlsx").write_bytes(add_parts(authors, {
        "xl/comments1.xml": (notes, f"{SML}.comments+xml"),
        "xl/threadedComments/threadedComment1.xml": (threads, "application/vnd.ms-excel.threadedcomments+xml"),
        "xl/persons/person.xml": (persons, "application/vnd.ms-excel.person+xml"),
        "xl/worksheets/_rels/sheet1.xml.rels": (rels(("rIdC", f"{REL}/comments", "../comments1.xml"),
                                                     ("rIdTC", f"{office_rel}/threadedComment", "../threadedComments/threadedComment1.xml")), None),
    }, {
        "xl/_rels/workbook.xml.rels": lambda t: t.replace("</Relationships>", f'<Relationship Id="rIdPe" Type="{office_rel}/person" '
                                                           'Target="persons/person.xml"/></Relationships>'),
    }))
    (d / "r06-charts.xlsx").write_bytes(chart_workbook())


def chart_workbook():
    """One chart of every kind GridCraft models (Senko's chart list and SS_CHART_RENDER), each with
    its kind as its title, on the sheet `Charts`, over the data on `Data`: 19 DrawingML charts
    (the 2-D groups, a combo of columns and a line, and a stock chart), 6 chartex charts, and two
    GridCraft skips (a 3-D surface chart and a map chart)."""
    xdr = "http://schemas.openxmlformats.org/drawingml/2006/spreadsheetDrawing"
    a = "http://schemas.openxmlformats.org/drawingml/2006/main"
    cns = "http://schemas.openxmlformats.org/drawingml/2006/chart"
    cx = "http://schemas.microsoft.com/office/drawing/2014/chartex"
    mc = "http://schemas.openxmlformats.org/markup-compatibility/2006"
    chartex_rel = "http://schemas.microsoft.com/office/2014/relationships/chartEx"
    heads = ["Month", "Sales", "Costs", "Size", "Open", "High", "Low", "Close", "Change"]
    months = ["Jan", "Feb", "Mar", "Apr"]
    numbers = [[12, 8, 3, 10, 14, 9, 13, 12], [18, 11, 5, 13, 19, 12, 18, 6], [15, 9, 2, 18, 20, 14, 15, -3], [22, 14, 6, 15, 23, 15, 22, 7]]
    strings = heads + months
    cols = "ABCDEFGHI"
    data = row(1, *[c(f"{cols[i]}1", i, t="s") for i in range(len(heads))])
    for r, values in enumerate(numbers, start=2):
        data += row(r, c(f"A{r}", len(heads) + r - 2, t="s"), *[c(f"{cols[i + 1]}{r}", v) for i, v in enumerate(values)])
    charts_sheet = sheet("", extra_after='<drawing r:id="rIdD"/>')
    book = workbook([("Charts", charts_sheet, None), ("Data", sheet(data), None)], strings=strings)

    ref = lambda col, first=2, last=5: f"Data!${col}${first}:${col}${last}"
    title = lambda text: f"<c:title><c:tx><c:rich><a:p><a:r><a:t>{text}</a:t></a:r></a:p></c:rich></c:tx><c:overlay val=\"0\"/></c:title>"

    def ser(i, col, extra="", cat=True, x=None, y_tag="val", size=None, color=None):
        body = f'<c:idx val="{i}"/><c:order val="{i}"/><c:tx><c:strRef><c:f>Data!${col}$1</c:f></c:strRef></c:tx>'
        if color:
            body += f'<c:spPr><a:solidFill><a:srgbClr val="{color}"/></a:solidFill></c:spPr>'
        body += extra
        if x:
            body += f"<c:xVal><c:numRef><c:f>{ref(x)}</c:f></c:numRef></c:xVal>"
        elif cat:
            body += f"<c:cat><c:strRef><c:f>{ref('A')}</c:f></c:strRef></c:cat>"
        body += f"<c:{y_tag}><c:numRef><c:f>{ref(col)}</c:f></c:numRef></c:{y_tag}>"
        if size:
            body += f"<c:bubbleSize><c:numRef><c:f>{ref(size)}</c:f></c:numRef></c:bubbleSize>"
        return f"<c:ser>{body}</c:ser>"

    axes_ids = '<c:axId val="1"/><c:axId val="2"/>'
    cat_axes = ('<c:catAx><c:axId val="1"/><c:axPos val="b"/><c:crossAx val="2"/></c:catAx>'
                '<c:valAx><c:axId val="2"/><c:axPos val="l"/><c:majorGridlines/><c:crossAx val="1"/></c:valAx>')
    titled_axes = ('<c:catAx><c:axId val="1"/><c:axPos val="b"/>' + title("Month") + '<c:crossAx val="2"/></c:catAx>'
                   '<c:valAx><c:axId val="2"/><c:axPos val="l"/><c:majorGridlines/>' + title("Amount") + '<c:crossAx val="1"/></c:valAx>')
    val_axes = ('<c:valAx><c:axId val="1"/><c:axPos val="b"/><c:crossAx val="2"/></c:valAx>'
                '<c:valAx><c:axId val="2"/><c:axPos val="l"/><c:majorGridlines/><c:crossAx val="1"/></c:valAx>')
    no_marker = '<c:marker><c:symbol val="none"/></c:marker>'
    no_line = '<c:spPr><a:ln><a:noFill/></a:ln></c:spPr>'

    def bar(direction, grouping, colors=(None, None)):
        return (f'<c:barChart><c:barDir val="{direction}"/><c:grouping val="{grouping}"/><c:varyColors val="0"/>'
                + ser(0, "B", color=colors[0]) + ser(1, "C", color=colors[1])
                + ('<c:overlap val="100"/>' if grouping != "clustered" else "") + axes_ids + "</c:barChart>")

    def line(grouping, markers):
        extra = "" if markers else no_marker
        return (f'<c:lineChart><c:grouping val="{grouping}"/><c:varyColors val="0"/>' + ser(0, "B", extra) + ser(1, "C", extra)
                + '<c:marker val="1"/>' + axes_ids + "</c:lineChart>")

    def area(grouping):
        return f'<c:areaChart><c:grouping val="{grouping}"/><c:varyColors val="0"/>' + ser(0, "B") + ser(1, "C") + axes_ids + "</c:areaChart>"

    labels = '<c:dLbls><c:showLegendKey val="0"/><c:showVal val="1"/><c:showCatName val="0"/><c:showSerName val="0"/><c:showPercent val="0"/></c:dLbls>'
    # (title, plot-area groups and axes, legend position or None).
    drawingml = [
        ("Column clustered", bar("col", "clustered") + titled_axes, "b"),
        ("Column stacked", bar("col", "stacked", (None, "C00000")) + cat_axes, "r"),
        ("Column 100%", bar("col", "percentStacked") + cat_axes, "t"),
        ("Bar clustered", bar("bar", "clustered") + cat_axes, "b"),
        ("Bar stacked", bar("bar", "stacked") + cat_axes, None),
        ("Bar 100%", bar("bar", "percentStacked", ("D9D9D9", None)) + cat_axes, "l"),
        ("Line", line("standard", False) + cat_axes, "b"),
        ("Line with markers", line("standard", True) + cat_axes, "b"),
        ("Line stacked", line("stacked", False) + cat_axes, "b"),
        ("Pie", '<c:pieChart><c:varyColors val="1"/>' + ser(0, "B", labels) + '<c:firstSliceAng val="0"/></c:pieChart>', "r"),
        ("Doughnut", '<c:doughnutChart><c:varyColors val="1"/>' + ser(0, "B") + '<c:firstSliceAng val="0"/><c:holeSize val="50"/></c:doughnutChart>', "r"),
        ("Area", area("standard") + cat_axes, "b"),
        ("Area stacked", area("stacked") + cat_axes, "b"),
        ("Scatter", '<c:scatterChart><c:scatterStyle val="lineMarker"/><c:varyColors val="0"/>' + ser(0, "B", no_line, x="D", y_tag="yVal")
         + ser(1, "C", no_line, x="D", y_tag="yVal") + axes_ids + "</c:scatterChart>" + val_axes, "b"),
        ("Scatter with lines", '<c:scatterChart><c:scatterStyle val="lineMarker"/><c:varyColors val="0"/>' + ser(0, "B", x="D", y_tag="yVal")
         + axes_ids + "</c:scatterChart>" + val_axes, "b"),
        ("Bubble", '<c:bubbleChart><c:varyColors val="0"/>' + ser(0, "B", x="C", y_tag="yVal", size="D") + '<c:bubbleScale val="100"/>'
         + axes_ids + "</c:bubbleChart>" + val_axes, None),
        ("Radar", '<c:radarChart><c:radarStyle val="marker"/><c:varyColors val="0"/>' + ser(0, "B") + ser(1, "C") + axes_ids + "</c:radarChart>"
         + cat_axes, "b"),
        ("Stock", '<c:stockChart>' + "".join(ser(i, col, no_line) for i, col in enumerate("EFGH"))
         + '<c:hiLowLines/><c:upDownBars><c:gapWidth val="150"/><c:upBars/><c:downBars/></c:upDownBars>' + axes_ids + "</c:stockChart>"
         + cat_axes, None),
        ("Combo", bar("col", "clustered").replace(ser(1, "C"), "") + '<c:lineChart><c:grouping val="standard"/><c:varyColors val="0"/>'
         + ser(1, "C") + '<c:marker val="1"/>' + axes_ids + "</c:lineChart>" + cat_axes, "b"),
    ]

    def drawingml_part(name, plot, legend):
        legend_xml = f'<c:legend><c:legendPos val="{legend}"/><c:overlay val="0"/></c:legend>' if legend else ""
        return (DECL + f'<c:chartSpace xmlns:c="{cns}" xmlns:a="{a}" xmlns:r="{REL}"><c:chart>{title(name)}<c:autoTitleDeleted val="0"/>'
                f'<c:plotArea><c:layout/>{plot}</c:plotArea>{legend_xml}<c:plotVisOnly val="1"/></c:chart></c:chartSpace>')

    def chartex_part(name, layout, cat=True, legend=None, extra=""):
        cat_dim = f'<cx:strDim type="cat"><cx:f>{ref("A")}</cx:f></cx:strDim>' if cat else ""
        value = ref("I") if layout == "waterfall" else ref("B")
        legend_xml = f'<cx:legend pos="{legend}" align="ctr" overlay="0"/>' if legend else ""
        axes = '<cx:axis id="0"><cx:catScaling gapWidth="0.5"/></cx:axis><cx:axis id="1"><cx:valScaling/><cx:majorGridlines/></cx:axis>'
        return (DECL + f'<cx:chartSpace xmlns:cx="{cx}" xmlns:a="{a}" xmlns:r="{REL}"><cx:chartData><cx:data id="0">{cat_dim}'
                f'<cx:numDim type="val"><cx:f>{value}</cx:f></cx:numDim></cx:data></cx:chartData><cx:chart>'
                f'<cx:title pos="t" align="ctr" overlay="0"><cx:tx><cx:txData><cx:v>{name}</cx:v></cx:txData></cx:tx></cx:title>'
                f'<cx:plotArea><cx:plotAreaRegion><cx:series layoutId="{layout}" uniqueId="{{00000000-0000-4000-8000-000000000001}}">'
                f'<cx:tx><cx:txData><cx:f>Data!$B$1</cx:f></cx:txData></cx:tx>{extra}<cx:dataId val="0"/></cx:series></cx:plotAreaRegion>'
                f'{axes if layout not in ("treemap", "sunburst", "regionMap") else ""}</cx:plotArea>{legend_xml}</cx:chart></cx:chartSpace>')

    chartex = [
        ("Histogram", "clusteredColumn", dict(cat=False, extra='<cx:layoutPr><cx:binning intervalClosed="r"><cx:binCount val="3"/></cx:binning></cx:layoutPr>')),
        ("Box and whisker", "boxWhisker", dict(cat=False)),
        ("Waterfall", "waterfall", dict(legend="t", extra='<cx:layoutPr><cx:subtotals><cx:idx val="3"/></cx:subtotals></cx:layoutPr>')),
        ("Funnel", "funnel", dict()),
        ("Treemap", "treemap", dict(legend="t")),
        ("Sunburst", "sunburst", dict()),
    ]
    surface = drawingml_part("Surface", '<c:surface3DChart><c:wireframe val="0"/>' + ser(0, "B") + ser(1, "C")
                             + '<c:axId val="1"/><c:axId val="2"/><c:axId val="3"/></c:surface3DChart>' + cat_axes, "b")
    region_map = chartex_part("Map", "regionMap")

    parts = {}
    frames = []
    drawing_rels = []
    marker = lambda tag, col, row_: f"<xdr:{tag}><xdr:col>{col}</xdr:col><xdr:colOff>0</xdr:colOff><xdr:row>{row_}</xdr:row><xdr:rowOff>0</xdr:rowOff></xdr:{tag}>"
    chart_ct = "application/vnd.openxmlformats-officedocument.drawingml.chart+xml"
    chartex_ct = "application/vnd.ms-office.chartex+xml"
    every = ([(name, drawingml_part(name, plot, legend), False) for name, plot, legend in drawingml]
             + [(name, chartex_part(name, layout, **kw), True) for name, layout, kw in chartex]
             + [("Surface", surface, False), ("Map", region_map, True)])
    for i, (name, xml, is_chartex) in enumerate(every, start=1):
        col, row_ = (i - 1) % 5 * 6, (i - 1) // 5 * 12
        rid = f"rId{i}"
        anchor_from, anchor_to = marker("from", col, row_), marker("to", col + 5, row_ + 10)
        nv = f'<xdr:nvGraphicFramePr><xdr:cNvPr id="{i + 1}" name="Chart {i}"/><xdr:cNvGraphicFramePr/></xdr:nvGraphicFramePr>'
        xfrm = '<xdr:xfrm><a:off x="0" y="0"/><a:ext cx="0" cy="0"/></xdr:xfrm>'
        if is_chartex:
            part = f"xl/charts/chartEx{i}.xml"
            frame = (f'<mc:AlternateContent xmlns:mc="{mc}"><mc:Choice xmlns:cx1="http://schemas.microsoft.com/office/drawing/2015/9/8/chartex" Requires="cx1">'
                     f'<xdr:graphicFrame macro="">{nv}{xfrm}<a:graphic><a:graphicData uri="{cx}"><cx:chart xmlns:cx="{cx}" r:id="{rid}"/>'
                     '</a:graphicData></a:graphic></xdr:graphicFrame></mc:Choice><mc:Fallback><xdr:sp macro="" textlink="">'
                     f'<xdr:nvSpPr><xdr:cNvPr id="{i + 1}" name="Chart {i}"/><xdr:cNvSpPr/></xdr:nvSpPr><xdr:spPr><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></xdr:spPr>'
                     '<xdr:txBody><a:bodyPr/><a:p><a:r><a:t>This chart isn\'t available in your version of Excel.</a:t></a:r></a:p></xdr:txBody>'
                     "</xdr:sp></mc:Fallback></mc:AlternateContent>")
            drawing_rels.append((rid, chartex_rel, f"../charts/chartEx{i}.xml"))
            parts[part] = (xml, chartex_ct)
        else:
            part = f"xl/charts/chart{i}.xml"
            frame = (f'<xdr:graphicFrame macro="">{nv}{xfrm}<a:graphic><a:graphicData uri="{cns}"><c:chart xmlns:c="{cns}" r:id="{rid}"/>'
                     "</a:graphicData></a:graphic></xdr:graphicFrame>")
            drawing_rels.append((rid, f"{REL}/chart", f"../charts/chart{i}.xml"))
            parts[part] = (xml, chart_ct)
        frames.append(f"<xdr:twoCellAnchor>{anchor_from}{anchor_to}{frame}<xdr:clientData/></xdr:twoCellAnchor>")
    drawing = DECL + f'<xdr:wsDr xmlns:xdr="{xdr}" xmlns:a="{a}" xmlns:r="{REL}">' + "".join(frames) + "</xdr:wsDr>"
    parts["xl/worksheets/_rels/sheet1.xml.rels"] = (rels(("rIdD", f"{REL}/drawing", "../drawings/drawing1.xml")), None)
    parts["xl/drawings/drawing1.xml"] = (drawing, "application/vnd.openxmlformats-officedocument.drawing+xml")
    parts["xl/drawings/_rels/drawing1.xml.rels"] = (rels(*drawing_rels), None)
    return add_parts(book, parts)


def chart_formulas_workbook():
    """s10: one column chart over Data!B2:B5 with five series, as a file can write them. Two are
    what GridCraft may evaluate: a reference, and a numLit point list (3, 4, 5). Three only look
    like literals: a numRef formula that starts with `{` (`{1}*SEQUENCE(10000000)`), a numLit
    list one of whose point values is a formula (GridCraft joins the values into `{…}` as they
    are), and a strRef formula that starts with a quote. GridCraft would build 10-million-cell
    arrays for them; Senko drops them before it evaluates anything (the chart answer's `capped`
    says `source`). Small: 4 data rows."""
    xdr = "http://schemas.openxmlformats.org/drawingml/2006/spreadsheetDrawing"
    a = "http://schemas.openxmlformats.org/drawingml/2006/main"
    cns = "http://schemas.openxmlformats.org/drawingml/2006/chart"
    data = row(1, c("A1", 0, t="s"), c("B1", 1, t="s"))
    for r, v in enumerate([12, 18, 15, 22], start=2):
        data += row(r, c(f"A{r}", r, t="s"), c(f"B{r}", v))
    book = workbook([("Charts", sheet("", extra_after='<drawing r:id="rIdD"/>'), None), ("Data", sheet(data), None)],
                    strings=["Month", "Sales", "Jan", "Feb", "Mar", "Apr"])
    num_ref = lambda f: f"<c:numRef><c:f>{f}</c:f></c:numRef>"
    num_lit = lambda *vs: "<c:numLit>" + "".join(f'<c:pt idx="{i}"><c:v>{v}</c:v></c:pt>' for i, v in enumerate(vs)) + "</c:numLit>"
    cat = "<c:cat><c:strRef><c:f>Data!$A$2:$A$5</c:f></c:strRef></c:cat>"
    series = [num_ref("Data!$B$2:$B$5"), num_lit(3, 4, 5), num_ref("{1}*SEQUENCE(10000000)"),
              num_lit(1, 2, "SEQUENCE(10000000)"), num_ref('"a"&amp;REPT("b",10000000)')]
    sers = "".join(f'<c:ser><c:idx val="{i}"/><c:order val="{i}"/>{cat}<c:val>{v}</c:val></c:ser>' for i, v in enumerate(series))
    chart = (DECL + f'<c:chartSpace xmlns:c="{cns}" xmlns:a="{a}" xmlns:r="{REL}"><c:chart><c:autoTitleDeleted val="1"/><c:plotArea><c:layout/>'
             f'<c:barChart><c:barDir val="col"/><c:grouping val="clustered"/><c:varyColors val="0"/>{sers}'
             '<c:axId val="1"/><c:axId val="2"/></c:barChart>'
             '<c:catAx><c:axId val="1"/><c:axPos val="b"/><c:crossAx val="2"/></c:catAx>'
             '<c:valAx><c:axId val="2"/><c:axPos val="l"/><c:crossAx val="1"/></c:valAx></c:plotArea><c:plotVisOnly val="1"/></c:chart></c:chartSpace>')
    marker = lambda tag, col, row_: f"<xdr:{tag}><xdr:col>{col}</xdr:col><xdr:colOff>0</xdr:colOff><xdr:row>{row_}</xdr:row><xdr:rowOff>0</xdr:rowOff></xdr:{tag}>"
    frame = ('<xdr:graphicFrame macro=""><xdr:nvGraphicFramePr><xdr:cNvPr id="2" name="Chart 1"/><xdr:cNvGraphicFramePr/></xdr:nvGraphicFramePr>'
             '<xdr:xfrm><a:off x="0" y="0"/><a:ext cx="0" cy="0"/></xdr:xfrm>'
             f'<a:graphic><a:graphicData uri="{cns}"><c:chart xmlns:c="{cns}" r:id="rId1"/></a:graphicData></a:graphic></xdr:graphicFrame>')
    drawing = (DECL + f'<xdr:wsDr xmlns:xdr="{xdr}" xmlns:a="{a}" xmlns:r="{REL}"><xdr:twoCellAnchor>{marker("from", 0, 0)}{marker("to", 6, 12)}'
               f"{frame}<xdr:clientData/></xdr:twoCellAnchor></xdr:wsDr>")
    return add_parts(book, {
        "xl/worksheets/_rels/sheet1.xml.rels": (rels(("rIdD", f"{REL}/drawing", "../drawings/drawing1.xml")), None),
        "xl/drawings/drawing1.xml": (drawing, "application/vnd.openxmlformats-officedocument.drawing+xml"),
        "xl/drawings/_rels/drawing1.xml.rels": (rels(("rId1", f"{REL}/chart", "../charts/chart1.xml")), None),
        "xl/charts/chart1.xml": (chart, "application/vnd.openxmlformats-officedocument.drawingml.chart+xml"),
    })


def ods_package(table):
    ns = ('xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" '
          'xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" '
          'xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"')
    content = (DECL + f'<office:document-content {ns} office:version="1.2"><office:body><office:spreadsheet>'
               f"{table}</office:spreadsheet></office:body></office:document-content>")
    mime = zipfile.ZipInfo("mimetype", date_time=(1980, 1, 1, 0, 0, 0))
    mime.external_attr = 0o644 << 16
    out = io.BytesIO()
    with zipfile.ZipFile(out, "w") as z:
        z.writestr(mime, "application/vnd.oasis.opendocument.spreadsheet")
        z.writestr(entry("content.xml"), content)
    return out.getvalue()


TOTAL_CAP = 48 * MIB   # policy::MAX_TOTAL_BYTES
NODE_CAP = 1 << 21     # policy::MAX_XML_NODES
CELL_CAP = 1 << 20     # policy::MAX_CELLS
CELL_TAG = re.compile(rb"<(?:[^\s<>/]*:)?c(?=[\s/>])")


def probe_properties(out):
    """Checks that each size probe trips only its own check, independent of the deflate bytes.

    The compressed sizes come from the local zlib (1.2.12 wrote the committed files; h05
    compresses at about 1,028:1, a 2.8% margin over the 1,000:1 cap). A different zlib can
    shift them, so this fails loudly instead of leaving a probe that no longer probes. Node and
    cell counts here use the same rules as policy.rs, in a simpler form.
    """
    d = out / "hostile"
    problems = []
    ratio_files = {"h05-ratio.xlsx", "h14-prefix-ratio.xlsx"}
    size_files = {"h04-zip-bomb.xlsx": (TOTAL_CAP, 256 * MIB), "h06-part-over-256mib.xlsx": (256 * MIB, 257 * MIB)}
    for path in sorted(d.iterdir()):
        if path.suffix == ".json":
            continue
        if path.stat().st_size > 1_300_000:
            problems.append(f"{path.name} is {path.stat().st_size} bytes on disk")
        try:
            z = zipfile.ZipFile(path)
            infos = z.infolist()
        except (zipfile.BadZipFile, OSError, ValueError, struct.error):
            continue
        total = sum(i.file_size for i in infos)
        dense = [i.filename for i in infos if i.file_size > MIB and i.file_size // max(i.compress_size, 1) > 1_000]
        if (path.name in ratio_files) != bool(dense):
            problems.append(f"{path.name}: entries over 1,000:1 are {dense}")
        low, high = size_files.get(path.name, (0, TOTAL_CAP))
        if not (low < total <= high if path.name in size_files else total <= high):
            problems.append(f"{path.name} declares {total} bytes")
        if total > TOTAL_CAP or len(infos) > 10_000:
            continue
        nodes = cells = 0
        try:
            bodies = [z.read(info.filename) for info in infos]
        except zipfile.BadZipFile:  # h08, h09: sizes the archive misreports
            continue
        for body in bodies:
            nodes += body.count(b"=") + body.count(b"<") - sum(body.count(b"<" + m) for m in (b"/", b"!", b"?"))
            cells += len(CELL_TAG.findall(body))
        expect_nodes = path.name == "h20-element-flood.xlsx"
        expect_cells = path.name in {"h07-cell-flood.xlsx", "h15-prefix-cell-flood.xlsx",
                                     "h18-sheet-outside-worksheets.xlsx", "h19-prefixed-cells.xlsx"}
        if (nodes > NODE_CAP) != expect_nodes or (cells > CELL_CAP) != expect_cells:
            problems.append(f"{path.name}: {nodes} nodes, {cells} cells")
    if len(zipfile.ZipFile(d / "h13-too-many-entries.xlsx").infolist()) <= 10_000:
        problems.append("h13 must hold more than 10,000 entries")
    if problems:
        sys.exit(f"size probes no longer probe (zlib {zlib.ZLIB_RUNTIME_VERSION}): " + "; ".join(problems))


def main():
    if "--check" in sys.argv:
        with tempfile.TemporaryDirectory() as tmp:
            files(pathlib.Path(tmp))
            hostile(pathlib.Path(tmp))
            probe_properties(pathlib.Path(tmp))
            structure(pathlib.Path(tmp))
            structure_properties(pathlib.Path(tmp))
            reader(pathlib.Path(tmp))
            for folder in ("files", "hostile", "structure", "reader"):
                cmp = filecmp.dircmp(pathlib.Path(tmp) / folder, ROOT / folder)
                bad = cmp.left_only + cmp.diff_files + [n for n in cmp.common_files if not filecmp.cmp(
                    pathlib.Path(tmp) / folder / n, ROOT / folder / n, shallow=False)]
                if bad:
                    sys.exit(f"{folder}/ differs from the generator: {sorted(set(bad))}. Deflate output "
                             f"depends on zlib: the committed files were made with zlib 1.2.12, this "
                             f"Python uses {zlib.ZLIB_RUNTIME_VERSION}.")
        print("identical")
        return
    files(ROOT)
    hostile(ROOT)
    probe_properties(ROOT)
    structure(ROOT)
    structure_properties(ROOT)
    reader(ROOT)


if __name__ == "__main__":
    main()
