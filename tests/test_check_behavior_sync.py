#!/usr/bin/env python3
"""Tests for tests/check_behavior_sync.py (standard library only).

Each test builds a throwaway directory that is not a git repository, with
`src/a.rs` and a manifest, and runs the script as a subprocess with `--root`.
"""

import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parent / "check_behavior_sync.py"

TWO_FNS = """\
fn first(a: u32) -> u32 {
    a + 1
}

fn second(a: u32) -> u32 {
    a * 2
}
"""

THREE_FNS = """\
fn first() -> u32 {
    1
}

fn middle() -> u32 {
    2
}

fn last() -> u32 {
    3
}
"""

TRICKY = r'''fn tricky<'a>(a: &'a str) -> String {
    let s = trf!("{} {{x}}", a);
    let c = '}';
    let d = '{';
    let r = r#"}"#;
    let q = "\"}";
    let tail = 1;
}

fn after() -> u32 {
    10
}
'''

ATTRIBUTED = """\
#[test]
fn checks_it() {
    assert!(true);
}
"""

REPEATED = """\
struct A;

impl A {
    fn key(&self) -> u8 {
        1
    }
}

struct B;

impl B {
    fn key(&self) -> u8 {
        2
    }
}
"""


TABLE = """\
const T: [Foo; 2] = [Foo { a: 1 }, Foo { a: 2 }];

fn after() -> u32 {
    7
}
"""


CONST_IF = """\
const X: u8 = if cfg!(unix) { 1 } else { 2 };

fn after() -> u32 {
    7
}
"""

STATIC_BLOCK = """\
static Y: u32 = {
    let a = 1;
    a + 1
};
"""


class SyncCheckTest(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        self.root = Path(self._tmp.name)
        (self.root / "src").mkdir()
        self.manifest = self.root / "crates" / "ictl-behavior" / "ios-sources.json"
        self.manifest.parent.mkdir(parents=True)
        self.manifest.write_text('{"items": []}\n')

    # -- helpers ---------------------------------------------------------

    def write_src(self, text):
        (self.root / "src" / "a.rs").write_text(text)

    def edit_src(self, old, new):
        path = self.root / "src" / "a.rs"
        text = path.read_text()
        self.assertIn(old, text)
        path.write_text(text.replace(old, new, 1))

    def run_script(self, *args, github=False):
        env = {k: v for k, v in os.environ.items() if k != "GITHUB_ACTIONS"}
        if github:
            env["GITHUB_ACTIONS"] = "true"
        return subprocess.run(
            [sys.executable, str(SCRIPT), "--root", str(self.root), *args],
            capture_output=True,
            text=True,
            env=env,
        )

    def add(self, item, copy="x.rs"):
        proc = self.run_script("--add", "src/a.rs", item, copy)
        self.assertEqual(proc.returncode, 0, proc.stderr)

    def reports(self, proc):
        return [
            line
            for line in proc.stdout.splitlines()
            if line.startswith(("CHANGED", "MISSING"))
        ]

    # -- tests -----------------------------------------------------------

    def test_unchanged_source_reports_nothing(self):
        self.write_src(TWO_FNS)
        self.add("fn first")
        self.add("fn second")
        proc = self.run_script()
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(self.reports(proc), [])
        self.assertNotIn("xem:", proc.stdout)

    def test_a_change_in_a_copied_fn_is_reported(self):
        self.write_src(TWO_FNS)
        self.add("fn first")
        self.add("fn second")
        self.edit_src("a + 1", "a + 2")
        proc = self.run_script()
        self.assertEqual(proc.returncode, 0)
        self.assertEqual(
            self.reports(proc), ["CHANGED src/a.rs fn first (copy: x.rs)"]
        )
        self.assertIn("xem: git log --oneline -- src/a.rs", proc.stdout)
        strict = self.run_script("--strict")
        self.assertEqual(strict.returncode, 1)

    def test_a_change_in_another_item_of_the_same_file_is_silent(self):
        self.write_src(THREE_FNS)
        self.add("fn first")
        self.add("fn last")
        self.edit_src("    2\n", "    22\n")
        proc = self.run_script("--strict")
        self.assertEqual(proc.returncode, 0)
        self.assertEqual(self.reports(proc), [])

    def test_a_renamed_item_is_reported_missing(self):
        self.write_src(TWO_FNS)
        self.add("fn first")
        self.add("fn second")
        self.edit_src("fn first(", "fn first_v2(")
        proc = self.run_script("--strict")
        self.assertEqual(proc.returncode, 1)
        self.assertEqual(
            self.reports(proc), ["MISSING src/a.rs fn first (copy: x.rs)"]
        )
        (self.root / "src" / "a.rs").unlink()
        proc = self.run_script()
        self.assertEqual(proc.returncode, 0)
        self.assertEqual(
            self.reports(proc),
            [
                "MISSING src/a.rs fn first (copy: x.rs)",
                "MISSING src/a.rs fn second (copy: x.rs)",
            ],
        )

    def test_braces_in_strings_and_chars_do_not_cut_the_body(self):
        self.write_src(TRICKY)
        self.add("fn tricky")
        self.add("fn after")
        self.edit_src("let tail = 1;", "let tail = 2;")
        proc = self.run_script()
        self.assertEqual(
            self.reports(proc), ["CHANGED src/a.rs fn tricky (copy: x.rs)"]
        )
        # The item right after it must not be swallowed into the first one.
        self.run_script("--update")
        self.edit_src("    10\n", "    11\n")
        proc = self.run_script()
        self.assertEqual(
            self.reports(proc), ["CHANGED src/a.rs fn after (copy: x.rs)"]
        )

    def test_the_attribute_above_an_item_is_part_of_it(self):
        self.write_src(ATTRIBUTED)
        self.add("fn checks_it")
        self.edit_src("#[test]", "#[ignore]")
        proc = self.run_script()
        self.assertEqual(
            self.reports(proc), ["CHANGED src/a.rs fn checks_it (copy: x.rs)"]
        )

    def test_nth_selects_a_repeated_name(self):
        self.write_src(REPEATED)
        self.add("fn key#1")
        self.edit_src("        1\n", "        5\n")
        proc = self.run_script()
        self.assertEqual(self.reports(proc), [])
        self.edit_src("        2\n", "        6\n")
        proc = self.run_script()
        self.assertEqual(
            self.reports(proc), ["CHANGED src/a.rs fn key#1 (copy: x.rs)"]
        )

    def test_a_table_const_is_read_whole(self):
        self.write_src(TABLE)
        self.add("const T")
        self.edit_src("a: 2", "a: 3")
        proc = self.run_script()
        self.assertEqual(self.reports(proc), ["CHANGED src/a.rs const T (copy: x.rs)"])
        self.run_script("--update")
        self.add("fn after")
        self.edit_src("    7\n", "    8\n")
        proc = self.run_script()
        self.assertEqual(self.reports(proc), ["CHANGED src/a.rs fn after (copy: x.rs)"])

    def test_a_const_ends_at_its_semicolon_not_at_a_brace(self):
        self.write_src(CONST_IF)
        self.add("const X")
        # a change in the `else` branch is inside the const, past the first `}`
        self.edit_src("else { 2 }", "else { 3 }")
        proc = self.run_script()
        self.assertEqual(self.reports(proc), ["CHANGED src/a.rs const X (copy: x.rs)"])
        self.run_script("--update")
        # the next item is not swallowed into it
        self.add("fn after")
        self.edit_src("    7\n", "    8\n")
        proc = self.run_script()
        self.assertEqual(self.reports(proc), ["CHANGED src/a.rs fn after (copy: x.rs)"])

    def test_a_static_block_is_read_to_its_semicolon(self):
        self.write_src(STATIC_BLOCK)
        self.add("static Y")
        self.edit_src("a + 1", "a + 2")
        proc = self.run_script()
        self.assertEqual(self.reports(proc), ["CHANGED src/a.rs static Y (copy: x.rs)"])

    def test_add_refuses_an_alias_of_an_added_item(self):
        self.write_src(REPEATED)
        self.add("fn key")
        saved = self.manifest.read_text()
        proc = self.run_script("--add", "src/a.rs", "fn key#0", "y.rs")
        self.assertEqual(proc.returncode, 1)
        self.assertEqual(self.manifest.read_text(), saved)
        self.add("fn key#1")

    def test_update_rewrites_hashes(self):
        self.write_src(TWO_FNS)
        self.add("fn first")
        self.edit_src("a + 1", "a + 2")
        self.assertEqual(len(self.reports(self.run_script())), 1)
        proc = self.run_script("--update")
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("UPDATED src/a.rs fn first (copy: x.rs)", proc.stdout)
        self.assertIn("  matched line 1: fn first(a: u32) -> u32 {", proc.stdout)
        proc = self.run_script("--strict")
        self.assertEqual(proc.returncode, 0)
        self.assertEqual(self.reports(proc), [])

    def test_update_keeps_a_missing_item_and_exits_1(self):
        self.write_src(TWO_FNS)
        self.add("fn first")
        self.add("fn second")
        before = json.loads(self.manifest.read_text())
        self.edit_src("fn first(", "fn first_v2(")
        self.edit_src("a * 2", "a * 3")
        proc = self.run_script("--update")
        self.assertEqual(proc.returncode, 1)
        self.assertIn("MISSING src/a.rs fn first", proc.stdout)
        after = {i["item"]: i["sha256"] for i in json.loads(self.manifest.read_text())["items"]}
        old = {i["item"]: i["sha256"] for i in before["items"]}
        self.assertEqual(after["fn first"], old["fn first"])
        self.assertNotEqual(after["fn second"], old["fn second"])

    def test_add_refuses_an_unknown_or_duplicate_item(self):
        self.write_src(TWO_FNS)
        self.add("fn first")
        saved = self.manifest.read_text()
        proc = self.run_script("--add", "src/a.rs", "fn nope", "x.rs")
        self.assertEqual(proc.returncode, 1)
        self.assertEqual(self.manifest.read_text(), saved)
        proc = self.run_script("--add", "src/a.rs", "fn first", "y.rs")
        self.assertEqual(proc.returncode, 1)
        self.assertEqual(self.manifest.read_text(), saved)

    def test_manifest_is_written_sorted_and_indented(self):
        self.write_src(TWO_FNS)
        self.add("fn second")
        self.add("fn first")
        text = self.manifest.read_text()
        self.assertTrue(text.endswith("}\n"))
        data = json.loads(text)
        self.assertEqual([i["item"] for i in data["items"]], ["fn first", "fn second"])
        self.assertEqual(text, json.dumps(data, indent=2, ensure_ascii=False) + "\n")
        self.assertEqual(len(data["items"][0]["sha256"]), 64)

    def test_github_actions_warning_lines(self):
        self.write_src(TWO_FNS)
        self.add("fn first")
        self.edit_src("a + 1", "a + 2")
        proc = self.run_script(github=True)
        warnings = [l for l in proc.stdout.splitlines() if l.startswith("::warning")]
        self.assertEqual(len(warnings), 1)
        self.assertTrue(warnings[0].startswith("::warning file=src/a.rs::"))
        self.assertIn("CHANGED src/a.rs fn first", warnings[0])
        plain = self.run_script()
        self.assertNotIn("::warning", plain.stdout)

    def test_a_bad_manifest_exits_2(self):
        self.manifest.write_text("not json")
        self.assertEqual(self.run_script().returncode, 2)
        self.manifest.write_text('{"items": [{"source": 1}]}')
        self.assertEqual(self.run_script().returncode, 2)
        self.manifest.write_text('{"things": []}')
        self.assertEqual(self.run_script().returncode, 2)
        self.manifest.unlink()
        self.assertEqual(self.run_script().returncode, 2)


if __name__ == "__main__":
    unittest.main()
