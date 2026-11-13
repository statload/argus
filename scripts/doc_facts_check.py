#!/usr/bin/env python3
"""Fails when the documents state facts the code no longer has (docs/VERIFICATION.md, "Facts the drift check
enforces"): package versions on main, the pins the support matrix rests on, MCP / triage tool counts,
PROMPT_VERSION, the migration set, the Rust toolchain, and the end-to-end tests the README and
docs/VERIFICATION.md cite by name.

Usage: scripts/doc_facts_check.py [--root DIR] [--npm] [--print-matrix] [--print-compat]
  --npm           also compare the npm column of docs/VERIFICATION.md with `npm view` (network; not in CI)
  --print-matrix  print the support matrix table as docs/VERIFICATION.md must show it (from
                  packages/build-tools/src/setup/support-matrix.json, which `argus-build discover` also reads)
  --print-compat  print the SDK-server protocol compatibility table (from fixtures/wire-compat/compat.json, which
                  crates/e2e/tests/wire_compat.rs also reads)
"""
import glob
import json
import os
import re
import subprocess
import sys

# Every file the check reads, relative to the root (the test copies exactly these).
INPUTS = [
    "README.md",
    "docs/VERIFICATION.md",
    "packages/*/package.json",
    "packages/*/src/*.ts",
    "packages/build-tools/src/setup/support-matrix.json",
    "fixtures/wire-compat/*.json",
    "examples/next-trpc/package.json",
    "examples/rn-expo/package.json",
    "crates/mcp/src/lib.rs",
    "crates/server/src/triage/evidence.rs",
    "crates/server/src/triage/mod.rs",
    "crates/storage-postgres/src/migrate.rs",
    "crates/storage-postgres/migrations/*.sql",
    "crates/e2e/tests/*.rs",
    "rust-toolchain.toml",
    ".github/workflows/ci.yml",
    ".github/workflows/publish.yml",
    "deploy/Dockerfile",
    "deploy/compose.yaml",
]

NUMBER_WORDS = {
    w: i
    for i, w in enumerate(
        "zero one two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen sixteen "
        "seventeen eighteen nineteen twenty".split()
    )
}
for tens, base in (("twenty", 20), ("thirty", 30)):
    NUMBER_WORDS[tens] = base
    for w, i in list(NUMBER_WORDS.items()):
        if 1 <= i <= 9:
            NUMBER_WORDS[f"{tens}-{w}"] = base + i


def word_to_int(word):
    word = word.lower()
    if word.isdigit():
        return int(word)
    return NUMBER_WORDS.get(word)


def slurp(path):
    with open(path, encoding="utf-8") as f:
        return f.read()


def read(root, rel):
    return slurp(os.path.join(root, rel))


def package_json(root, rel):
    return json.loads(read(root, rel))


# ------------------------------------------------------------------ facts from the code


def code_facts(root, errors):
    facts = {}
    packages = {}
    for path in sorted(glob.glob(os.path.join(root, "packages/*/package.json"))):
        d = json.loads(slurp(path))
        if not d.get("private"):
            packages[d["name"]] = d["version"]
    facts["packages"] = packages
    # The version an SDK reports in every event (`sdk.version`) must be its package version.
    for path in sorted(glob.glob(os.path.join(root, "packages/*/src/*.ts"))):
        pkg = json.loads(slurp(os.path.join(os.path.dirname(os.path.dirname(path)), "package.json")))
        src = slurp(path)
        for v in re.findall(r"SDK_VERSION = '([^']+)'", src) + re.findall(r"sdk: \{ name: '[^']+', version: '([^']+)'", src):
            if v != pkg["version"]:
                errors.append(f"{os.path.relpath(path, root)}: reports SDK version {v}, {pkg['name']} is {pkg['version']}")

    mcp = read(root, "crates/mcp/src/lib.rs")
    facts["mcp_tools"] = re.findall(r"#\[tool\((?:[^\]]|\n)*?\)\]\s*(?:pub\s+)?async fn (\w+)", mcp)

    evidence = read(root, "crates/server/src/triage/evidence.rs")
    m = re.search(r"pub fn tool_specs\(\)[^{]*\{(.*?)\n\}", evidence, re.S)
    facts["triage_tools"] = len(re.findall(r"ToolSpec \{", m.group(1))) if m else None
    if m is None:
        errors.append("crates/server/src/triage/evidence.rs: tool_specs() not found")

    m = re.search(r"pub const PROMPT_VERSION: i32 = (\d+);", read(root, "crates/server/src/triage/mod.rs"))
    facts["prompt_version"] = int(m.group(1)) if m else None

    files = sorted(os.path.basename(p) for p in glob.glob(os.path.join(root, "crates/storage-postgres/migrations/*.sql")))
    embedded = re.findall(r'include_str!\("\.\./migrations/([^"]+)"\)', read(root, "crates/storage-postgres/src/migrate.rs"))
    if sorted(embedded) != files:
        errors.append(
            f"migrate.rs embeds {sorted(set(embedded) - set(files)) or 'no extra'} not on disk and misses "
            f"{sorted(set(files) - set(embedded)) or 'nothing'} from crates/storage-postgres/migrations"
        )
    facts["migrations"] = len(files)
    facts["highest_migration"] = max((int(f[:4]) for f in files), default=0)

    channel = re.search(r'channel\s*=\s*"([^"]+)"', read(root, "rust-toolchain.toml")).group(1)
    facts["rust"] = channel
    for rel in (".github/workflows/ci.yml", ".github/workflows/publish.yml"):
        for v in re.findall(r"toolchain:\s*([0-9][\w.]*)", read(root, rel)):
            if v != channel:
                errors.append(f"{rel}: Rust toolchain {v}, rust-toolchain.toml says {channel}")
    for v in re.findall(r"FROM rust:([0-9][\w.]*?)-", read(root, "deploy/Dockerfile")):
        if v != channel:
            errors.append(f"deploy/Dockerfile: rust:{v}, rust-toolchain.toml says {channel}")

    ci = read(root, ".github/workflows/ci.yml")
    nodes = set(re.findall(r"node-version:\s*(\d+)", ci))
    if len(nodes) != 1:
        errors.append(f".github/workflows/ci.yml: Node versions differ between jobs: {sorted(nodes)}")
    facts["ci_node"] = min(nodes) if nodes else None
    pgs = set(re.findall(r"image:\s*postgres:(\d+)", ci)) | set(re.findall(r"image:\s*postgres:(\d+)", read(root, "deploy/compose.yaml")))
    if len(pgs) != 1:
        errors.append(f"Postgres major differs between ci.yml and deploy/compose.yaml: {sorted(pgs)}")
    facts["ci_postgres"] = min(pgs) if pgs else None

    engines = {package_json(root, f"packages/{p}/package.json").get("engines", {}).get("node") for p in ("sdk-node", "build-tools")}
    if len(engines) != 1:
        errors.append(f"Node engines differ between @getargus/node and @getargus/build-tools: {sorted(map(str, engines))}")
    facts["node_engines"] = engines.pop() if len(engines) == 1 else None

    nt = package_json(root, "examples/next-trpc/package.json")["dependencies"]
    facts["next"] = nt.get("next")
    facts["trpc"] = nt.get("@trpc/server")
    facts["bullmq"] = nt.get("bullmq")
    facts["react_native"] = package_json(root, "examples/rn-expo/package.json")["dependencies"].get("react-native")
    peers = package_json(root, "packages/expo-observability/package.json").get("peerDependencies", {})
    facts["expo_peer"] = peers.get("expo")
    facts["rn_peer"] = peers.get("react-native")
    return facts


# ------------------------------------------------------------------ facts from the documents


def doc_table(text, name):
    m = re.search(rf"<!-- doc-facts:{name} -->(.*?)<!-- /doc-facts:{name} -->", text, re.S)
    if not m:
        return None
    rows = []
    for line in m.group(1).splitlines():
        line = line.strip()
        if not line.startswith("|") or re.match(r"^\|[\s|:-]+\|$", line):
            continue
        cells = [c.strip() for c in line.strip("|").split("|")]
        rows.append([c.strip("`").strip() for c in cells])
    return rows[1:]  # header


PIN_KEYS = {
    "Rust toolchain": "rust",
    "CI Node": "ci_node",
    "CI Postgres": "ci_postgres",
    "Node engines": "node_engines",
    "Next": "next",
    "tRPC": "trpc",
    "BullMQ": "bullmq",
    "React Native": "react_native",
    "Expo peer range": "expo_peer",
    "React Native peer range": "rn_peer",
}
COUNT_KEYS = {
    "MCP tools": "mcp_tools",
    "Triage lookups": "triage_tools",
    "Triage `PROMPT_VERSION`": "prompt_version",
    "Triage PROMPT_VERSION": "prompt_version",
    "Migrations embedded": "migrations",
    "Highest migration": "highest_migration",
}


def check_verification(root, facts, errors, npm):
    rel = "docs/VERIFICATION.md"
    text = read(root, rel)

    rows = doc_table(text, "packages")
    if rows is None:
        errors.append(f"{rel}: no doc-facts:packages table")
    else:
        seen = {}
        for row in rows:
            seen[row[0]] = row
            want = facts["packages"].get(row[0])
            if want is None:
                errors.append(f"{rel}: lists {row[0]}, which is not a package in packages/")
            elif row[1] != want:
                errors.append(f"{rel}: {row[0]} on main is {want}, the table says {row[1]}")
        for name in facts["packages"]:
            if name not in seen:
                errors.append(f"{rel}: package {name} is missing from the doc-facts:packages table")
        if npm:
            for name, row in seen.items():
                try:
                    got = subprocess.run(["npm", "view", name, "version"], capture_output=True, text=True, timeout=60).stdout.strip()
                except (OSError, subprocess.TimeoutExpired) as e:
                    errors.append(f"npm view {name}: {e}")
                    continue
                if got != row[2]:
                    errors.append(f"{rel}: {name} on npm is {got or '(none)'}, the table says {row[2]}")

    for table, keys in (("pins", PIN_KEYS), ("counts", COUNT_KEYS)):
        rows = doc_table(text, table)
        if rows is None:
            errors.append(f"{rel}: no doc-facts:{table} table")
            continue
        stated = {}
        for row in rows:
            key = keys.get(row[0]) or keys.get(row[0].replace("`", ""))
            if key is None:
                errors.append(f"{rel}: doc-facts:{table} has an unknown fact {row[0]!r}")
                continue
            stated[key] = row[1]
        for key in set(keys.values()):
            if key not in stated:
                errors.append(f"{rel}: doc-facts:{table} misses {key}")
                continue
            want = facts[key]
            want = len(want) if isinstance(want, list) else want
            if str(stated[key]) != str(want):
                errors.append(f"{rel}: {key} is {want} in the code, the document says {stated[key]}")

    check_matrix(root, text, errors)
    check_compat(root, text, errors)
    check_test_refs_verification(root, text, errors)


# ------------------------------------------------------------------ the support matrix (one data source)

MATRIX_JSON = "packages/build-tools/src/setup/support-matrix.json"
MATRIX_CLASSES = ("supported", "expected-unverified", "unsupported")


def render_matrix(root):
    """The matrix table of docs/VERIFICATION.md, exactly as it must appear, from the data `argus-build discover` uses."""
    data = json.loads(read(root, MATRIX_JSON))
    lines = ["| Component | Version | Status | Evidence / limit |", "|---|---|---|---|"]
    group = None
    counts = {}
    for r in data["rows"]:
        if r["group"] != group:
            group = r["group"]
            lines.append(f"| **{group}** | | | |")
        lines.append(f"| {r['component']} | {r['version']} | {r['status']} | {r['evidence']} |")
        counts[r["status"]] = counts.get(r["status"], 0) + 1
    by_class = {c: sum(1 for r in data["rows"] if r["class"] == c) for c in MATRIX_CLASSES}
    lines += [
        "",
        "Rows by status: " + ", ".join(f'{n} "{s}"' for s, n in counts.items()) + ". "
        + f"As `argus-build discover` reports them: {by_class['supported']} supported, "
        + f"{by_class['expected-unverified']} expected-unverified, {by_class['unsupported']} unsupported.",
    ]
    return "\n".join(lines)


def check_matrix(root, text, errors):
    rel = "docs/VERIFICATION.md"
    try:
        data = json.loads(read(root, MATRIX_JSON))
    except (OSError, ValueError) as e:
        errors.append(f"{MATRIX_JSON}: {e}")
        return
    for n, r in enumerate(data.get("rows", [])):
        if r.get("class") not in MATRIX_CLASSES:
            errors.append(f"{MATRIX_JSON}: row {n} ({r.get('component')} {r.get('version')}) has class {r.get('class')!r}")
    m = re.search(r"<!-- doc-facts:matrix -->\n(.*?)\n<!-- /doc-facts:matrix -->", text, re.S)
    if not m:
        errors.append(f"{rel}: no doc-facts:matrix section")
        return
    want = render_matrix(root)
    if m.group(1).strip() != want:
        got = m.group(1).strip().splitlines()
        first = next((i for i, (a, b) in enumerate(zip(got, want.splitlines())) if a != b), min(len(got), len(want.splitlines())))
        errors.append(
            f"{rel}: the support matrix differs from {MATRIX_JSON} (first difference at table line {first + 1}); "
            "edit the JSON and paste `scripts/doc_facts_check.py --print-matrix`"
        )


# ------------------------------------------------------------------ protocol compatibility (one data source)

COMPAT_JSON = "fixtures/wire-compat/compat.json"
COMPAT_STATUSES = ("Supported", "Expected, unverified", "Unsupported")


def render_compat(root):
    """The protocol compatibility table of docs/VERIFICATION.md, from the data crates/e2e/tests/wire_compat.rs reads."""
    data = json.loads(read(root, COMPAT_JSON))
    lines = ["| SDK | Version | Server | Status | Evidence / limit |", "|---|---|---|---|---|"]
    for r in data["rows"]:
        sdk = r["sdk"] if not r["sdk"].startswith("@") else f"`{r['sdk']}`"
        lines.append(f"| {sdk} | {r['version']} | {r['server']} | {r['status']} | {r['evidence']} |")
    return "\n".join(lines)


def check_compat(root, text, errors):
    rel = "docs/VERIFICATION.md"
    try:
        data = json.loads(read(root, COMPAT_JSON))
    except (OSError, ValueError) as e:
        errors.append(f"{COMPAT_JSON}: {e}")
        return
    for n, r in enumerate(data.get("rows", [])):
        if r.get("status") not in COMPAT_STATUSES:
            errors.append(f"{COMPAT_JSON}: row {n} has status {r.get('status')!r}")
        fixture = r.get("fixture")
        if fixture:
            path = os.path.join(root, "fixtures/wire-compat", fixture)
            if not os.path.exists(path):
                errors.append(f"{COMPAT_JSON}: row {n} names fixture {fixture}, which does not exist")
            else:
                rec = json.loads(slurp(path))
                if rec.get("sdk") != r.get("sdk") or rec.get("version") != r.get("version"):
                    errors.append(f"{COMPAT_JSON}: {fixture} was recorded from {rec.get('sdk')} {rec.get('version')}, the row says {r.get('sdk')} {r.get('version')}")
            if r.get("status") == "Unsupported":
                errors.append(f"{COMPAT_JSON}: row {n} has a fixture (the test requires it to be accepted) but status 'Unsupported'")
    m = re.search(r"<!-- doc-facts:compat -->\n(.*?)\n<!-- /doc-facts:compat -->", text, re.S)
    if not m:
        errors.append(f"{rel}: no doc-facts:compat section")
        return
    if m.group(1).strip() != render_compat(root):
        errors.append(f"{rel}: the protocol compatibility table differs from {COMPAT_JSON}; edit the JSON and paste `scripts/doc_facts_check.py --print-compat`")


def check_readme(root, facts, errors):
    rel = "README.md"
    text = read(root, rel)
    m = re.search(r"(\S+) read-only tools:(.*?)Every response", text, re.S)
    if not m:
        errors.append(f"{rel}: the MCP tool sentence ('… read-only tools: …') is gone")
    else:
        n = word_to_int(m.group(1))
        tools = facts["mcp_tools"]
        if n != len(tools):
            errors.append(f"{rel}: says {m.group(1)} MCP tools, crates/mcp/src/lib.rs has {len(tools)}")
        listed = set(re.findall(r"`((?:get|list|search|compare|diagnose)_\w+)`", m.group(2)))
        if listed != set(tools):
            errors.append(
                f"{rel}: MCP tool list differs from crates/mcp/src/lib.rs: missing {sorted(set(tools) - listed)}, "
                f"extra {sorted(listed - set(tools))}"
            )
    m = re.search(r"may call (\S+) read-only lookups", text)
    if not m:
        errors.append(f"{rel}: the triage sentence ('may call … read-only lookups') is gone")
    elif word_to_int(m.group(1)) != facts["triage_tools"]:
        errors.append(f"{rel}: says the triage agent may call {m.group(1)} lookups, tool_specs() has {facts['triage_tools']}")
    # "`main` is 0.5.0": every package on main carries that version.
    for v in re.findall(r"`main` is\s+(\d+\.\d+\.\d+)", text):
        off = sorted(f"{n} {have}" for n, have in facts["packages"].items() if have != v)
        if off:
            errors.append(f"{rel}: says `main` is {v}, but {', '.join(off)}")
    check_test_refs_readme(root, text, errors)


# ------------------------------------------------------------------ cited end-to-end tests


def e2e_sources(root):
    return {os.path.basename(p)[:-3]: slurp(p) for p in glob.glob(os.path.join(root, "crates/e2e/tests/*.rs"))}


TEST_NAME = r"[a-z][a-z0-9]*(?:_[a-z0-9]+){2,}"


def has_test(src, name, prefix):
    return re.search(r"fn " + re.escape(name) + ("" if prefix else r"\b"), src) is not None


def check_test_refs_readme(root, text, errors):
    sources = e2e_sources(root)
    for m in re.finditer(rf"`(\w+)::({TEST_NAME})(_?…)?`", text):
        module, name, ell = m.groups()
        if module in sources and not has_test(sources[module], name, bool(ell)):
            errors.append(f"README.md: cites {module}::{name}{ell or ''}, which crates/e2e/tests/{module}.rs does not have")


def check_test_refs_verification(root, text, errors):
    sources = e2e_sources(root)
    for line in text.splitlines():
        files = re.findall(r"`e2e (\w+)\.rs`", line)
        if not files:
            continue
        for f in files:
            if f not in sources:
                errors.append(f"docs/VERIFICATION.md: cites e2e {f}.rs, which does not exist")
        cited = [s for s in files if s in sources]
        for m in re.finditer(rf"`({TEST_NAME})(_?…)?`", line):
            name, ell = m.groups()
            if not any(has_test(sources[s], name, bool(ell)) for s in cited):
                errors.append(f"docs/VERIFICATION.md: cites test {name}{ell or ''}, not found in {', '.join(f + '.rs' for f in cited)}")


def check(root, npm=False):
    errors = []
    facts = code_facts(root, errors)
    check_verification(root, facts, errors, npm)
    check_readme(root, facts, errors)
    return errors


def main(argv):
    root = os.path.abspath(os.path.join(os.path.dirname(__file__), ".."))
    npm = "--npm" in argv
    if "--root" in argv:
        root = argv[argv.index("--root") + 1]
    if "--print-matrix" in argv:
        print(render_matrix(root))
        return 0
    if "--print-compat" in argv:
        print(render_compat(root))
        return 0
    errors = check(root, npm)
    for e in errors:
        print(f"doc drift: {e}", file=sys.stderr)
    if errors:
        print(f"{len(errors)} problem(s); fix the document or the code (docs/VERIFICATION.md, 'Facts the drift check enforces')", file=sys.stderr)
        return 1
    print("documents agree with the code")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
