"""Writes src/shared/docs/prototype/d2b-rich.docx: an ordinary document with a title, headings,
paragraphs, a bulleted and a numbered list, a table and an inline picture (D2b screenshots)."""
import struct, sys, zipfile, zlib

root = sys.argv[1]
src = zipfile.ZipFile(f"{root}/src/shared/docs/fixtures/04-lists.docx")
styles = src.read("word/styles.xml")
numbering = src.read("word/numbering.xml")


def png(w, h):
    rows = b""
    for y in range(h):
        row = bytearray([0])
        for x in range(w):
            sky = y < h * 0.6
            r, g, b = (70 + x * 120 // w, 130 + y * 60 // h, 200) if sky else (60, 120 + x * 40 // w, 70)
            if (x - w * 0.75) ** 2 + (y - h * 0.3) ** 2 < (h * 0.12) ** 2:
                r, g, b = 250, 210, 80
            row += bytes([r, g, b])
        rows += bytes(row)

    def chunk(t, d):
        return struct.pack(">I", len(d)) + t + d + struct.pack(">I", zlib.crc32(t + d) & 0xFFFFFFFF)

    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(rows, 9)) + chunk(b"IEND", b""))


def p(text, style=None, num=None):
    ppr = ""
    if style or num:
        ppr = ("<w:pPr>" + (f'<w:pStyle w:val="{style}"/>' if style else "")
               + (f'<w:numPr><w:ilvl w:val="0"/><w:numId w:val="{num}"/></w:numPr>' if num else "") + "</w:pPr>")
    return f'<w:p>{ppr}<w:r><w:t xml:space="preserve">{text}</w:t></w:r></w:p>'


def cell(text, bold=False):
    rpr = "<w:rPr><w:b/></w:rPr>" if bold else ""
    return f'<w:tc><w:tcPr><w:tcW w:w="3120" w:type="dxa"/></w:tcPr><w:p><w:r>{rpr}<w:t>{text}</w:t></w:r></w:p></w:tc>'


rows = [("Shop", "Since", "Roast"), ("Victrola", "2000", "Medium"), ("Elm", "2015", "Light"), ("Caffe Vita", "1995", "Dark")]
table = ('<w:tbl><w:tblPr><w:tblStyle w:val="TableGrid"/><w:tblW w:w="0" w:type="auto"/></w:tblPr>'
         '<w:tblGrid><w:gridCol w:w="3120"/><w:gridCol w:w="3120"/><w:gridCol w:w="3120"/></w:tblGrid>'
         + "".join("<w:tr>" + "".join(cell(c, i == 0) for c in r) + "</w:tr>" for i, r in enumerate(rows)) + "</w:tbl>")
picture = ('<w:p><w:pPr><w:jc w:val="center"/></w:pPr><w:r><w:drawing><wp:inline distT="0" distB="0" distL="0" distR="0">'
           '<wp:extent cx="2743200" cy="1371600"/><wp:docPr id="1" name="Picture 1" descr="A hill under a blue sky"/>'
           '<a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture"><pic:pic><pic:nvPicPr>'
           '<pic:cNvPr id="0" name="image1.png"/><pic:cNvPicPr/></pic:nvPicPr><pic:blipFill><a:blip r:embed="rId5"/>'
           '<a:stretch><a:fillRect/></a:stretch></pic:blipFill><pic:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="2743200" cy="1371600"/>'
           '</a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></pic:spPr></pic:pic></a:graphicData></a:graphic></wp:inline>'
           '</w:drawing></w:r></w:p>')
lorem = ("Seattle's coffee shops grew from a handful of espresso carts into a culture of their own. "
         "Roasters, baristas and regulars trade notes on beans, brewing and the best seat by the window.")
body = (p("Seattle Coffee Culture", "Title")
        + p("Introduction", "Heading1") + p(lorem) + p("Each neighbourhood has its favourites, and most of them roast in house.")
        + p("What to try", "Heading2") + p("A pour-over from a single origin", "ListParagraph", 1)
        + p("An espresso, short and sweet", "ListParagraph", 1) + p("A cortado on a rainy afternoon", "ListParagraph", 1)
        + p("How to brew at home", "Heading2") + p("Grind the beans just before brewing", "ListParagraph", 2)
        + p("Heat the water to 94 °C", "ListParagraph", 2) + p("Pour slowly in circles", "ListParagraph", 2)
        + p("Shops", "Heading1") + table + p("")
        + picture + p("The hills above the city at dawn.", "Quote")
        + p("Notes", "Heading1") + p(lorem) + p(lorem)
        + '<w:sectPr><w:pgSz w:w="12240" w:h="15840"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" '
          'w:header="720" w:footer="720" w:gutter="0"/></w:sectPr>')
ns = ('xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" '
      'xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" '
      'xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" '
      'xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture"')
document = f'<?xml version="1.0" encoding="UTF-8" standalone="yes"?>\n<w:document {ns}><w:body>{body}</w:body></w:document>'
types = ('<?xml version="1.0" encoding="UTF-8" standalone="yes"?>\n<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">'
         '<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>'
         '<Default Extension="xml" ContentType="application/xml"/><Default Extension="png" ContentType="image/png"/>'
         '<Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>'
         '<Override PartName="/word/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml"/>'
         '<Override PartName="/word/numbering.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.numbering+xml"/></Types>')
rels = ('<?xml version="1.0" encoding="UTF-8" standalone="yes"?>\n<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">'
        '<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" '
        'Target="word/document.xml"/></Relationships>')
doc_rels = ('<?xml version="1.0" encoding="UTF-8" standalone="yes"?>\n<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">'
            '<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>'
            '<Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/numbering" Target="numbering.xml"/>'
            '<Relationship Id="rId5" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/image1.png"/>'
            '</Relationships>')
out = zipfile.ZipFile(f"{root}/src/shared/docs/prototype/d2b-rich.docx", "w", zipfile.ZIP_DEFLATED)
for name, data in [("[Content_Types].xml", types), ("_rels/.rels", rels), ("word/document.xml", document),
                   ("word/_rels/document.xml.rels", doc_rels), ("word/styles.xml", styles), ("word/numbering.xml", numbering),
                   ("word/media/image1.png", png(240, 120))]:
    info = zipfile.ZipInfo(name, (2026, 10, 13, 0, 0, 0))
    info.compress_type = zipfile.ZIP_DEFLATED
    out.writestr(info, data)
out.close()
