"""Tests of scripts/doc_facts_check.py: the real documents pass; each kind of drift, made on a copy, fails.

Run: python3 -m unittest discover -s scripts -p 'doc_facts_check_test.py'
"""
import glob
import json
import os
import re
import shutil
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import doc_facts_check  # noqa: E402

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), ".."))
# The version on main, read like the check reads it, so a release cut does not break these tests.
with open(os.path.join(ROOT, "packages/sdk-node/package.json"), encoding="utf-8") as _f:
    VERSION = json.load(_f)["version"]
BUMPED = re.sub(r"\d+$", lambda m: str(int(m.group(0)) + 1), VERSION)


class DocFactsCheck(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="doc-facts-")
        for pattern in doc_facts_check.INPUTS:
            for src in glob.glob(os.path.join(ROOT, pattern)):
                dst = os.path.join(self.tmp, os.path.relpath(src, ROOT))
                os.makedirs(os.path.dirname(dst), exist_ok=True)
                shutil.copy(src, dst)

    def tearDown(self):
        shutil.rmtree(self.tmp)

    def edit(self, rel, old, new, count=1):
        path = os.path.join(self.tmp, rel)
        text = doc_facts_check.slurp(path)
        self.assertIn(old, text, f"{rel} no longer contains {old!r}: update the test")
        with open(path, "w", encoding="utf-8") as f:
            f.write(text.replace(old, new, count))

    def errors(self):
        return doc_facts_check.check(self.tmp)

    def assertDrift(self, needle):
        errors = self.errors()
        self.assertTrue(any(needle in e for e in errors), f"expected an error containing {needle!r}, got {errors}")

    def test_the_repository_documents_agree_with_the_code(self):
        self.assertEqual(doc_facts_check.check(ROOT), [])

    def test_the_copy_agrees_too(self):
        self.assertEqual(self.errors(), [])

    def test_a_package_version_bump_without_the_document(self):
        self.edit("packages/sdk-node/package.json", f'"version": "{VERSION}"', f'"version": "{BUMPED}"')
        self.assertDrift(f"@getargus/node on main is {BUMPED}")
        self.assertDrift(f"README.md: says `main` is {VERSION}, but @getargus/node {BUMPED}")

    def test_an_sdk_version_constant_left_behind(self):
        self.edit("packages/sdk-node/src/index.ts", f"SDK_VERSION = '{VERSION}'", "SDK_VERSION = '0.0.1'")
        self.assertDrift(f"packages/sdk-node/src/index.ts: reports SDK version 0.0.1, @getargus/node is {VERSION}")

    def test_a_wrong_tool_count_in_the_readme(self):
        text = doc_facts_check.slurp(os.path.join(self.tmp, "README.md"))
        word = re.search(r"(\S+) read-only tools:", text).group(1)
        self.edit("README.md", f"{word} read-only tools:", "Twenty-four read-only tools:")
        self.assertDrift("says Twenty-four MCP tools")

    def test_a_tool_missing_from_the_readme_list(self):
        self.edit("README.md", "`get_trace`,", "")
        self.assertDrift("missing ['get_trace']")

    def test_a_new_mcp_tool_without_the_documents(self):
        self.edit(
            "crates/mcp/src/lib.rs",
            "    #[tool(",
            '    #[tool(description = "new")]\n    async fn get_something_new(&self) {}\n    #[tool(',
        )
        self.assertDrift("mcp_tools is 28 in the code")

    def test_a_stale_prompt_version_in_the_document(self):
        self.edit("docs/VERIFICATION.md", "| Triage `PROMPT_VERSION` | 8 |", "| Triage `PROMPT_VERSION` | 6 |")
        self.assertDrift("prompt_version is 8 in the code, the document says 6")

    def test_a_migration_that_is_not_embedded(self):
        # A number no real migration will take: the test must not depend on how many exist today.
        with open(os.path.join(self.tmp, "crates/storage-postgres/migrations/9999_new.sql"), "w") as f:
            f.write("SELECT 1;\n")
        self.assertDrift("misses ['9999_new.sql']")
        self.assertDrift("highest_migration is 9999 in the code")

    def test_a_compat_row_that_differs_from_its_data_or_fixture(self):
        self.edit("fixtures/wire-compat/compat.json", '"fixture": "node-0.3.0.json"', '"fixture": "node-0.5.0.json"')
        self.assertDrift("node-0.5.0.json was recorded from @getargus/node 0.5.0, the row says @getargus/node 0.3.0")

    def test_a_compat_table_edited_by_hand(self):
        self.edit("docs/VERIFICATION.md", "| `@getargus/browser` | 0.3.0 | main | Expected, unverified |", "| `@getargus/browser` | 0.3.0 | main | Supported |")
        self.assertDrift("the protocol compatibility table differs")

    def test_toolchains_that_disagree(self):
        self.edit(".github/workflows/ci.yml", "toolchain: 1.99.1", "toolchain: 1.98.0")
        self.assertDrift("Rust toolchain 1.98.0")

    def test_an_example_pin_moves(self):
        self.edit("examples/next-trpc/package.json", '"next": "15.5.29"', '"next": "16.0.1"')
        self.assertDrift("next is 16.0.1 in the code")

    def test_a_cited_test_that_was_renamed(self):
        self.edit(
            "crates/e2e/tests/product.rs",
            "fn tenant_isolation_holds_at_api_and_database_level",
            "fn tenant_isolation_holds",
        )
        self.assertDrift("tenant_isolation_holds_at_api_and_database_level")

    def test_a_missing_package_row(self):
        # The npm column changes with every publish: take the row as the document has it.
        text = doc_facts_check.slurp(os.path.join(self.tmp, "docs/VERIFICATION.md"))
        row = re.search(rf"^\| `@getargus/expo` \| {re.escape(VERSION)} \| [^|\n]+ \|\n", text, re.M)
        self.assertIsNotNone(row, "docs/VERIFICATION.md has no @getargus/expo row at the version on main: update the test")
        self.edit("docs/VERIFICATION.md", row.group(0), "")
        self.assertDrift("@getargus/expo is missing")

    def test_a_matrix_row_edited_only_in_the_document(self):
        self.edit("docs/VERIFICATION.md", "| BullMQ | 6.7.5 | Supported |", "| BullMQ | 6.8.0 | Supported |")
        self.assertDrift("the support matrix differs from packages/build-tools/src/setup/support-matrix.json")

    def test_a_matrix_row_edited_only_in_the_data(self):
        self.edit(doc_facts_check.MATRIX_JSON, '"status": "Unsupported"', '"status": "Supported"')
        self.assertDrift("the support matrix differs")

    def test_a_matrix_row_with_an_unknown_class(self):
        self.edit(doc_facts_check.MATRIX_JSON, '"class": "unsupported"', '"class": "maybe"')
        self.assertDrift("has class 'maybe'")

    def test_number_words(self):
        self.assertEqual(doc_facts_check.word_to_int("Twenty-one"), 21)
        self.assertEqual(doc_facts_check.word_to_int("eleven"), 11)
        self.assertEqual(doc_facts_check.word_to_int("30"), 30)


if __name__ == "__main__":
    unittest.main()
