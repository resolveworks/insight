#!/usr/bin/env python3
"""Regenerate `unicode.pdf`, the UTF-8 citation and figure-occurrence fixture.

Run `python3 crates/insight-core/tests/fixtures/generate_unicode_fixtures.py`; it
writes the file next to itself and needs only the Python standard library, so its
output is byte-for-byte stable.

`unicode.pdf` is three US letter pages of native Helvetica/WinAnsi text: pages 1
and 2 draw the *same* JPEG XObject, and every page ends with the same sentence.
The accented words are one byte in WinAnsi and two or three bytes in UTF-8.

The text lives in `PDF_PAGES`; the tests assert those exact strings.
"""

import base64
from pathlib import Path

OUT = Path(__file__).resolve().parent

# 48x32 solid-colour JPEG (DCTDecode) part: a fixture image is a real encoded
# image, not an uncompressed raster.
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


if __name__ == "__main__":
    build_pdf(OUT / "unicode.pdf")
