#!/usr/bin/env python3
"""Writes src/shared/sheets/viewer/: workbooks for the Sheets viewer's own tests (R2).

    make_viewer_files.py           # writes the files
    make_viewer_files.py --check   # rebuilds them in memory and compares bytes

v01-date-filter.xlsx: one sheet ("Orders", A1:B3) with an AutoFilter whose date filter
GridCraft doesn't support, so the open warns "date filters in AutoFilters are not supported"
and the viewer opens the file read-only (U-3 interim ruling).

v02-auto-rows.xlsx (R3): rows without a stored height that Senko measures (wrapped text, a
20-point font, text turned 90 degrees, a hidden row), beside rows it must leave alone (a custom
height, a height Excel saved without customHeight, a wrapped merge, a wrapped number, a line
break without wrap, a large font on an empty cell or in a hidden column).

v03-unkept-parts.xlsx (R3): an ordinary workbook whose package also holds slicer, timeline and
data-model parts, which GridCraft skips without a warning; Senko warns that a save drops them.
"""
import io
from pathlib import Path
import sys
import zipfile

OUT = Path(__file__).resolve().parents[1] / "viewer"
MAIN = "http://schemas.openxmlformats.org/spreadsheetml/2006/main"
REL = "http://schemas.openxmlformats.org/officeDocument/2006/relationships"
PKG = "http://schemas.openxmlformats.org/package/2006/relationships"
HEAD = '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>\n'


def package(parts):
    """The parts as a stored zip with fixed dates, so the bytes never change."""
    buffer = io.BytesIO()
    with zipfile.ZipFile(buffer, "w", zipfile.ZIP_STORED) as archive:
        for name, text in parts.items():
            info = zipfile.ZipInfo(name, date_time=(2026, 10, 12, 0, 0, 0))
            info.external_attr = 0o644 << 16
            archive.writestr(info, text.encode("utf-8"))
    return buffer.getvalue()


def one_sheet(name, sheet_xml, styles_xml, types="", extra=None):
    """A one-sheet workbook: the sheet, its styles, and any extra parts with their content types."""
    parts = {
        "[Content_Types].xml": HEAD + (
            '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">'
            '<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>'
            '<Default Extension="xml" ContentType="application/xml"/>'
            '<Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>'
            '<Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>'
            '<Override PartName="/xl/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml"/>'
            + types + '</Types>'),
        "_rels/.rels": HEAD + (
            f'<Relationships xmlns="{PKG}">'
            f'<Relationship Id="rId1" Type="{REL}/officeDocument" Target="xl/workbook.xml"/>'
            '</Relationships>'),
        "xl/workbook.xml": HEAD + (
            f'<workbook xmlns="{MAIN}" xmlns:r="{REL}"><sheets>'
            f'<sheet name="{name}" sheetId="1" r:id="rId1"/></sheets></workbook>'),
        "xl/_rels/workbook.xml.rels": HEAD + (
            f'<Relationships xmlns="{PKG}">'
            f'<Relationship Id="rId1" Type="{REL}/worksheet" Target="worksheets/sheet1.xml"/>'
            f'<Relationship Id="rId2" Type="{REL}/styles" Target="styles.xml"/>'
            '</Relationships>'),
        "xl/styles.xml": HEAD + styles_xml,
        "xl/worksheets/sheet1.xml": HEAD + sheet_xml,
    }
    parts.update(extra or {})
    return package(parts)


def plain_styles(fonts=('<font><sz val="11"/><name val="Calibri"/></font>',), xfs=('<xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0"/>',)):
    return (f'<styleSheet xmlns="{MAIN}">'
            f'<fonts count="{len(fonts)}">{"".join(fonts)}</fonts>'
            '<fills count="2"><fill><patternFill patternType="none"/></fill><fill><patternFill patternType="gray125"/></fill></fills>'
            '<borders count="1"><border><left/><right/><top/><bottom/><diagonal/></border></borders>'
            '<cellStyleXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/></cellStyleXfs>'
            f'<cellXfs count="{len(xfs)}">{"".join(xfs)}</cellXfs>'
            '<cellStyles count="1"><cellStyle name="Normal" xfId="0" builtinId="0"/></cellStyles>'
            '</styleSheet>')


def text(ref, value, style=0):
    return f'<c r="{ref}" t="inlineStr" s="{style}"><is><t xml:space="preserve">{value}</t></is></c>'


def auto_rows():
    fonts = ('<font><sz val="11"/><name val="Calibri"/></font>', '<font><sz val="20"/><name val="Calibri"/></font>')
    xfs = ('<xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0"/>',
           '<xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0" applyAlignment="1"><alignment wrapText="1"/></xf>',
           '<xf numFmtId="0" fontId="1" fillId="0" borderId="0" xfId="0" applyFont="1"/>',
           '<xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0" applyAlignment="1"><alignment textRotation="90"/></xf>')
    long = "Wrap this long text in the cell"
    rows = [
        f'<row r="1">{text("A1", long, 1)}</row>',                                  # wrapped: measured
        f'<row r="2">{text("A2", "Big", 2)}</row>',                                 # 20 pt: measured
        f'<row r="3" ht="12" customHeight="1">{text("A3", "Big", 2)}</row>',        # custom: kept
        f'<row r="4" hidden="1">{text("A4", "Big", 2)}</row>',                      # hidden, measured
        f'<row r="5">{text("A5", "Turned", 3)}</row>',                              # 90 degrees: measured
        f'<row r="6">{text("A6", long, 1)}</row>',                                  # merged A6:B6: default
        f'<row r="7" ht="21">{text("A7", "Big", 2)}</row>',                         # Excel's saved height
        '<row r="8"><c r="A8" s="1"><v>1234567890123</v></c></row>',               # numbers don't wrap
        f'<row r="9">{text("A9", "one&#10;two")}</row>',                            # no wrap: one line
        f'<row r="10">{text("B10", long, 1)}</row>',                                # wrapped in a wide column
        '<row r="11"><c r="C11" s="2"/></row>',                                     # empty: doesn't count
        f'<row r="12">{text("D12", "Big", 2)}</row>',                               # hidden column: doesn't count
    ]
    sheet = (f'<worksheet xmlns="{MAIN}"><cols><col min="2" max="2" width="30.7109375" customWidth="1"/>'
             '<col min="4" max="4" width="9.140625" hidden="1"/></cols>'
             f'<sheetData>{"".join(rows)}</sheetData><mergeCells count="1"><mergeCell ref="A6:B6"/></mergeCells></worksheet>')
    return one_sheet("Rows", sheet, plain_styles(fonts, xfs))


def unkept_parts():
    sheet = f'<worksheet xmlns="{MAIN}"><sheetData><row r="1">{text("A1", "Region")}</row></sheetData></worksheet>'
    x14 = "http://schemas.microsoft.com/office/spreadsheetml/2009/9/main"
    x15 = "http://schemas.microsoft.com/office/spreadsheetml/2010/11/main"
    types = ('<Override PartName="/xl/slicers/slicer1.xml" ContentType="application/vnd.ms-excel.slicer+xml"/>'
             '<Override PartName="/xl/slicerCaches/slicerCache1.xml" ContentType="application/vnd.ms-excel.slicerCache+xml"/>'
             '<Override PartName="/xl/timelines/timeline1.xml" ContentType="application/vnd.ms-excel.timeline+xml"/>'
             '<Override PartName="/xl/timelineCaches/timelineCache1.xml" ContentType="application/vnd.ms-excel.timelineCache+xml"/>'
             '<Override PartName="/xl/model/item.data" ContentType="application/vnd.openxmlformats-officedocument.model+data"/>')
    extra = {
        "xl/slicers/slicer1.xml": HEAD + f'<slicers xmlns="{x14}"><slicer name="Region" cache="Slicer_Region" caption="Region"/></slicers>',
        "xl/slicerCaches/slicerCache1.xml": HEAD + f'<slicerCacheDefinition xmlns="{x14}" name="Slicer_Region" sourceName="Region"/>',
        "xl/timelines/timeline1.xml": HEAD + f'<timelines xmlns="{x15}"><timeline name="Date" cache="NativeTimeline_Date"/></timelines>',
        "xl/timelineCaches/timelineCache1.xml": HEAD + f'<timelineCacheDefinition xmlns="{x15}" name="NativeTimeline_Date" sourceName="Date"/>',
        "xl/model/item.data": "data model",
    }
    return one_sheet("Data", sheet, plain_styles(), types, extra)


def date_filter():
    parts = {
        "[Content_Types].xml": HEAD + (
            '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">'
            '<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>'
            '<Default Extension="xml" ContentType="application/xml"/>'
            '<Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>'
            '<Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>'
            '<Override PartName="/xl/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml"/>'
            '</Types>'),
        "_rels/.rels": HEAD + (
            f'<Relationships xmlns="{PKG}">'
            f'<Relationship Id="rId1" Type="{REL}/officeDocument" Target="xl/workbook.xml"/>'
            '</Relationships>'),
        "xl/workbook.xml": HEAD + (
            f'<workbook xmlns="{MAIN}" xmlns:r="{REL}"><sheets>'
            '<sheet name="Orders" sheetId="1" r:id="rId1"/></sheets></workbook>'),
        "xl/_rels/workbook.xml.rels": HEAD + (
            f'<Relationships xmlns="{PKG}">'
            f'<Relationship Id="rId1" Type="{REL}/worksheet" Target="worksheets/sheet1.xml"/>'
            f'<Relationship Id="rId2" Type="{REL}/styles" Target="styles.xml"/>'
            '</Relationships>'),
        "xl/styles.xml": HEAD + (
            f'<styleSheet xmlns="{MAIN}">'
            '<fonts count="1"><font><sz val="11"/><name val="Calibri"/></font></fonts>'
            '<fills count="2"><fill><patternFill patternType="none"/></fill><fill><patternFill patternType="gray125"/></fill></fills>'
            '<borders count="1"><border><left/><right/><top/><bottom/><diagonal/></border></borders>'
            '<cellStyleXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/></cellStyleXfs>'
            '<cellXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0"/></cellXfs>'
            '<cellStyles count="1"><cellStyle name="Normal" xfId="0" builtinId="0"/></cellStyles>'
            '</styleSheet>'),
        "xl/worksheets/sheet1.xml": HEAD + (
            f'<worksheet xmlns="{MAIN}"><sheetData>'
            '<row r="1"><c r="A1" t="inlineStr"><is><t>Date</t></is></c><c r="B1" t="inlineStr"><is><t>Item</t></is></c></row>'
            '<row r="2"><c r="A2"><v>45000</v></c><c r="B2" t="inlineStr"><is><t>Tea</t></is></c></row>'
            '<row r="3"><c r="A3"><v>45001</v></c><c r="B3" t="inlineStr"><is><t>Rice</t></is></c></row>'
            '</sheetData>'
            '<autoFilter ref="A1:B3"><filterColumn colId="0"><dynamicFilter type="today"/></filterColumn></autoFilter>'
            '</worksheet>'),
    }
    return package(parts)


FILES = {"v01-date-filter.xlsx": date_filter, "v02-auto-rows.xlsx": auto_rows, "v03-unkept-parts.xlsx": unkept_parts}


def main():
    check = "--check" in sys.argv[1:]
    bad = []
    for name, make in FILES.items():
        data = make()
        path = OUT / name
        if check:
            if not path.exists() or path.read_bytes() != data:
                bad.append(name)
        else:
            OUT.mkdir(parents=True, exist_ok=True)
            path.write_bytes(data)
    if bad:
        print("differs: " + ", ".join(bad), file=sys.stderr)
        sys.exit(1)
    print("identical" if check else f"wrote {len(FILES)} file(s) to {OUT}")


if __name__ == "__main__":
    main()
