#!/usr/bin/env python3
"""Render the packaged documentation as one self-contained HTML page.

The release archive carries the Chinese README and the update log, as the
Python distribution did, but as HTML files a browser can open without a
Markdown viewer. Packages must build on any runner, so this module implements
the subset of Markdown those two documents use -- headings, paragraphs,
fenced code, bullet and numbered lists, tables, block quotes, rules, links,
images, emphasis and inline code -- with the standard library only. Raw HTML
in the source is escaped rather than passed through, so the output stays one
closed document.

    python3 tools/markdown_html.py README.chs.md /tmp/README.html
"""

import html
import re
import sys
from pathlib import Path

# Compact GitHub-like sheet: readable at any width, no external fonts and no
# scripts, so the file works offline from an unpacked archive.
STYLE = """\
* { box-sizing: border-box; }
body {
    margin: 0 auto;
    padding: 24px 16px 48px;
    max-width: 980px;
    color: #24292f;
    background: #ffffff;
    font: 16px/1.6 -apple-system, "Segoe UI", "Noto Sans CJK SC",
        "Microsoft YaHei", Helvetica, Arial, sans-serif;
    word-wrap: break-word;
}
h1, h2, h3, h4, h5, h6 { margin: 24px 0 16px; line-height: 1.25; font-weight: 600; }
h1 { font-size: 2em; padding-bottom: .3em; border-bottom: 1px solid #d8dee4; }
h2 { font-size: 1.5em; padding-bottom: .3em; border-bottom: 1px solid #d8dee4; }
h3 { font-size: 1.25em; }
p { margin: 0 0 16px; }
ul, ol { margin: 0 0 16px; padding-left: 2em; }
li { margin: 4px 0; }
a { color: #0969da; text-decoration: none; }
a:hover { text-decoration: underline; }
code {
    padding: .2em .4em;
    font: 85%/1.45 ui-monospace, Consolas, "Liberation Mono", monospace;
    background: #f6f8fa;
    border-radius: 6px;
}
pre {
    margin: 0 0 16px;
    padding: 16px;
    overflow: auto;
    background: #f6f8fa;
    border-radius: 6px;
}
pre code { padding: 0; background: transparent; font-size: 85%; }
blockquote {
    margin: 0 0 16px;
    padding: 0 1em;
    color: #57606a;
    border-left: 4px solid #d0d7de;
}
table { margin: 0 0 16px; border-collapse: collapse; display: block; overflow: auto; }
th, td { padding: 6px 13px; border: 1px solid #d0d7de; }
th { background: #f6f8fa; font-weight: 600; }
hr { height: 1px; margin: 24px 0; border: 0; background: #d8dee4; }
img { max-width: 100%; }
"""

_HEADING = re.compile(r"^(#+)\s+(.*?)(?:\s+#+)?$")
_FENCE = re.compile(r"^(\s*)(`{3,}|~{3,})(.*)$")
_RULE = re.compile(r"^\s*(\*{3,}|-{3,}|_{3,})\s*$")
_BULLET = re.compile(r"^\s*[-*+]\s+(.*)$")
_ORDERED = re.compile(r"^\s*\d+[.)]\s+(.*)$")
_TABLE_SEPARATOR = re.compile(r"^\s*\|?\s*:?-{1,}:?\s*(\|\s*:?-{1,}:?\s*)*\|?\s*$")
_BARE_AMPERSAND = re.compile(r"&(?![a-zA-Z#][a-zA-Z0-9]*;)")


def _escape(text):
    """Escape a text run, keeping character entities already in the source."""
    text = _BARE_AMPERSAND.sub("&amp;", text)
    return text.replace("<", "&lt;").replace(">", "&gt;")


def _inline(text):
    """Format one text run: code spans first, then links, emphasis."""
    spans = []

    def take_code(match):
        spans.append("<code>" + _escape(html.unescape(match.group(1))) + "</code>")
        return "\x00%d\x00" % (len(spans) - 1)

    text = _escape(text)
    text = re.sub(r"`([^`\n]+)`", take_code, text)

    def take_image(match):
        alt = match.group(1)
        target = match.group(2)
        return '<img src="%s" alt="%s">' % (target, alt)

    def take_link(match):
        return '<a href="%s">%s</a>' % (match.group(2), match.group(1))

    text = re.sub(r"!\[([^\]]*)\]\(([^)\s]+)\)", take_image, text)
    text = re.sub(r"\[([^\]]+)\]\(([^)\s]+)\)", take_link, text)
    text = re.sub(r"\*\*([^*\n]+)\*\*", lambda m: "<strong>%s</strong>" % m.group(1), text)
    text = re.sub(r"\*([^*\n]+)\*", lambda m: "<em>%s</em>" % m.group(1), text)
    text = re.sub(r"__([^_\n]+)__", lambda m: "<strong>%s</strong>" % m.group(1), text)
    return re.sub(r"\x00(\d+)\x00", lambda m: spans[int(m.group(1))], text)


def _table_cells(line):
    line = line.strip()
    if line.startswith("|"):
        line = line[1:]
    if line.endswith("|"):
        line = line[:-1]
    return [cell.strip() for cell in re.split(r"\|", line)]


def _blocks(lines):
    """Yield ("kind", payload) blocks from the document lines."""
    index = 0
    total = len(lines)
    while index < total:
        line = lines[index]
        if not line.strip():
            index += 1
            continue
        fence = _FENCE.match(line)
        if fence:
            marker = fence.group(2)[0] * 3
            language = fence.group(3).strip().split()[0] if fence.group(3).strip() else ""
            index += 1
            body = []
            while index < total and not lines[index].lstrip().startswith(marker):
                body.append(lines[index])
                index += 1
            index += 1
            yield ("code", (language, "\n".join(body)))
            continue
        heading = _HEADING.match(line)
        if heading:
            yield ("heading", (len(heading.group(1)), heading.group(2)))
            index += 1
            continue
        if _RULE.match(line):
            yield ("rule", None)
            index += 1
            continue
        if line.lstrip().startswith("|") and index + 1 < total and _TABLE_SEPARATOR.match(
            lines[index + 1]
        ):
            header = _table_cells(line)
            index += 2
            rows = []
            while index < total and lines[index].lstrip().startswith("|"):
                rows.append(_table_cells(lines[index]))
                index += 1
            yield ("table", (header, rows))
            continue
        if _BULLET.match(line):
            items = []
            while index < total and _BULLET.match(lines[index]):
                items.append(_BULLET.match(lines[index]).group(1))
                index += 1
            yield ("bullets", items)
            continue
        if _ORDERED.match(line):
            items = []
            while index < total and _ORDERED.match(lines[index]):
                items.append(_ORDERED.match(lines[index]).group(1))
                index += 1
            yield ("numbers", items)
            continue
        if line.lstrip().startswith(">"):
            quoted = []
            while index < total and lines[index].lstrip().startswith(">"):
                quoted.append(re.sub(r"^\s*>\s?", "", lines[index]))
                index += 1
            yield ("quote", quoted)
            continue
        paragraph = []
        while index < total and lines[index].strip():
            candidate = lines[index]
            if paragraph and (
                _HEADING.match(candidate)
                or _FENCE.match(candidate)
                or _RULE.match(candidate)
                or _BULLET.match(candidate)
                or _ORDERED.match(candidate)
                or candidate.lstrip().startswith(">")
                or candidate.lstrip().startswith("|")
            ):
                break
            paragraph.append(candidate)
            index += 1
        yield ("paragraph", paragraph)


def _render_block(kind, payload):
    if kind == "heading":
        level, text = payload
        return "<h%d>%s</h%d>" % (level, _inline(text), level)
    if kind == "code":
        language, body = payload
        attribute = ' class="language-%s"' % html.escape(language) if language else ""
        return "<pre><code%s>%s</code></pre>" % (attribute, html.escape(body))
    if kind == "rule":
        return "<hr>"
    if kind == "bullets":
        return "<ul>\n%s\n</ul>" % "\n".join("<li>%s</li>" % _inline(item) for item in payload)
    if kind == "numbers":
        return "<ol>\n%s\n</ol>" % "\n".join("<li>%s</li>" % _inline(item) for item in payload)
    if kind == "quote":
        return "<blockquote>\n%s\n</blockquote>" % "\n".join(
            "<p>%s</p>" % _inline(line) for line in payload
        )
    if kind == "table":
        header, rows = payload
        head = "<tr>%s</tr>" % "".join("<th>%s</th>" % _inline(c) for c in header)
        body = "\n".join(
            "<tr>%s</tr>" % "".join("<td>%s</td>" % _inline(c) for c in row) for row in rows
        )
        return "<table>\n<thead>%s</thead>\n<tbody>\n%s\n</tbody>\n</table>" % (head, body)
    return "<p>%s</p>" % _inline(" ".join(line.strip() for line in payload).strip())


def render(markdown, title):
    """Return a complete HTML document for `markdown`."""
    text = markdown.replace("\r\n", "\n").replace("\r", "\n")
    if text.startswith("\ufeff"):
        text = text[1:]
    body = "\n".join(
        _render_block(kind, payload) for kind, payload in _blocks(text.split("\n"))
    )
    return (
        "<!DOCTYPE html>\n"
        '<html lang="zh-CN">\n<head>\n<meta charset="utf-8">\n'
        '<meta name="viewport" content="width=device-width, initial-scale=1">\n'
        "<title>%s</title>\n<style>\n%s</style>\n</head>\n<body>\n<div class=\"markdown-body\">\n"
        "%s\n</div>\n</body>\n</html>\n" % (html.escape(title), STYLE, body)
    )


def render_file(source, title=None):
    """Return the rendered document for the Markdown file at `source`."""
    source = Path(source)
    text = source.read_text(encoding="utf-8-sig")
    return render(text, title or source.stem)


def main(argv=None):
    arguments = list(sys.argv[1:] if argv is None else argv)
    if not 2 <= len(arguments) <= 3:
        print("usage: markdown_html.py SOURCE.md [OUTPUT.html] [TITLE]", file=sys.stderr)
        return 2
    source = Path(arguments[0])
    document = render_file(source, arguments[2] if len(arguments) > 2 else None)
    if len(arguments) == 1:
        sys.stdout.write(document)
        return 0
    Path(arguments[1]).write_text(document, encoding="utf-8")
    return 0


if __name__ == "__main__":
    sys.exit(main())
