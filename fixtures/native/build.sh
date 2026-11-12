#!/usr/bin/env bash
# Builds an arm64 Mach-O with a dSYM and records reference symbolication from `atos`
# (an independent tool) into expected.json. Requires Xcode command line tools.
set -euo pipefail
cd "$(dirname "$0")"
rm -rf build && mkdir build
clang -arch arm64 -g -O1 -c crash.c -o build/crash.o && clang -arch arm64 -g -o build/fixture build/crash.o
dsymutil build/fixture -o build/fixture.dSYM
UUID=$(dwarfdump --uuid build/fixture.dSYM | awk '{print $2}')
addr() { nm build/fixture | awk -v s="_$1" '$3==s {print "0x"$1}'; }
CRASH=$(addr argus_fixture_crash); CALLER=$(addr argus_fixture_caller)
# Return address inside the caller: the instruction after the `bl argus_fixture_crash`.
RET=$(otool -tV build/fixture | awk '/^_argus_fixture_caller:/{f=1} f && /bl\t_argus_fixture_crash/{getline; print "0x"$1; exit}')
LOAD=0x100000000
python3 - "$UUID" "$CRASH" "$CALLER" "$RET" "$LOAD" <<'PY'
import json, subprocess, sys
uuid, crash, caller, ret, load = sys.argv[1:]
def atos(addr):
    out = subprocess.check_output(["atos", "-i", "-o", "build/fixture.dSYM/Contents/Resources/DWARF/fixture", "-arch", "arm64", "-l", load, addr], text=True)
    return [l.strip() for l in out.strip().splitlines()]
crash_pc = hex(int(crash, 16))            # first instruction: the inlined load
json.dump({
  "uuid": uuid, "arch": "arm64", "load_address": load,
  "crash_pc": crash_pc, "return_address": ret,
  "atos_crash_pc": atos(crash_pc),
  "atos_return_address_minus_1": atos(hex(int(ret, 16) - 1)),
}, open("expected.json", "w"), indent=2)
print(open("expected.json").read())
PY
cp build/fixture.dSYM/Contents/Resources/DWARF/fixture fixture.dwarf
ls -la fixture.dwarf
