#!/usr/bin/env python3
"""Regenerate `unicode.pdf` and `unicode.pptx`, the multi-unit fixtures the Xberg
qualification tests read.

Run `python3 crates/insight-core/tests/fixtures/generate_unicode_fixtures.py`; it
writes both files next to itself and needs only the Python standard library, so
its output is byte-for-byte stable.

`unicode.pdf` is three US letter pages of native Helvetica/WinAnsi text: pages 1
and 2 draw the *same* JPEG XObject, and every page ends with the same sentence.
The accented words are one byte in WinAnsi and two or three bytes in UTF-8.
`unicode.pptx` is three slides: slide 1 carries CJK text, slides 2 and 3 draw the
same PNG part, and every slide repeats one accented sentence verbatim.

The text lives in `PDF_PAGES` and `PPTX_SLIDES`; the tests assert those exact
strings.
"""

import base64
import io
import zipfile
from pathlib import Path

OUT = Path(__file__).resolve().parent

# 48x32 solid-colour JPEG (DCTDecode) and PNG parts: a fixture image is a real
# encoded image, not an uncompressed raster.
JPEG = base64.b64decode(
    """
    /9j/4AAQSkZJRgABAQAAAQABAAD/2wBDAA0JCgsKCA0LCgsODg0PEyAVExISEyccHhcgLikxMC4pLSwzOko+MzZGNywtQFdB
    RkxOUlNSMj5aYVpQYEpRUk//2wBDAQ4ODhMREyYVFSZPNS01T09PT09PT09PT09PT09PT09PT09PT09PT09PT09PT09PT09P
    T09PT09PT09PT09PT0//wAARCAAgADADASIAAhEBAxEB/8QAHwAAAQUBAQEBAQEAAAAAAAAAAAECAwQFBgcICQoL/8QAtRAA
    AgEDAwIEAwUFBAQAAAF9AQIDAAQRBRIhMUEGE1FhByJxFDKBkaEII0KxwRVS0fAkM2JyggkKFhcYGRolJicoKSo0NTY3ODk6
    Q0RFRkdISUpTVFVWV1hZWmNkZWZnaGlqc3R1dnd4eXqDhIWGh4iJipKTlJWWl5iZmqKjpKWmp6ipqrKztLW2t7i5usLDxMXG
    x8jJytLT1NXW19jZ2uHi4+Tl5ufo6erx8vP09fb3+Pn6/8QAHwEAAwEBAQEBAQEBAQAAAAAAAAECAwQFBgcICQoL/8QAtREA
    AgECBAQDBAcFBAQAAQJ3AAECAxEEBSExBhJBUQdhcRMiMoEIFEKRobHBCSMzUvAVYnLRChYkNOEl8RcYGRomJygpKjU2Nzg5
    OkNERUZHSElKU1RVVldYWVpjZGVmZ2hpanN0dXZ3eHl6goOEhYaHiImKkpOUlZaXmJmaoqOkpaanqKmqsrO0tba3uLm6wsPE
    xcbHyMnK0tPU1dbX2Nna4uPk5ebn6Onq8vP09fb3+Pn6/9oADAMBAAIRAxEAPwDKooopH1YUUUUAFFFFABRRRQAUUUUAFFFF
    AH//2Q==
    """
)
PNG = base64.b64decode(
    """
    iVBORw0KGgoAAAANSUhEUgAAADAAAAAgCAIAAADbtmxLAAAAM0lEQVR42u3OAQ0AMAgAIH0Qg5nYWK/hHCQgqyc2ebGMkJCQ
    kJCQkJCQkJCQkJCQ0O3QB/xeAYABxScJAAAAAElFTkSuQmCC
    """
)

PDF_PAGES = [
    [
        "Résumé de l'enquête: la façade est en travaux.",
        "Repeated line: the café figures agree.",
    ],
    [
        "Deuxième page: les données provisoires.",
        "Repeated line: the café figures agree.",
    ],
    [
        "Troisième page: le coût total est 1 250 euros.",
        "Repeated line: the café figures agree.",
    ],
]

PPTX_SLIDES = [
    ("報告: 東京の売上は前年比で増加した。", "Repeated phrase: données vérifiées."),
    ("Deuxième diapositive.", "Repeated phrase: données vérifiées."),
    ("Troisième diapositive.", "Repeated phrase: données vérifiées."),
]


def winansi_literal(text):
    """One PDF literal string: `text` in cp1252, non-ASCII escaped as octal."""
    out = bytearray(b"(")
    for byte in text.encode("cp1252"):
        if byte in b"\\()":
            out += b"\\" + bytes([byte])
        elif byte > 126:
            out += b"\\" + format(byte, "o").encode("ascii")
        else:
            out += bytes([byte])
    return bytes(out) + b")"


def page_content(lines, draw_image):
    ops = [b"BT /F1 14 Tf 72 720 Td 16 TL"]
    for index, line in enumerate(lines):
        if index:
            ops.append(b"T*")
        ops.append(winansi_literal(line) + b" Tj")
    ops.append(b"ET")
    if draw_image:
        ops.append(b"q 192 0 0 128 72 560 cm /Im1 Do Q")
    return b"\n".join(ops) + b"\n"


def build_pdf(path):
    objects = []

    def add(body):
        objects.append(body)
        return len(objects)

    content_ids = []
    for lines, draw_image in zip(PDF_PAGES, (True, True, False)):
        stream = page_content(lines, draw_image)
        content_ids.append(
            add(b"<< /Length %d >>\nstream\n" % len(stream) + stream + b"endstream")
        )
    image_id = add(
        b"<< /Type /XObject /Subtype /Image /Width 48 /Height 32 /ColorSpace /DeviceRGB"
        b" /BitsPerComponent 8 /Filter /DCTDecode /Length %d >>\nstream\n" % len(JPEG)
        + JPEG
        + b"\nendstream"
    )
    font_id = add(
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
    )
    pages_id = len(objects) + len(PDF_PAGES) + 1
    page_ids = []
    for content_id, draw_image in zip(content_ids, (True, True, False)):
        resources = b"/Font << /F1 %d 0 R >>" % font_id
        if draw_image:
            resources += b" /XObject << /Im1 %d 0 R >>" % image_id
        page_ids.append(
            add(
                b"<< /Type /Page /Parent %d 0 R /MediaBox [0 0 612 792] /Resources << "
                % pages_id
                + resources
                + b" >> /Contents %d 0 R >>" % content_id
            )
        )
    kids = b" ".join(b"%d 0 R" % page for page in page_ids)
    assert add(b"<< /Type /Pages /Kids [" + kids + b"] /Count 3 >>") == pages_id
    catalog_id = add(b"<< /Type /Catalog /Pages %d 0 R >>" % pages_id)
    info_id = add(b"<< /Producer (Insight Xberg qualification fixtures) >>")

    out = bytearray(b"%PDF-1.7\n%\xe2\xe3\xcf\xd3\n")
    offsets = []
    for number, body in enumerate(objects, start=1):
        offsets.append(len(out))
        out += b"%d 0 obj\n" % number + body + b"\nendobj\n"
    xref_at = len(out)
    out += b"xref\n0 %d\n0000000000 65535 f \n" % (len(objects) + 1)
    for offset in offsets:
        out += b"%010d 00000 n \n" % offset
    out += b"trailer\n<< /Size %d /Root %d 0 R /Info %d 0 R >>\nstartxref\n%d\n" % (
        len(objects) + 1,
        catalog_id,
        info_id,
        xref_at,
    )
    out += b"%%EOF\n"
    path.write_bytes(bytes(out))


SLIDE = (
    '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>\n'
    '<p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main"'
    ' xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"'
    ' xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">\n'
    "  <p:cSld><p:spTree>\n"
    "    <p:sp><p:txBody>\n"
    "      <a:p><a:r><a:t>{first}</a:t></a:r></a:p>\n"
    "      <a:p><a:r><a:t>{second}</a:t></a:r></a:p>\n"
    "    </p:txBody></p:sp>\n"
    "{picture}"
    "  </p:spTree></p:cSld>\n"
    "</p:sld>\n"
)

PICTURE = (
    "    <p:pic>\n"
    '      <p:nvPicPr><p:cNvPr id="2" name="Figure"/><p:cNvPicPr/><p:nvPr/></p:nvPicPr>\n'
    '      <p:blipFill><a:blip r:embed="rId1"/><a:stretch><a:fillRect/></a:stretch></p:blipFill>\n'
    '      <p:spPr><a:xfrm><a:off x="914400" y="914400"/><a:ext cx="457200" cy="304800"/>'
    "</a:xfrm><a:prstGeom prst=\"rect\"/></p:spPr>\n"
    "    </p:pic>\n"
)

CONTENT_TYPES = (
    '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>\n'
    '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">\n'
    '  <Default Extension="xml" ContentType="application/xml"/>\n'
    '  <Default Extension="png" ContentType="image/png"/>\n'
    '  <Override PartName="/ppt/presentation.xml" ContentType="application/'
    'vnd.openxmlformats-officedocument.presentationml.presentation.main+xml"/>\n'
    + "".join(
        '  <Override PartName="/ppt/slides/slide%d.xml" ContentType="application/'
        'vnd.openxmlformats-officedocument.presentationml.slide+xml"/>\n' % index
        for index in range(1, len(PPTX_SLIDES) + 1)
    )
    + "</Types>\n"
)

PRESENTATION = (
    '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>\n'
    '<p:presentation xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main"'
    ' xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">\n'
    "  <p:sldIdLst>"
    + "".join(
        '<p:sldId id="%d" r:id="rId%d"/>' % (255 + index, index)
        for index in range(1, len(PPTX_SLIDES) + 1)
    )
    + "</p:sldIdLst>\n</p:presentation>\n"
)


def build_pptx(path):
    buffer = io.BytesIO()
    with zipfile.ZipFile(buffer, "w", zipfile.ZIP_DEFLATED) as archive:

        def write(name, content):
            info = zipfile.ZipInfo(name, date_time=(2020, 1, 1, 0, 0, 0))
            info.compress_type = zipfile.ZIP_DEFLATED
            archive.writestr(info, content)

        write("[Content_Types].xml", CONTENT_TYPES)
        write(
            "_rels/.rels",
            '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>\n'
            '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">\n'
            '  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/'
            '2006/relationships/officeDocument" Target="ppt/presentation.xml"/>\n'
            "</Relationships>\n",
        )
        write("ppt/presentation.xml", PRESENTATION)
        write(
            "ppt/_rels/presentation.xml.rels",
            '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>\n'
            '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">\n'
            + "".join(
                '  <Relationship Id="rId%d" Type="http://schemas.openxmlformats.org/'
                'officeDocument/2006/relationships/slide" Target="slides/slide%d.xml"/>\n'
                % (index, index)
                for index in range(1, len(PPTX_SLIDES) + 1)
            )
            + "</Relationships>\n",
        )
        for index, (first, second) in enumerate(PPTX_SLIDES, start=1):
            write(
                "ppt/slides/slide%d.xml" % index,
                SLIDE.format(
                    first=first, second=second, picture=PICTURE if index > 1 else ""
                ),
            )
            if index > 1:
                write(
                    "ppt/slides/_rels/slide%d.xml.rels" % index,
                    '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>\n'
                    '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">\n'
                    '  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/'
                    'officeDocument/2006/relationships/image" Target="../media/image1.png"/>\n'
                    "</Relationships>\n",
                )
        write("ppt/media/image1.png", PNG)
    path.write_bytes(buffer.getvalue())


if __name__ == "__main__":
    build_pdf(OUT / "unicode.pdf")
    build_pptx(OUT / "unicode.pptx")
