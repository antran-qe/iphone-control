#!/usr/bin/env python3
"""Reports when an iOS original copied into `ictl-behavior` has changed upstream.

`crates/ictl-behavior/ios-sources.json` lists every copied item with the SHA-256 of
its ORIGINAL text (a fn, struct, impl, ... in a file under `crates/ictl-daemon`).
This script re-extracts each original and compares the hash, so a later upstream
change shows up as `CHANGED`, and a rename or removal as `MISSING`.

    python3 tests/check_behavior_sync.py [--root DIR] [--manifest PATH]
        [--strict] [--update] [--add SOURCE ITEM COPY]

ITEM is "<kind> <name>" with an optional "#<n>" to pick the n-th (from 0)
occurrence when the name repeats in the file, e.g. "fn key#1".

Exit codes: 0 ok, 1 reports under --strict / failed --add / MISSING under
--update, 2 unreadable or malformed manifest. Standard library only.
"""

import argparse
import hashlib
import json
import os
import re
import sys
from pathlib import Path

KINDS = ("fn", "struct", "enum", "const", "static", "type", "impl", "mod", "trait")
ITEM_RE = re.compile(r"^(%s)\s+(.+?)(?:#(\d+))?$" % "|".join(KINDS))
IDENT_CHARS = set("abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789_")
FIELDS = ("source", "item", "copy", "sha256")


def parse_item(item):
    """Return (kind, name, nth) or raise ValueError."""
    m = ITEM_RE.match(item.strip())
    if not m:
        raise ValueError("bad item %r (want '<kind> <name>[#<n>]')" % item)
    return m.group(1), m.group(2).strip(), int(m.group(3) or 0)


def header_regex(kind, name):
    name = re.escape(name)
    if kind == "impl":
        return re.compile(r"^\s*impl(<[^>]*>)?\s+(\S+\s+for\s+)?%s\b" % name)
    return re.compile(
        r"^\s*(pub(\([^)]*\))?\s+)?((const|async|unsafe)\s+)*%s\s+%s\b" % (kind, name)
    )


def find_end(text, pos, kind=None):
    """Index just past the end of the item whose scan starts at `pos`, or None.

    Ends at the `}` that returns the brace depth to 0 after one was opened (outside
    any paren or bracket), or at a `;` outside any brace, paren or bracket. The
    paren/bracket rule keeps `const T: [Foo; 2] = [Foo { a: 1 }, Foo { a: 2 }];` whole.
    A `const` or `static` ends only at that `;`, never at a `}`, so
    `const X: u8 = if a { 1 } else { 2 };` is read to its semicolon.
    """
    ends_at_brace = kind not in ("const", "static")
    n = len(text)
    depth = 0  # {}
    nest = 0  # () and [], so `[u8; 4]` in a signature is not an item end
    entered = False
    i = pos
    while i < n:
        c = text[i]
        two = text[i : i + 2]
        if two == "//":
            j = text.find("\n", i)
            i = n if j < 0 else j
            continue
        if two == "/*":
            level = 1
            i += 2
            while i < n and level:
                if text.startswith("/*", i):
                    level += 1
                    i += 2
                elif text.startswith("*/", i):
                    level -= 1
                    i += 2
                else:
                    i += 1
            continue
        prev_is_ident = i > 0 and text[i - 1] in IDENT_CHARS
        if c in "rb" and not prev_is_ident:
            j = i
            if text[j] == "b":
                j += 1
            if j < n and text[j] == "r":
                k = j + 1
                while k < n and text[k] == "#":
                    k += 1
                if k < n and text[k] == '"':
                    close = '"' + "#" * (k - j - 1)
                    e = text.find(close, k + 1)
                    if e < 0:
                        return None
                    i = e + len(close)
                    continue
            elif j > i and j < n and text[j] == '"':
                i = j  # b"..." is scanned as an ordinary string below
                continue
        if c == '"':
            i += 1
            while i < n and text[i] != '"':
                i += 2 if text[i] == "\\" else 1
            i += 1
            continue
        if c == "'":
            if i + 1 < n and text[i + 1] == "\\":
                e = text.find("'", i + 3)
                i = n if e < 0 else e + 1
            elif i + 2 < n and text[i + 2] == "'":
                i += 3
            else:
                i += 1  # a lifetime
            continue
        if c == "{":
            depth += 1
            entered = True
        elif c == "}":
            depth -= 1
            if ends_at_brace and entered and depth == 0 and nest <= 0:
                return i + 1
        elif c in "([":
            nest += 1
        elif c in ")]":
            nest -= 1
        elif c == ";" and depth == 0 and nest <= 0:
            return i + 1
        i += 1
    return None


def locate(text, item):
    """(1-based header line number, header line, original text) of `item`, or None."""
    kind, name, nth = parse_item(item)
    regex = header_regex(kind, name)
    lines = text.splitlines(keepends=True)
    offsets = []
    off = 0
    for line in lines:
        offsets.append(off)
        off += len(line)
    seen = 0
    for idx, line in enumerate(lines):
        if not regex.match(line.rstrip("\r\n")):
            continue
        if seen < nth:
            seen += 1
            continue
        start = idx
        while start > 0 and lines[start - 1].lstrip().startswith("#["):
            start -= 1
        end = find_end(text, offsets[idx], kind)
        if end is None:
            return None
        return idx + 1, line.rstrip("\r\n"), text[offsets[start] : end]
    return None


def extract(text, item):
    """The original text of `item` in `text`, or None when not found."""
    found = locate(text, item)
    return None if found is None else found[2]


def digest(piece):
    return hashlib.sha256(piece.encode("utf-8")).hexdigest()


def original_match(root, source, item):
    """(sha256, header line number, header line) of the original, or None when the
    file or the item is gone."""
    path = root / source
    try:
        text = path.read_bytes().decode("utf-8")
    except (OSError, UnicodeDecodeError):
        return None
    found = locate(text, item)
    return None if found is None else (digest(found[2]), found[0], found[1])


def original_hash(root, source, item):
    """SHA-256 of the original, or None when the file or the item is gone."""
    found = original_match(root, source, item)
    return None if found is None else found[0]


def load_manifest(path):
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
        items = data["items"]
        if not isinstance(items, list):
            raise ValueError("'items' is not a list")
        for it in items:
            if not isinstance(it, dict):
                raise ValueError("an entry of 'items' is not an object")
            for f in FIELDS:
                if not isinstance(it[f], str):
                    raise ValueError("field %r is not a string" % f)
            parse_item(it["item"])
    except (OSError, ValueError, KeyError, TypeError) as e:
        print("manifest %s unreadable or malformed: %r" % (path, e), file=sys.stderr)
        sys.exit(2)
    return data


def save_manifest(path, data):
    data["items"].sort(key=lambda it: (it["source"], it["item"]))
    path.write_text(json.dumps(data, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")


def report(line, source):
    print(line)
    if os.environ.get("GITHUB_ACTIONS") == "true":
        print("::warning file=%s::%s" % (source, line))


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--root", type=Path, default=Path(__file__).resolve().parent.parent)
    ap.add_argument("--manifest", type=Path)
    ap.add_argument("--strict", action="store_true", help="exit 1 when anything is reported")
    ap.add_argument("--update", action="store_true", help="rewrite the hashes of found items")
    ap.add_argument("--add", nargs=3, metavar=("SOURCE", "ITEM", "COPY"))
    args = ap.parse_args()

    root = args.root
    manifest_path = args.manifest or root / "crates" / "ictl-behavior" / "ios-sources.json"
    data = load_manifest(manifest_path)

    if args.add:
        source, item, copy = args.add
        try:
            parse_item(item)
        except ValueError as e:
            print("error: %s" % e, file=sys.stderr)
            return 1
        key = (source, parse_item(item))
        if any((it["source"], parse_item(it["item"])) == key for it in data["items"]):
            print("error: %s %s is already in the manifest" % (source, item), file=sys.stderr)
            return 1
        h = original_hash(root, source, item)
        if h is None:
            print("error: %s not found in %s" % (item, source), file=sys.stderr)
            return 1
        data["items"].append({"source": source, "item": item, "copy": copy, "sha256": h})
        save_manifest(manifest_path, data)
        print("ADDED %s %s (copy: %s)" % (source, item, copy))
        return 0

    reported = []  # sources, in order, one entry per report
    missing = 0
    for it in data["items"]:
        found = original_match(root, it["source"], it["item"])
        h = None if found is None else found[0]
        tail = "%s %s (copy: %s)" % (it["source"], it["item"], it["copy"])
        if h is None:
            missing += 1
            reported.append(it["source"])
            report("MISSING " + tail, it["source"])
        elif h != it["sha256"]:
            if args.update:
                it["sha256"] = h
                print("UPDATED " + tail)
                print("  matched line %d: %s" % (found[1], found[2].strip()))
            else:
                reported.append(it["source"])
                report("CHANGED " + tail, it["source"])

    if args.update:
        save_manifest(manifest_path, data)
        return 1 if missing else 0

    for source in dict.fromkeys(reported):
        print("xem: git log --oneline -- %s" % source)
    return 1 if (args.strict and reported) else 0


if __name__ == "__main__":
    sys.exit(main())
