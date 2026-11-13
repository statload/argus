#!/usr/bin/env python3
"""Reads a queue file of the Rust mobile core (ADR 0009) and prints what is queued.

The format is the one documented in crates/mobile-core/src/queue.rs:

    file   = "ARGUSQ1\\n" frame*
    frame  = len:u32le crc32:u32le payload[len]
    PUT    = 0x01 seq:u64 priority:u8 bytes:u64 created_at:f64 expires_at:f64 kind_len:u8 kind id_len:u16 id event_json
    DELETE = 0x02 seq:u64*

An independent reader on purpose: scripts/mobile-core-device-check.sh uses it to look at the file
an app left on a simulator / emulator, without going through the code under test.

Usage: mobile-core-queue-dump.py <queue.log>          one JSON line per live record, oldest first
       mobile-core-queue-dump.py --summary <queue.log> counts per kind and priority, total bytes
"""
import json, struct, sys, zlib

MAGIC = b"ARGUSQ1\n"


def read(path):
    data = open(path, "rb").read()
    if not data.startswith(MAGIC):
        raise SystemExit(f"{path}: not a queue file")
    live, at, torn = {}, len(MAGIC), 0
    while at + 8 <= len(data):
        length, crc = struct.unpack_from("<II", data, at)
        payload = data[at + 8 : at + 8 + length]
        if length == 0 or len(payload) != length or zlib.crc32(payload) != crc:
            torn = len(data) - at
            break
        if payload[0] == 1:
            seq, priority, size, created, expires = struct.unpack_from("<QBQdd", payload, 1)
            p = 1 + 33
            kind = payload[p + 1 : p + 1 + payload[p]].decode()
            p += 1 + payload[p]
            (id_len,) = struct.unpack_from("<H", payload, p)
            event_id = payload[p + 2 : p + 2 + id_len].decode()
            body = payload[p + 2 + id_len :].decode()
            for other in [s for s, r in live.items() if r["id"] == event_id and s != seq]:
                del live[other]
            live[seq] = {"seq": seq, "id": event_id, "kind": kind, "priority": priority, "bytes": size, "created_at": created, "expires_at": expires, "event": json.loads(body)}
        elif payload[0] == 2:
            for (seq,) in struct.iter_unpack("<Q", payload[1:]):
                live.pop(seq, None)
        else:
            torn = len(data) - at
            break
        at += 8 + length
    return [live[s] for s in sorted(live)], len(data), torn


if __name__ == "__main__":
    args = sys.argv[1:]
    summary = args[:1] == ["--summary"]
    records, file_bytes, torn = read(args[-1])
    if summary:
        by = {}
        for r in records:
            key = f"{r['kind']}/p{r['priority']}"
            by[key] = by.get(key, 0) + 1
        print(json.dumps({"records": len(records), "bytes": sum(r["bytes"] for r in records), "file_bytes": file_bytes, "torn_tail_bytes": torn, "by_kind_priority": by}, sort_keys=True))
    else:
        for r in records:
            print(json.dumps(r, ensure_ascii=False))
