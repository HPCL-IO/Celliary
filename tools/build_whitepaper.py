from pathlib import Path
import math
import re
import sys
from reportlab.lib.pagesizes import A4
from reportlab.lib.units import mm
from reportlab.lib.colors import HexColor
from reportlab.lib.enums import TA_CENTER, TA_LEFT
from reportlab.lib.styles import ParagraphStyle
from reportlab.pdfbase import pdfmetrics
from reportlab.pdfbase.ttfonts import TTFont
from reportlab.platypus import (BaseDocTemplate, PageTemplate, Frame, Paragraph, Spacer, Table, TableStyle,
                                KeepTogether, Flowable, CondPageBreak)

ROOT = Path(__file__).resolve().parents[1]
SRC = ROOT / "docs" / "whitepaper.md"
OUT = ROOT / "output"
OUT.mkdir(exist_ok=True)
PDF = OUT / (sys.argv[1] if len(sys.argv) > 1 else "celliary-whitepaper.pdf")

FONTS = Path("C:/Windows/Fonts")
for name, file in [("UI", "segoeui.ttf"), ("UI-B", "seguisb.ttf"), ("UI-I", "segoeuii.ttf"),
                   ("UI-BI", "seguisbi.ttf"), ("UI-H", "segoeuib.ttf"), ("Code", "consola.ttf")]:
    pdfmetrics.registerFont(TTFont(name, str(FONTS / file)))
pdfmetrics.registerFontFamily("UI", normal="UI", bold="UI-B", italic="UI-I", boldItalic="UI-BI")

C = {"ink": "#14283F", "muted": "#53657A", "line": "#CBD5E1", "soft": "#F4F6F9", "white": "#FFFFFF",
     "honey": "#C77D0A", "honey_bg": "#FFF4DF", "honey_mid": "#F3C774", "teal": "#087F8C", "teal_bg": "#E4F3F2",
     "red": "#B4372F", "red_bg": "#FBE7E4", "grey": "#7D8A98", "grey_bg": "#ECEFF3", "blue": "#315FA3"}


def col(k):
    return HexColor(C.get(k, k))


PAGE_W, PAGE_H = A4
M = 20 * mm
CW = PAGE_W - 2 * M


def st(name, **kw):
    base = dict(fontName="UI", fontSize=10.3, leading=15.2, textColor=col("ink"), spaceAfter=6, bulletFontName="UI")
    base.update(kw)
    return ParagraphStyle(name, **base)


S = {
    "title": st("title", fontName="UI-H", fontSize=24, leading=29, spaceAfter=4),
    "sub": st("sub", fontSize=10, leading=14, textColor=col("muted"), spaceAfter=14),
    "lead": st("lead", fontSize=11, leading=16.5, spaceAfter=0),
    "body": st("body"),
    "h2": st("h2", fontName="UI-H", fontSize=14, leading=19, textColor=col("honey"), spaceBefore=10, spaceAfter=5),
    "bullet": st("bullet", leftIndent=13, bulletIndent=2, spaceAfter=3),
    "cell": st("cell", fontSize=8.9, leading=12.3, spaceAfter=0),
    "cellb": st("cellb", fontName="UI-B", fontSize=8.9, leading=12.3, spaceAfter=0),
    "src": st("src", fontSize=8.4, leading=12, textColor=col("muted"), spaceAfter=2),
    "caption": st("caption", fontSize=8.6, leading=12, textColor=col("muted"), alignment=TA_CENTER, spaceBefore=2,
                  spaceAfter=10),
}


def inline(t):
    t = t.replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;")
    t = re.sub(r'"([^"]+)"', "\u201c\\1\u201d", t)
    t = re.sub(r"(\w)'(\w)", "\\1\u2019\\2", t)
    t = re.sub(r"(\w)'(\s|$)", "\\1\u2019\\2", t)
    t = re.sub(r"`([^`]+)`", r'<font name="Code" size="9.2">\1</font>', t)
    t = re.sub(r"\*\*([^*]+)\*\*", r"<b>\1</b>", t)
    t = re.sub(r"(https?://[^\s<]+)", lambda m: f'<a href="{m.group(1)}" color="{C["blue"]}">{m.group(1)}</a>', t)
    return t


def hexagon(c, cx, cy, r, fill, stroke, lw=1.2):
    p = c.beginPath()
    for i in range(6):
        a = math.radians(60 * i + 30)
        x, y = cx + r * math.cos(a), cy + r * math.sin(a)
        if i == 0:
            p.moveTo(x, y)
        else:
            p.lineTo(x, y)
    p.close()
    c.setFillColor(col(fill))
    c.setStrokeColor(col(stroke))
    c.setLineWidth(lw)
    c.drawPath(p, fill=1, stroke=1)


def label(c, x, y, text, size=7.6, color="ink", font="UI", anchor="middle"):
    c.setFillColor(col(color))
    c.setFont(font, size)
    if anchor == "middle":
        c.drawCentredString(x, y, text)
    elif anchor == "start":
        c.drawString(x, y, text)
    else:
        c.drawRightString(x, y, text)


def rbox(c, x, y, w, h, fill, stroke, r=4, lw=0.8):
    c.setFillColor(col(fill))
    c.setStrokeColor(col(stroke))
    c.setLineWidth(lw)
    c.roundRect(x, y, w, h, r, fill=1, stroke=1)


def arrow(c, x1, y1, x2, y2, color="grey"):
    c.setStrokeColor(col(color))
    c.setFillColor(col(color))
    c.setLineWidth(0.9)
    c.line(x1, y1, x2, y2)
    a = math.atan2(y2 - y1, x2 - x1)
    s = 4.5
    p = c.beginPath()
    p.moveTo(x2, y2)
    p.lineTo(x2 - s * math.cos(a - 0.4), y2 - s * math.sin(a - 0.4))
    p.lineTo(x2 - s * math.cos(a + 0.4), y2 - s * math.sin(a + 0.4))
    p.close()
    c.drawPath(p, fill=1, stroke=0)


def shapes(c, w, h):
    half = w / 2 - 8
    label(c, half / 2, h - 12, "Kubernetes plus plugins", 9.5, "ink", "UI-B")
    label(c, w - half / 2, h - 12, "Celliary", 9.5, "ink", "UI-B")
    c.setStrokeColor(col("line"))
    c.setLineWidth(0.6)
    c.line(w / 2, 6, w / 2, h - 4)

    mw, mh = 150, 26
    mx, my = half / 2 - mw / 2, h - 52
    rbox(c, mx, my, mw, mh, "red_bg", "red")
    label(c, half / 2, my + 15, "Multi-cluster manager", 8, "red", "UI-B")
    label(c, half / 2, my + 5.5, "its own host cluster: a centre", 7, "red")

    cw_, gap = 70, 9
    total = 3 * cw_ + 2 * gap
    x0 = half / 2 - total / 2
    layers = ["Argo CD", "Velero", "Postgres operator", "Mesh, MetalLB", "cert-manager, DNS", "Prometheus, Loki"]
    for i, region in enumerate(["Region A", "Region B", "Region C"]):
        x = x0 + i * (cw_ + gap)
        top = my - 34
        arrow(c, half / 2 + (i - 1) * 40, my, x + cw_ / 2, top + 11)
        label(c, x + cw_ / 2, top + 2.5, region, 7.2, "muted")
        lh = 11.5
        y = top - lh
        for name in layers:
            rbox(c, x, y, cw_, lh - 1.5, "honey_bg", "honey_mid", r=2, lw=0.6)
            label(c, x + cw_ / 2, y + 2.6, name, 6.2, "ink")
            y -= lh
        rbox(c, x, y - 4, cw_, lh + 2.5, "grey_bg", "grey", r=2, lw=0.6)
        label(c, x + cw_ / 2, y - 0.4, "API server + etcd", 6.4, "ink", "UI-B")
    label(c, half / 2, 8, "A quorum per region, about twenty projects per cluster", 7.2, "muted")

    ox = w / 2 + 8
    cx0 = ox + half / 2
    r = 25
    cells = [("Madrid", -78, -6), ("Paris", -30, 36), ("Berlin", 22, 6), ("Warsaw", 72, 40), ("Milan", 4, -44)]
    pts = {n: (cx0 + dx, h / 2 - 2 + dy) for n, dx, dy in cells}
    c.setStrokeColor(col("teal"))
    c.setLineWidth(1.3)
    c.setDash(3, 2)
    for a, b in [("Madrid", "Paris"), ("Paris", "Berlin"), ("Berlin", "Warsaw"), ("Paris", "Milan"),
                 ("Berlin", "Milan"), ("Madrid", "Milan")]:
        c.line(*pts[a], *pts[b])
    c.setDash()
    for n, (x, y) in pts.items():
        hexagon(c, x, y, r, "teal_bg", "teal", 1.2)
        label(c, x, y + 2, n, 7.6, "ink", "UI-B")
        label(c, x, y - 8, "journal", 6.4, "teal")
    label(c, cx0, 8, "Quorums stay inside a cell; cells share one signed journal", 7.2, "muted")


class Picture(Flowable):
    def __init__(self, h, fn):
        super().__init__()
        self.h = h
        self.fn = fn

    def wrap(self, aw, ah):
        return CW, self.h

    def draw(self):
        self.fn(self.canv, CW, self.h)


def table(rows):
    ncol = len(rows[0])
    widths = {2: [0.36, 0.64], 3: [0.2, 0.4, 0.4]}[ncol]
    data = []
    for i, r in enumerate(rows):
        data.append([Paragraph(inline(x), S["cellb" if i == 0 or (ncol == 3 and j == 0) else "cell"])
                     for j, x in enumerate(r)])
    t = Table(data, colWidths=[CW * f for f in widths], repeatRows=1)
    t.setStyle(TableStyle([
        ("VALIGN", (0, 0), (-1, -1), "TOP"), ("LINEBELOW", (0, 0), (-1, -1), 0.5, col("line")),
        ("LEFTPADDING", (0, 0), (-1, -1), 6), ("RIGHTPADDING", (0, 0), (-1, -1), 6),
        ("TOPPADDING", (0, 0), (-1, -1), 3), ("BOTTOMPADDING", (0, 0), (-1, -1), 4),
        ("BACKGROUND", (0, 0), (-1, 0), col("soft")), ("LINEBELOW", (0, 0), (-1, 0), 1, col("ink")),
    ]))
    return t


def lead_box(text):
    t = Table([[Paragraph(inline(text), S["lead"])]], colWidths=[CW])
    t.setStyle(TableStyle([("BACKGROUND", (0, 0), (-1, -1), col("honey_bg")),
                           ("LINEBEFORE", (0, 0), (0, -1), 3, col("honey")),
                           ("LEFTPADDING", (0, 0), (-1, -1), 13), ("RIGHTPADDING", (0, 0), (-1, -1), 13),
                           ("TOPPADDING", (0, 0), (-1, -1), 10), ("BOTTOMPADDING", (0, 0), (-1, -1), 10)]))
    return t


def blocks(md):
    lines = md.split("\n")
    i = 0
    while i < len(lines):
        line = lines[i]
        if not line.strip():
            i += 1
            continue
        if line.startswith("# "):
            yield "title", line[2:]
            i += 1
        elif line.startswith("## "):
            yield "h2", line[3:]
            i += 1
        elif line.startswith("|"):
            rows = []
            while i < len(lines) and lines[i].startswith("|"):
                cells = [x.strip() for x in lines[i].strip().strip("|").split("|")]
                if not all(re.fullmatch(r"-+", x) for x in cells):
                    rows.append(cells)
                i += 1
            yield "table", rows
        elif line.startswith("- "):
            items = []
            while i < len(lines) and lines[i].startswith("- "):
                items.append(lines[i][2:])
                i += 1
            yield "list", items
        else:
            para = []
            while i < len(lines) and lines[i].strip() and not lines[i].startswith(("#", "|", "- ")):
                para.append(lines[i].strip())
                i += 1
            yield "para", " ".join(para)


def story():
    out = []
    section = ""
    first_para = True
    heading = None
    for kind, value in blocks(SRC.read_text(encoding="utf-8")):
        if kind == "title":
            out.append(Spacer(1, 6 * mm))
            out.append(Paragraph(inline(value), S["title"]))
        elif kind == "h2":
            section = value
            out.append(CondPageBreak(30 * mm))
            heading = Paragraph(inline(value), S["h2"])
            out.append(heading)
        elif kind == "para":
            if first_para:
                out.append(Paragraph(inline(value), S["sub"]))
                first_para = False
            elif value.startswith("**In short.**"):
                out.append(lead_box(value))
                out.append(Spacer(1, 6))
                out.append(KeepTogether([Picture(200, shapes), Paragraph(
                    "Left: a planet of Kubernetes clusters needs a manager above them, and every cluster carries its own "
                    "control plane and add-ons. Right: Celliary cells replicate one journal and need nothing above "
                    "them.", S["caption"])]))
            else:
                out.append(Paragraph(inline(value), S["src" if section == "Sources" else "body"]))
        elif kind == "list":
            style = "src" if section == "Sources" else "bullet"
            for item in value:
                if style == "src":
                    out.append(Paragraph(inline(item), S["src"]))
                else:
                    out.append(Paragraph(inline(item), S["bullet"], bulletText="\u2022"))
        elif kind == "table":
            if out and out[-1] is heading:
                out[-1] = KeepTogether([heading, Spacer(1, 2), table(value)])
            else:
                out.append(Spacer(1, 2))
                out.append(table(value))
            out.append(Spacer(1, 8))
    return out


def footer(c, doc):
    c.saveState()
    c.setStrokeColor(col("line"))
    c.setLineWidth(0.5)
    c.line(M, 12 * mm, PAGE_W - M, 12 * mm)
    c.setFillColor(col("muted"))
    c.setFont("UI", 7.8)
    c.drawString(M, 8 * mm, "Celliary \u00b7 white paper \u00b7 version 1 \u00b7 2026-12-11")
    c.drawRightString(PAGE_W - M, 8 * mm, str(doc.page))
    c.restoreState()


doc = BaseDocTemplate(str(PDF), pagesize=A4, leftMargin=M, rightMargin=M, topMargin=16 * mm, bottomMargin=17 * mm,
                      title="Celliary: why we did not build on Kubernetes", author="Celliary",
                      subject="White paper")
frame = Frame(M, 17 * mm, CW, PAGE_H - 33 * mm, id="f", leftPadding=0, rightPadding=0, topPadding=0, bottomPadding=0)
doc.addPageTemplates([PageTemplate(id="p", frames=[frame], onPage=footer)])
doc.build(story())
print(PDF)
