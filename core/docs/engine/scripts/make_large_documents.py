#!/usr/bin/env python3
"""Writes ordinary large Word documents for measuring WordCraft's memory (D1a's limits).

    python3 make_large_documents.py <out dir> [photo.jpg ...]

Every file is an ordinary document, written the way Word writes one: body text in paragraphs,
some with bold and italic runs, headings, a long table, and photos of normal size. Nothing here
probes a parser (no deep nesting, no oversized names, no compression tricks). The photos are
JPEG files given on the command line (any ordinary photos); without them the picture documents
are skipped.
"""
import os
import random
import sys
import zipfile

W = 'xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"'
R = 'xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"'
DRAWING = ('xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" '
           'xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" '
           'xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture"')
WORDS = ("the of and to in a is that for it as was with be by on not he this are or his from at which but have "
         "an they you were her she there been one all we their has would when if so no will more can who said "
         "coffee roast morning city harbor market report quarter sales growth team plan review draft notes").split()


def sentence(rng, n):
    words = [rng.choice(WORDS) for _ in range(n)]
    return " ".join(words).capitalize() + "."


def paragraph(rng, runs, words=60):
    """A paragraph of about `words` words, in `runs` runs alternating plain, bold and italic."""
    parts = []
    for i in range(runs):
        props = ["", "<w:rPr><w:b/></w:rPr>", "<w:rPr><w:i/></w:rPr>"][i % 3]
        text = sentence(rng, max(3, words // runs))
        parts.append(f'<w:r>{props}<w:t xml:space="preserve">{text} </w:t></w:r>')
    return "<w:p>" + "".join(parts) + "</w:p>"


def heading(text):
    return f'<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>{text}</w:t></w:r></w:p>'


def picture(i, rid, cx, cy):
    return (f'<w:p><w:r><w:drawing><wp:inline><wp:extent cx="{cx}" cy="{cy}"/><wp:docPr id="{i + 1}" name="Picture {i + 1}"/>'
            f'<a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture"><pic:pic>'
            f'<pic:nvPicPr><pic:cNvPr id="{i + 1}" name="photo{i}.jpg"/><pic:cNvPicPr/></pic:nvPicPr>'
            f'<pic:blipFill><a:blip r:embed="{rid}"/><a:stretch><a:fillRect/></a:stretch></pic:blipFill>'
            f'<pic:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="{cx}" cy="{cy}"/></a:xfrm><a:prstGeom prst="rect"/></pic:spPr>'
            f'</pic:pic></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>')


def table(rng, rows, cols):
    out = ["<w:tbl><w:tblPr><w:tblStyle w:val=\"TableGrid\"/><w:tblW w:w=\"0\" w:type=\"auto\"/></w:tblPr><w:tblGrid>"]
    out += ['<w:gridCol w:w="1800"/>'] * cols
    out.append("</w:tblGrid>")
    for r in range(rows):
        cells = "".join(f"<w:tc><w:p><w:r><w:t>{rng.choice(WORDS)} {r}.{c}</w:t></w:r></w:p></w:tc>" for c in range(cols))
        out.append(f"<w:tr>{cells}</w:tr>")
    out.append("</w:tbl><w:p/>")
    return "".join(out)


def write(path, body, media=()):
    rels = ['<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>']
    for rid, name, _ in media:
        rels.append(f'<Relationship Id="{rid}" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/{name}"/>')
    document = (f'<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document {W} {R} {DRAWING}><w:body>'
                + "".join(body) + '<w:sectPr><w:pgSz w:w="12240" w:h="15840"/><w:pgMar w:top="1440" w:right="1440" '
                'w:bottom="1440" w:left="1440"/></w:sectPr></w:body></w:document>')
    styles = (f'<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:styles {W}><w:style w:type="paragraph" w:default="1" '
              'w:styleId="Normal"><w:name w:val="Normal"/></w:style><w:style w:type="paragraph" w:styleId="Heading1">'
              '<w:name w:val="heading 1"/><w:basedOn w:val="Normal"/><w:pPr><w:keepNext/></w:pPr><w:rPr><w:b/>'
              '<w:sz w:val="32"/></w:rPr></w:style><w:style w:type="table" w:styleId="TableGrid"><w:name w:val="Table Grid"/>'
              '</w:style></w:styles>')
    types = ('<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">'
             '<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>'
             '<Default Extension="xml" ContentType="application/xml"/><Default Extension="jpg" ContentType="image/jpeg"/>'
             '<Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>'
             '<Override PartName="/word/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml"/></Types>')
    root = ('<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">'
            '<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>')
    doc_rels = ('<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">'
                + "".join(rels) + "</Relationships>")
    with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as z:
        z.writestr("[Content_Types].xml", types)
        z.writestr("_rels/.rels", root)
        z.writestr("word/document.xml", document)
        z.writestr("word/styles.xml", styles)
        z.writestr("word/_rels/document.xml.rels", doc_rels)
        for _, name, data in media:
            z.writestr(zipfile.ZipInfo(f"word/media/{name}"), data, compress_type=zipfile.ZIP_STORED)
    size = sum(i.file_size for i in zipfile.ZipFile(path).infolist())
    print(f"{os.path.basename(path)}: {os.path.getsize(path)} bytes, {size} uncompressed")


def text_document(out, name, paragraphs, runs, words=60):
    rng = random.Random(paragraphs * 31 + runs)
    body = []
    for i in range(paragraphs):
        if i % 40 == 0:
            body.append(heading(f"Section {i // 40 + 1}"))
        body.append(paragraph(rng, runs, words))
    write(os.path.join(out, name), body)


def main():
    out, photos = sys.argv[1], sys.argv[2:]
    os.makedirs(out, exist_ok=True)
    # Long text: about 60 words per paragraph, a heading every 40 paragraphs.
    for paragraphs in (2_000, 20_000, 60_000, 120_000):
        text_document(out, f"text-{paragraphs}.docx", paragraphs, 1)
    # Many formatted runs: the same text in 6 runs per paragraph.
    for paragraphs in (20_000, 60_000):
        text_document(out, f"runs-{paragraphs}.docx", paragraphs, 6)
    # Many short paragraphs: about 5 words each (lists, addresses, notes).
    for paragraphs in (100_000,):
        text_document(out, f"short-{paragraphs}.docx", paragraphs, 1, 5)
    # A long table: 5 columns.
    for rows in (5_000, 20_000):
        rng = random.Random(rows)
        write(os.path.join(out, f"table-{rows}.docx"), [heading("Inventory"), table(rng, rows, 5)])
    # Photos of normal size, one per paragraph between text.
    if photos:
        data = [open(p, "rb").read() for p in photos]
        for count in (50, 150):
            rng = random.Random(count)
            media, body = [], []
            for i in range(count):
                rid, name = f"rId{i + 10}", f"image{i + 1}.jpg"
                media.append((rid, name, data[i % len(data)]))
                body.append(paragraph(rng, 1))
                body.append(picture(i, rid, 5486400, 3657600))
            write(os.path.join(out, f"photos-{count}.docx"), body, media)


if __name__ == "__main__":
    main()
