#!/usr/bin/env python3
"""Layer digest of an image archive made by `docker save` (gzip or plain).

Prints sha256 of the JSON list of layer diff ids followed by a newline: exactly what
`docker image inspect -f '{{json .RootFS.Layers}}' IMAGE | sha256sum` prints for the loaded image
(install.sh compares the two). Unlike the image id, this is the same in the classic and the
containerd image store and survives save / load and registry round trips.
"""

import gzip
import hashlib
import json
import sys
import tarfile


def layers_digest(path: str) -> str:
    opener = gzip.open if path.endswith(".gz") else open
    with opener(path, "rb") as raw, tarfile.open(fileobj=raw, mode="r|") as tar:
        # Streamed: members are read in archive order; keep only the small JSON files.
        docs = {}
        for m in tar:
            if m.isfile() and (m.name == "manifest.json" or m.size < 1_000_000):
                f = tar.extractfile(m)
                if f is not None:
                    docs[m.name] = f.read()
    manifest = json.loads(docs["manifest.json"])
    if len(manifest) != 1:
        raise SystemExit(f"{path}: expected one image, found {len(manifest)}")
    config = json.loads(docs[manifest[0]["Config"]])
    diff_ids = config["rootfs"]["diff_ids"]
    return hashlib.sha256((json.dumps(diff_ids, separators=(",", ":")) + "\n").encode()).hexdigest()


def revision(path: str) -> str:
    opener = gzip.open if path.endswith(".gz") else open
    with opener(path, "rb") as raw, tarfile.open(fileobj=raw, mode="r|") as tar:
        docs = {}
        for m in tar:
            if m.isfile() and m.size < 1_000_000:
                f = tar.extractfile(m)
                if f is not None:
                    docs[m.name] = f.read()
    manifest = json.loads(docs["manifest.json"])
    config = json.loads(docs[manifest[0]["Config"]])
    return (config.get("config", {}).get("Labels") or {}).get("org.opencontainers.image.revision", "")


if __name__ == "__main__":
    if len(sys.argv) == 3 and sys.argv[1] == "--revision":
        print(revision(sys.argv[2]))
    elif len(sys.argv) == 2:
        print(layers_digest(sys.argv[1]))
    else:
        raise SystemExit("usage: image-layers.py [--revision] <image.tar[.gz]>")
