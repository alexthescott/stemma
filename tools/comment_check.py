#!/usr/bin/env python3
"""Mechanical half of /comment-audit. Read-only.

    comment_check.py                 fail on a TODO/FIXME/XXX/HACK with no issue link, or a doc
                                     pointer whose file or heading does not exist
    comment_check.py --diff [BASE] [PATH...]
                                     fail if the working tree changed anything but comments
                                     (and whitespace, so a rustfmt reflow passes) against BASE
                                     (default: HEAD), optionally only under PATHs

A marker counts as linked when the same line carries `#123`, `owner/repo#123`, an http(s) URL or
a repo doc path (`docs/....md`), e.g. `// TODO(#42): ...`. A doc path keeps Rust files clear of the
URL literals tests/it/hygiene.rs pins.

A doc pointer is `docs/<file>.md`, optionally followed by `, "<Heading>"` (a heading of that file,
matched from its start, any case) or `§N` (a numbered heading, as in docs/spec.md).

>>> docs = {"docs/sync.md": ["Sync", "A pull", "Labels and notes"], "docs/spec.md": ["8. Paths"]}
>>> dead_pointers('// why: docs/sync.md, "labels and notes"', docs.get)
[]
>>> dead_pointers("//! Rules: docs/spec.md §8.", docs.get)
[]
>>> dead_pointers('// why: docs/sync.md, "A push"', docs.get)
['docs/sync.md has no heading "A push"']
>>> dead_pointers("// docs/spec.md §9", docs.get)
['docs/spec.md has no section 9']
>>> dead_pointers("// why: docs/gone.md", docs.get)
['docs/gone.md does not exist']
>>> unlinked("    // TODO: tidy this")
True
>>> unlinked("    // TODO(#42): tidy this")
False
>>> unlinked("# FIXME see https://github.com/o/r/issues/7")
False
>>> unlinked("// TODO: wire it up (status atop `docs/sync-model.md`)")
False
>>> unlinked("let todo_list = 1;")
False
>>> tokens(["TooNew {", "    found: usize,", "    n: u8,", "},"]) == tokens(["TooNew { found: usize, n: u8 },"])
True
>>> tokens(["f(a, b)"]) == tokens(["f(b, a)"])
False
>>> code_part("let x = 1; // why", "rs")
'let x = 1;'
>>> code_part('let u = "http://a"; // note', "rs")
'let u = "http://a";'
>>> code_part("    /// doc", "rs")
''
>>> code_part("    # note", "py")
''
>>> code_part("#[derive(Debug)]", "rs")
'#[derive(Debug)]'
>>> code_part("  * continued block comment", "ts")
''
"""
import re
import subprocess
import sys

SOURCES = ("src", "tools", "tests")
EXTS = {"rs", "ts", "mjs", "js", "py", "sh"}
GENERATED = ("src/web/assets/",)  # compiled from src/web/ts; audit the .ts instead
SELF = "tools/comment_check.py"

MARKER = re.compile(r"\b(TODO|FIXME|XXX|HACK)\b")
LINK = re.compile(r"(?:[\w.-]+/[\w.-]+)?#\d+|https?://|\bdocs/[\w/.-]+\.md\b")


def unlinked(line):
    return bool(MARKER.search(line)) and not LINK.search(line)


POINTER = re.compile(r'\b(docs/[\w/.-]+\.md)`?(?:,\s*"([^"\n]+)"|\s*§\s*(\d+(?:\.\d+)?))?')


def dead_pointers(line, headings_of):
    """Problems with the doc pointers on `line`; `headings_of(path)` is None for a missing file."""
    bad = []
    for doc, heading, section in POINTER.findall(line):
        heads = headings_of(doc)
        if heads is None:
            bad.append(f"{doc} does not exist")
        elif heading and not any(h.lower().startswith(heading.lower()) for h in heads):
            bad.append(f'{doc} has no heading "{heading}"')
        elif section and not any(re.match(re.escape(section) + r"[.\s]", h + " ") for h in heads):
            bad.append(f"{doc} has no section {section}")
    return bad


_headings = {}


def headings_of(doc):
    if doc not in _headings:
        try:
            with open(doc, encoding="utf-8") as f:
                _headings[doc] = [l.lstrip("#").strip() for l in f if re.match(r"#{1,6} ", l)]
        except OSError:
            _headings[doc] = None
    return _headings[doc]


def ext(path):
    return path.rsplit(".", 1)[-1] if "." in path else ""


def code_part(line, kind):
    """The line with any comment removed (crude: tracks quotes, not raw strings or regexes)."""
    s = line.strip()
    hash_comments = kind in ("py", "sh")
    if s.startswith(("/*", "*/")) or (s.startswith("*") and not hash_comments):
        return ""
    quote = None
    i = 0
    while i < len(s):
        c = s[i]
        if quote:
            if c == "\\":
                i += 1
            elif c == quote:
                quote = None
        elif c in "\"'`":
            quote = c
        elif hash_comments and c == "#":
            return s[:i].rstrip()
        elif not hash_comments and s.startswith("//", i):
            return s[:i].rstrip()
        i += 1
    return s


def git(*args):
    return subprocess.run(["git", *args], capture_output=True, text=True, encoding="utf-8", check=True).stdout


def audited(path):
    return path.startswith(SOURCES) and ext(path) in EXTS and not path.startswith(GENERATED) and path != SELF


def check_markers():
    bad = []
    for path in filter(audited, git("ls-files").splitlines()):
        with open(path, encoding="utf-8", errors="replace") as f:
            for n, l in enumerate(f, 1):
                if unlinked(l):
                    bad.append(f"{path}:{n}: unlinked marker: {l.strip()}")
                comment = l.strip()[len(code_part(l, ext(path))):]
                bad += [f"{path}:{n}: {d}" for d in dead_pointers(comment, headings_of)]
    for b in bad:
        print(b)
    if bad:
        print(f"{len(bad)} problem(s): link each TODO/FIXME to an issue or doc (`TODO(#123): ...`) and point")
        print('only at docs that exist: `docs/<file>.md, "<Heading>"`, or a section number for the spec')
    return 1 if bad else 0


def check_index():
    """Every decision record is listed in docs/README.md, the one place agents start from."""
    import glob, os
    with open("docs/README.md", encoding="utf-8") as f:
        index = f.read()
    names = sorted(os.path.basename(p) for p in glob.glob("docs/decisions/*.md"))
    missing = [n for n in names if f"decisions/{n}" not in index]
    for n in missing:
        print(f"docs/decisions/{n}: not listed in docs/README.md")
    return 1 if missing else 0


def tokens(lines):
    """Code with whitespace and trailing commas gone, so a rustfmt reflow compares equal."""
    return re.sub(r",([}\])])", r"\1", re.sub(r"\s+", "", "".join(lines)))


def check_diff(base, paths=()):
    rc = 0
    for path in filter(audited, git("diff", "--name-only", base, "--", *paths).splitlines()):
        kind = ext(path)
        removed, added = [], []
        for l in git("diff", "-U0", base, "--", path).splitlines():
            if l.startswith(("---", "+++")):
                continue
            if l[:1] in "-+":
                code = code_part(l[1:], kind)
                if code:
                    (removed if l[0] == "-" else added).append(code)
        if tokens(removed) != tokens(added):
            rc = 1
            print(f"{path}: code changed, not only comments")
            for a, b in zip(removed + [""] * len(added), added + [""] * len(removed)):
                if a != b:
                    print(f"  - {a}\n  + {b}")
                    break
    if rc == 0:
        print(f"only comments changed against {base}")
    return rc


if __name__ == "__main__":
    if sys.argv[1:2] == ["--diff"]:
        sys.exit(check_diff(sys.argv[2] if len(sys.argv) > 2 else "HEAD", sys.argv[3:]))
    sys.exit(check_markers() | check_index())
