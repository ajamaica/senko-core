#!/usr/bin/env python3
"""Generate the Senko Docs conformance fixtures and starter templates.

    python3 src/shared/docs/tools/make_fixtures.py

Zip timestamps are fixed, so a re-run on the same machine reproduces the
committed files. The expected models (fixtures/<name>.expected.json) are
written by hand: they are the oracle, so this script never generates them.
"""
import base64
import pathlib
import zipfile

ROOT = pathlib.Path(__file__).resolve().parent.parent
W = "http://schemas.openxmlformats.org/wordprocessingml/2006/main"
REL = "http://schemas.openxmlformats.org/officeDocument/2006/relationships"
CT = "application/vnd.openxmlformats-officedocument.wordprocessingml"
DECL = '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>\n'
NS = (
    f'xmlns:w="{W}" xmlns:r="{REL}" '
    'xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" '
    'xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" '
    'xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture" '
    'xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" '
    'xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="w14"'
)
SECT = (
    '<w:sectPr><w:pgSz w:w="12240" w:h="15840"/>'
    '<w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" '
    'w:header="720" w:footer="720" w:gutter="0"/></w:sectPr>'
)
PNG = base64.b64decode(
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg=="
)


def style(kind, sid, name, body="", default=False):
    flag = ' w:default="1"' if default else ""
    return f'<w:style w:type="{kind}"{flag} w:styleId="{sid}"><w:name w:val="{name}"/>{body}</w:style>'


STYLES = (
    DECL + f'<w:styles xmlns:w="{W}"><w:docDefaults><w:rPrDefault><w:rPr>'
    '<w:rFonts w:ascii="Aptos" w:hAnsi="Aptos" w:eastAsia="Aptos" w:cs="Aptos"/>'
    '<w:sz w:val="24"/><w:szCs w:val="24"/><w:lang w:val="en-US"/></w:rPr></w:rPrDefault>'
    '<w:pPrDefault><w:pPr><w:spacing w:after="160" w:line="278" w:lineRule="auto"/></w:pPr>'
    "</w:pPrDefault></w:docDefaults>"
    + style("paragraph", "Normal", "Normal", default=True)
    + style("paragraph", "Title", "Title", '<w:basedOn w:val="Normal"/><w:next w:val="Normal"/><w:qFormat/>'
            '<w:rPr><w:rFonts w:ascii="Georgia" w:hAnsi="Georgia"/><w:sz w:val="56"/></w:rPr>')
    + style("paragraph", "Subtitle", "Subtitle", '<w:basedOn w:val="Normal"/><w:qFormat/>'
            '<w:rPr><w:color w:val="595959"/><w:sz w:val="28"/></w:rPr>')
    + "".join(
        style("paragraph", f"Heading{n}", f"heading {n}", '<w:basedOn w:val="Normal"/><w:next w:val="Normal"/>'
              f'<w:qFormat/><w:pPr><w:keepNext/><w:outlineLvl w:val="{n - 1}"/></w:pPr>'
              f'<w:rPr><w:b/><w:color w:val="0F4761"/><w:sz w:val="{44 - 6 * n}"/></w:rPr>')
        for n in (1, 2, 3)
    )
    + style("paragraph", "Quote", "Quote", '<w:basedOn w:val="Normal"/><w:qFormat/>'
            '<w:pPr><w:jc w:val="center"/></w:pPr><w:rPr><w:i/><w:color w:val="404040"/></w:rPr>')
    + style("paragraph", "ListParagraph", "List Paragraph", '<w:basedOn w:val="Normal"/><w:qFormat/>'
            '<w:pPr><w:ind w:left="720"/><w:contextualSpacing/></w:pPr>')
    + style("character", "DefaultParagraphFont", "Default Paragraph Font", "<w:uiPriority w:val=\"1\"/>", default=True)
    + style("character", "Hyperlink", "Hyperlink", '<w:rPr><w:color w:val="467886"/><w:u w:val="single"/></w:rPr>')
    + style("character", "CommentReference", "annotation reference", '<w:rPr><w:sz w:val="16"/></w:rPr>')
    + style("table", "TableNormal", "Normal Table", '<w:tblPr><w:tblInd w:w="0" w:type="dxa"/><w:tblCellMar>'
            '<w:left w:w="108" w:type="dxa"/><w:right w:w="108" w:type="dxa"/></w:tblCellMar></w:tblPr>', default=True)
    + style("table", "TableGrid", "Table Grid", '<w:basedOn w:val="TableNormal"/><w:tblPr><w:tblBorders>'
            + "".join(f'<w:{side} w:val="single" w:sz="4" w:space="0" w:color="auto"/>'
                      for side in ("top", "left", "bottom", "right", "insideH", "insideV"))
            + "</w:tblBorders></w:tblPr>")
    + "</w:styles>"
)


def level(ilvl, fmt, text):
    return (f'<w:lvl w:ilvl="{ilvl}"><w:start w:val="1"/><w:numFmt w:val="{fmt}"/>'
            f'<w:lvlText w:val="{text}"/><w:lvlJc w:val="left"/>'
            f'<w:pPr><w:ind w:left="{720 * (ilvl + 1)}" w:hanging="360"/></w:pPr></w:lvl>')


NUMBERING = (
    DECL + f'<w:numbering xmlns:w="{W}">'
    '<w:abstractNum w:abstractNumId="0"><w:multiLevelType w:val="hybridMultilevel"/>'
    + level(0, "bullet", "•") + level(1, "bullet", "◦") + "</w:abstractNum>"
    '<w:abstractNum w:abstractNumId="1"><w:multiLevelType w:val="hybridMultilevel"/>'
    + level(0, "decimal", "%1.") + level(1, "lowerLetter", "%2.") + "</w:abstractNum>"
    '<w:num w:numId="1"><w:abstractNumId w:val="0"/></w:num>'
    '<w:num w:numId="2"><w:abstractNumId w:val="1"/></w:num></w:numbering>'
)


def rels_xml(rels):
    items = "".join(
        f'<Relationship Id="{rid}" Type="{kind}" Target="{target}"'
        + (f' TargetMode="{mode}"' if mode else "") + "/>"
        for rid, kind, target, mode in rels
    )
    return DECL + f'<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">{items}</Relationships>'


def make_styles(*, body_font="Aptos", body_sz=24, after=160, line=278, heading_color="0F4761",
                title_font="Georgia", title_sz=56, h1_rule=None, h2_rule=None, quote_border="94A3B8"):
    h_before = {1: 240, 2: 200, 3: 160}
    h_sz = {1: 38, 2: 32, 3: 26}
    headings = []
    for n in (1, 2, 3):
        bdr = ""
        if n == 1 and h1_rule:
            bdr = f'<w:pBdr><w:bottom w:val="single" w:sz="6" w:space="4" w:color="{h1_rule}"/></w:pBdr>'
        elif n == 2 and h2_rule:
            bdr = f'<w:pBdr><w:bottom w:val="single" w:sz="4" w:space="2" w:color="{h2_rule}"/></w:pBdr>'
        headings.append(
            style("paragraph", f"Heading{n}", f"heading {n}", '<w:basedOn w:val="Normal"/><w:next w:val="Normal"/>'
                  f'<w:qFormat/><w:pPr><w:keepNext/><w:spacing w:before="{h_before[n]}" w:after="80"/>'
                  f'{bdr}<w:outlineLvl w:val="{n - 1}"/></w:pPr>'
                  f'<w:rPr><w:b/><w:color w:val="{heading_color}"/><w:sz w:val="{h_sz[n]}"/></w:rPr>')
        )
    return (
        DECL + f'<w:styles xmlns:w="{W}"><w:docDefaults><w:rPrDefault><w:rPr>'
        f'<w:rFonts w:ascii="{body_font}" w:hAnsi="{body_font}" w:eastAsia="{body_font}" w:cs="{body_font}"/>'
        f'<w:sz w:val="{body_sz}"/><w:szCs w:val="{body_sz}"/><w:lang w:val="en-US"/></w:rPr></w:rPrDefault>'
        f'<w:pPrDefault><w:pPr><w:spacing w:after="{after}" w:line="{line}" w:lineRule="auto"/></w:pPr>'
        "</w:pPrDefault></w:docDefaults>"
        + style("paragraph", "Normal", "Normal", default=True)
        + style("paragraph", "Title", "Title", '<w:basedOn w:val="Normal"/><w:next w:val="Normal"/><w:qFormat/>'
                f'<w:pPr><w:spacing w:after="120"/></w:pPr>'
                f'<w:rPr><w:rFonts w:ascii="{title_font}" w:hAnsi="{title_font}"/><w:b/><w:color w:val="{heading_color}"/><w:sz w:val="{title_sz}"/></w:rPr>')
        + style("paragraph", "Subtitle", "Subtitle", '<w:basedOn w:val="Normal"/><w:qFormat/>'
                '<w:rPr><w:color w:val="595959"/><w:sz w:val="28"/></w:rPr>')
        + "".join(headings)
        + style("paragraph", "Quote", "Quote", '<w:basedOn w:val="Normal"/><w:qFormat/>'
                f'<w:pPr><w:pBdr><w:left w:val="single" w:sz="18" w:space="12" w:color="{quote_border}"/></w:pBdr>'
                '<w:ind w:left="540"/></w:pPr><w:rPr><w:i/><w:color w:val="404040"/></w:rPr>')
        + style("paragraph", "ListParagraph", "List Paragraph", '<w:basedOn w:val="Normal"/><w:qFormat/>'
                '<w:pPr><w:ind w:left="720"/><w:contextualSpacing/></w:pPr>')
        + style("character", "DefaultParagraphFont", "Default Paragraph Font", "<w:uiPriority w:val=\"1\"/>", default=True)
        + style("character", "Hyperlink", "Hyperlink", '<w:rPr><w:color w:val="467886"/><w:u w:val="single"/></w:rPr>')
        + style("character", "CommentReference", "annotation reference", '<w:rPr><w:sz w:val="16"/></w:rPr>')
        + style("table", "TableNormal", "Normal Table", '<w:tblPr><w:tblInd w:w="0" w:type="dxa"/><w:tblCellMar>'
                '<w:left w:w="108" w:type="dxa"/><w:right w:w="108" w:type="dxa"/></w:tblCellMar></w:tblPr>', default=True)
        + style("table", "TableGrid", "Table Grid", '<w:basedOn w:val="TableNormal"/><w:tblPr><w:tblBorders>'
                + "".join(f'<w:{side} w:val="single" w:sz="4" w:space="0" w:color="D0D7DE"/>'
                          for side in ("top", "left", "bottom", "right", "insideH", "insideV"))
                + "</w:tblBorders></w:tblPr>")
        + "</w:styles>"
    )


def package(path, body, *, numbering=False, styles=STYLES, doc_rels=(), overrides=(), parts=(), root_rels=(), stored=(), prepend=()):
    rels = [("rId1", f"{REL}/styles", "styles.xml", None)]
    over = [("/word/document.xml", f"{CT}.document.main+xml"), ("/word/styles.xml", f"{CT}.styles+xml")]
    if numbering:
        rels.append(("rId2", f"{REL}/numbering", "numbering.xml", None))
        over.append(("/word/numbering.xml", f"{CT}.numbering+xml"))
    rels += list(doc_rels)
    over += list(overrides)
    types = (
        DECL + '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">'
        '<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>'
        '<Default Extension="xml" ContentType="application/xml"/>'
        '<Default Extension="png" ContentType="image/png"/>'
        + "".join(f'<Override PartName="{name}" ContentType="{kind}"/>' for name, kind in over)
        + "</Types>"
    )
    root = [("rId1", f"{REL}/officeDocument", "word/document.xml", None)] + list(root_rels)
    entries = [
        ("[Content_Types].xml", types),
        ("_rels/.rels", rels_xml(root)),
        ("word/document.xml", DECL + f"<w:document {NS}><w:body>{body}</w:body></w:document>"),
        ("word/_rels/document.xml.rels", rels_xml(rels)),
        ("word/styles.xml", styles),
    ]
    if numbering:
        entries.append(("word/numbering.xml", NUMBERING))
    entries += list(parts)
    if prepend:  # extra entries placed before word/document.xml
        at = [n for n, _ in entries].index("word/document.xml")
        entries[at:at] = list(prepend)
    path.parent.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(path, "w") as z:
        for name, data in entries:
            info = zipfile.ZipInfo(name, date_time=(1980, 1, 1, 0, 0, 0))
            info.compress_type = zipfile.ZIP_STORED if name in stored or name.endswith(".png") else zipfile.ZIP_DEFLATED
            info.external_attr = 0o644 << 16
            z.writestr(info, data.encode("utf-8") if isinstance(data, str) else data)


def run(text, rpr=""):
    space = ' xml:space="preserve"' if text != text.strip() else ""
    props = f"<w:rPr>{rpr}</w:rPr>" if rpr else ""
    return f"<w:r>{props}<w:t{space}>{text}</w:t></w:r>"


def para(content="", ppr=""):
    props = f"<w:pPr>{ppr}</w:pPr>" if ppr else ""
    return f"<w:p>{props}{content}</w:p>"


def styled(style_id, text):
    return para(run(text), f'<w:pStyle w:val="{style_id}"/>')


def bullet(text, num_id=1, ilvl=0):
    return para(run(text), f'<w:pStyle w:val="ListParagraph"/><w:numPr><w:ilvl w:val="{ilvl}"/>'
                           f'<w:numId w:val="{num_id}"/></w:numPr>')


def cell(content, width=4675):
    return f'<w:tc><w:tcPr><w:tcW w:w="{width}" w:type="dxa"/></w:tcPr>{content}</w:tc>'


GRID = '<w:tblGrid><w:gridCol w:w="4675"/><w:gridCol w:w="4675"/></w:tblGrid>'
TBLPR = '<w:tblPr><w:tblStyle w:val="TableGrid"/><w:tblW w:w="0" w:type="auto"/></w:tblPr>'
GRAPHIC = (
    '<a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture"><pic:pic>'
    '<pic:nvPicPr><pic:cNvPr id="0" name="image1.png"/><pic:cNvPicPr/></pic:nvPicPr>'
    '<pic:blipFill><a:blip r:embed="rId5"/><a:stretch><a:fillRect/></a:stretch></pic:blipFill>'
    '<pic:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="{cx}" cy="{cy}"/></a:xfrm>'
    '<a:prstGeom prst="rect"><a:avLst/></a:prstGeom></pic:spPr></pic:pic></a:graphicData></a:graphic>'
)
INLINE_IMAGE = (
    '<w:r><w:drawing><wp:inline distT="0" distB="0" distL="0" distR="0">'
    '<wp:extent cx="914400" cy="457200"/><wp:docPr id="1" name="Picture 1" descr="Espresso machine"/>'
    + GRAPHIC.format(cx=914400, cy=457200) + "</wp:inline></w:drawing></w:r>"
)
ANCHORED_IMAGE = (
    '<w:r><w:drawing><wp:anchor distT="0" distB="0" distL="114300" distR="114300" simplePos="0" '
    'relativeHeight="1" behindDoc="0" locked="0" layoutInCell="1" allowOverlap="1">'
    '<wp:simplePos x="0" y="0"/><wp:positionH relativeFrom="column"><wp:posOffset>0</wp:posOffset></wp:positionH>'
    '<wp:positionV relativeFrom="paragraph"><wp:posOffset>0</wp:posOffset></wp:positionV>'
    '<wp:extent cx="457200" cy="457200"/><wp:wrapSquare wrapText="bothSides"/>'
    '<wp:docPr id="2" name="Picture 2"/>' + GRAPHIC.format(cx=457200, cy=457200)
    + "</wp:anchor></w:drawing></w:r>"
)
DATE = 'w:author="Reviewer" w:date="2026-01-01T00:00:00Z"'
PART_HEADER = DECL + f'<w:hdr xmlns:w="{W}"><w:p><w:r><w:t>Header text</w:t></w:r></w:p></w:hdr>'
PART_FOOTER = DECL + f'<w:ftr xmlns:w="{W}"><w:p><w:r><w:t>Footer text</w:t></w:r></w:p></w:ftr>'
PART_SETTINGS = DECL + f'<w:settings xmlns:w="{W}"><w:zoom w:percent="100"/><w:defaultTabStop w:val="720"/></w:settings>'
PART_CORE = (DECL + '<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" '
             'xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Extra parts</dc:title></cp:coreProperties>')
PART_APP = (DECL + '<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/extended-properties">'
            "<Application>Senko fixture</Application></Properties>")


def fixtures():
    out = ROOT / "fixtures"
    package(out / "01-plain.docx",
            para(run("Hello, world.")) + para(run("Second paragraph ")) + "<w:p/>" + SECT)
    package(out / "02-run-props.docx", para(
        run("bold", "<w:b/>") + run("italic", "<w:i/>") + run("under", '<w:u w:val="single"/>')
        + run("strike", "<w:strike/>") + run("sup", '<w:vertAlign w:val="superscript"/>')
        + run("font", '<w:rFonts w:ascii="Georgia" w:hAnsi="Georgia"/><w:sz w:val="32"/>')
        + run("color", '<w:color w:val="C00000"/><w:highlight w:val="yellow"/>')
        + run("notbold", '<w:b w:val="0"/>')
        + run("extras", '<w:b/><w:bCs/><w:color w:val="1F3864" w:themeColor="accent1"/>')
        + run("mixed", '<w:rFonts w:ascii="Aptos" w:hAnsi="Calibri"/>')) + SECT)
    package(out / "03-paragraph-props.docx",
            styled("Title", "Seattle Coffee Culture") + styled("Heading1", "Introduction")
            + para(run("Centered"), '<w:jc w:val="center"/>')
            + para(run("Quoted"), '<w:pStyle w:val="Quote"/><w:jc w:val="right"/>')
            + para(run("Indented twice"), '<w:ind w:left="1440"/>')
            + para(run("Hanging"), '<w:spacing w:after="0"/><w:ind w:left="720" w:hanging="360"/>')
            + para(run("Distributed"), '<w:jc w:val="distribute"/>') + SECT)
    package(out / "04-lists.docx",
            bullet("Beans") + bullet("Arabica", ilvl=1) + bullet("Grind", num_id=2) + bullet("Brew", num_id=2)
            + para(run("Not a list"), '<w:numPr><w:ilvl w:val="0"/><w:numId w:val="0"/></w:numPr>')
            + para(run("Unknown list"), '<w:numPr><w:ilvl w:val="0"/><w:numId w:val="9"/></w:numPr>')
            + SECT, numbering=True)
    package(out / "05-tabs-breaks.docx",
            para("<w:r><w:t>Name</w:t><w:tab/><w:t>Value</w:t></w:r>")
            + para("<w:r><w:t>Line one</w:t><w:br/><w:t>Line two</w:t></w:r>")
            + para('<w:r><w:br w:type="page"/></w:r>')
            + para("<w:r><w:lastRenderedPageBreak/><w:t>After break</w:t></w:r>")
            + para('<w:r><w:br w:type="column"/></w:r>')
            + para('<w:r><w:br w:type="textWrapping"/><w:t>x</w:t></w:r>') + SECT)
    package(out / "06-table.docx",
            para(run("Shops")) + "<w:tbl>" + TBLPR + GRID
            + '<w:tr w:rsidR="00C1"><w:trPr><w:tblHeader/></w:trPr>'
            + cell(para(run("Shop"))) + cell(para(run("Since"))) + "</w:tr>"
            + "<w:tr>" + cell(para(run("Victrola"))) + cell(para(run("2000"))) + "</w:tr>"
            + "<w:tr>" + cell("<w:p/>") + "<w:tc>" + para(run("empty left")) + "</w:tc></w:tr>"
            + "</w:tbl><w:p/>" + SECT)
    merged = ("<w:tbl>" + TBLPR + GRID + '<w:tr><w:tc><w:tcPr><w:tcW w:w="9350" w:type="dxa"/>'
              '<w:gridSpan w:val="2"/></w:tcPr>' + para(run("Merged")) + "</w:tc></w:tr></w:tbl>")
    nested = ("<w:tbl>" + TBLPR + GRID + "<w:tr>"
              + cell("<w:tbl>" + TBLPR + GRID + "<w:tr>" + cell(para(run("inner"))) + cell("<w:p/>")
                     + "</w:tr></w:tbl><w:p/>")
              + cell(para(run("outer"))) + "</w:tr></w:tbl>")
    package(out / "07-table-unsupported.docx", merged + "<w:p/>" + nested + "<w:p/>" + SECT)
    package(out / "08-image.docx",
            para(run("Our machine: ") + INLINE_IMAGE) + para(ANCHORED_IMAGE) + SECT,
            doc_rels=[("rId5", f"{REL}/image", "media/image1.png", None)],
            parts=[("word/media/image1.png", PNG)])
    package(out / "09-word-noise.docx",
            '<w:p w:rsidR="00A1" w:rsidRDefault="00A1" w14:paraId="1A2B3C4D" w14:textId="77777777">'
            '<w:pPr><w:rPr><w:lang w:val="en-US"/></w:rPr></w:pPr>'
            '<w:bookmarkStart w:id="0" w:name="_GoBack"/>'
            '<w:r w:rsidRPr="00B2"><w:rPr><w:lang w:val="en-US"/></w:rPr><w:t>Noisy</w:t></w:r>'
            '<w:proofErr w:type="spellStart"/><w:r><w:t>wrd</w:t></w:r><w:proofErr w:type="spellEnd"/>'
            '<w:bookmarkEnd w:id="0"/></w:p>'
            + para('<w:r><w:sym w:font="Wingdings" w:char="F04A"/></w:r>') + SECT)
    package(out / "10-hyperlink.docx",
            para(run("Visit ") + '<w:hyperlink r:id="rId9" w:history="1">'
                 + run("Victrola", '<w:rStyle w:val="Hyperlink"/>') + "</w:hyperlink>" + run(".")) + SECT,
            doc_rels=[("rId9", f"{REL}/hyperlink", "https://victrolacoffee.com", "External")])
    package(out / "11-comments.docx",
            para('<w:commentRangeStart w:id="0"/>' + run("Reviewed text") + '<w:commentRangeEnd w:id="0"/>'
                 '<w:r><w:rPr><w:rStyle w:val="CommentReference"/></w:rPr><w:commentReference w:id="0"/></w:r>')
            + SECT,
            doc_rels=[("rId8", f"{REL}/comments", "comments.xml", None)],
            overrides=[("/word/comments.xml", f"{CT}.comments+xml")],
            parts=[("word/comments.xml", DECL + f'<w:comments xmlns:w="{W}"><w:comment w:id="0" {DATE} '
                    'w:initials="R"><w:p><w:r><w:t>Check this.</w:t></w:r></w:p></w:comment></w:comments>')])
    package(out / "12-tracked-changes.docx",
            para(run("Coffee is ") + f'<w:del w:id="1" {DATE}><w:r><w:delText>bad</w:delText></w:r></w:del>'
                 f'<w:ins w:id="2" {DATE}>' + run("great") + "</w:ins>") + SECT)
    package(out / "13-body-controls.docx",
            '<w:sdt><w:sdtPr><w:id w:val="5"/></w:sdtPr><w:sdtContent>' + para(run("Inside control"))
            + "</w:sdtContent></w:sdt>" + '<w:bookmarkStart w:id="1" w:name="Top"/>' + para(run("After"))
            + '<w:bookmarkEnd w:id="1"/>' + SECT)
    package(out / "14-unicode.docx",
            para("<w:r><w:t>Caf&#233; &amp; t&#xE9; &lt;3 \"quotes\" ☕ 東京</w:t></w:r>")
            + para('<w:r><w:t xml:space="preserve">  </w:t></w:r>')
            + para("<w:r><w:t>Hel</w:t><w:t>lo</w:t></w:r>") + SECT)
    package(out / "15-extra-parts.docx",
            para(run("Body")) + '<w:sectPr><w:headerReference w:type="default" r:id="rId10"/>'
            '<w:footerReference w:type="default" r:id="rId11"/><w:pgSz w:w="12240" w:h="15840"/>'
            '<w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" '
            'w:footer="720" w:gutter="0"/></w:sectPr>',
            doc_rels=[("rId10", f"{REL}/header", "header1.xml", None),
                      ("rId11", f"{REL}/footer", "footer1.xml", None),
                      ("rId12", f"{REL}/settings", "settings.xml", None)],
            overrides=[("/word/header1.xml", f"{CT}.header+xml"), ("/word/footer1.xml", f"{CT}.footer+xml"),
                       ("/word/settings.xml", f"{CT}.settings+xml"),
                       ("/docProps/core.xml", "application/vnd.openxmlformats-package.core-properties+xml"),
                       ("/docProps/app.xml", "application/vnd.openxmlformats-officedocument.extended-properties+xml")],
            root_rels=[("rId2", "http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties",
                        "docProps/core.xml", None),
                       ("rId3", f"{REL}/extended-properties", "docProps/app.xml", None)],
            parts=[("word/header1.xml", PART_HEADER), ("word/footer1.xml", PART_FOOTER),
                   ("word/settings.xml", PART_SETTINGS), ("docProps/core.xml", PART_CORE),
                   ("docProps/app.xml", PART_APP)],
            stored=("docProps/app.xml",))


def templates():
    out = ROOT / "templates"
    blank_styles = make_styles()
    letter_styles = make_styles(body_font="Georgia", body_sz=23, after=160, line=288, heading_color="1F2937", title_font="Georgia", title_sz=48)
    resume_styles = make_styles(body_font="Aptos", body_sz=21, after=80, line=252, heading_color="0F4761", title_font="Aptos", title_sz=44, h1_rule="0F4761")
    report_styles = make_styles(body_font="Aptos", body_sz=22, after=140, line=276, heading_color="1B365D", title_font="Georgia", title_sz=52, h1_rule="CBD5E1")
    resume_sect = (
        '<w:sectPr><w:pgSz w:w="12240" w:h="15840"/>'
        '<w:pgMar w:top="936" w:right="936" w:bottom="936" w:left="936" w:header="540" w:footer="540" w:gutter="0"/>'
        "</w:sectPr>"
    )
    package(out / "blank.docx", "<w:p/>" + SECT, numbering=True, styles=blank_styles)
    package(out / "letter.docx", "".join(para(run(t)) if t else "<w:p/>" for t in (
        "[Your name]", "[Street address]", "[City, ST ZIP]", "[Date]", "",
        "Dear [Recipient],", "[Write your letter here.]", "Sincerely,", "[Your name]")) + SECT, numbering=True, styles=letter_styles)
    package(out / "resume.docx",
            styled("Title", "[Your Name]") + para(run("[Email] · [Phone] · [City]"))
            + styled("Heading1", "Experience") + styled("Heading2", "[Job title], [Company]")
            + bullet("[Accomplishment]") + bullet("[Accomplishment]")
            + styled("Heading1", "Education") + para(run("[Degree], [School], [Year]"))
            + styled("Heading1", "Skills") + bullet("[Skill]") + resume_sect, numbering=True, styles=resume_styles)
    package(out / "report.docx",
            styled("Title", "[Report title]") + styled("Subtitle", "[Subtitle]")
            + styled("Heading1", "Summary") + para(run("[Summarize the key points.]"))
            + styled("Heading1", "Details") + para(run("[Add the details.]")) + SECT, numbering=True, styles=report_styles)


def edge_cases():
    """Packages that probe zip handling. Kept out of fixtures/, whose files the
    conformance suites count; edge/ is exercised by DocxEdgeCase tests."""
    edge = ROOT / "edge"
    decoy = DECL + f"<w:document {NS}><w:body>{para(run('Decoy')) + SECT}</w:body></w:document>"
    package(edge / "16-colliding-entry.docx", para(run("Real")) + SECT,
            prepend=[("backup/word/document.xml", decoy)])
    # Python writes a 2-byte deflate stream for the empty part (method 8, sizes 2/0).
    package(edge / "17-empty-deflated-part.docx", para(run("Body")) + SECT,
            parts=[("word/empty.xml", b"")])
    # XML comments and a processing instruction at body, paragraph and property level.
    package(edge / "18-xml-comments.docx",
            "<!-- body comment -->"
            '<w:p><!-- inline comment --><w:pPr><!-- ppr comment --><w:jc w:val="center"/></w:pPr>'
            + run("Text", "<!-- rpr comment --><w:b/>") + "</w:p><?senko-test data?>" + SECT)
    # An OLE compound file (legacy .doc or a password-protected .docx) with a .docx name.
    (edge / "19-legacy-word.docx").write_bytes(
        bytes([0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]) + bytes(504))


def agent_fixtures():
    """Documents for agent/edit-cases.json that no conformance fixture covers.
    Kept out of fixtures/, whose files the conformance suites count."""
    # A raw `w:b` (a value the reader doesn't understand) and a raw `w:color`.
    package(ROOT / "agent" / "fixtures" / "raw-run-props.docx",
            para(run("Raw bold", '<w:b w:val="yes"/>') + run(" and theme color", '<w:color w:val="1F3864" w:themeColor="accent1"/>'))
            + para(run("Second")) + SECT)


if __name__ == "__main__":
    fixtures()
    templates()
    edge_cases()
    agent_fixtures()
    print("wrote", ROOT / "fixtures", ",", ROOT / "templates", ",", ROOT / "edge", "and", ROOT / "agent" / "fixtures")
