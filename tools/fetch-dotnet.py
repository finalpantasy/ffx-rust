#!/usr/bin/env python3
"""The .NET runtime a package bundles (docs/mods.md, "Packages").

    python3 -I tools/fetch-dotnet.py TARGET DEST [--cache DIR]

TARGET is the package's Rust target triple (x86_64-pc-windows-msvc,
x86_64-unknown-linux-gnu, aarch64-unknown-linux-gnu, aarch64-apple-darwin);
the runtime for its platform (tools/release/dotnet-runtime.txt) is
downloaded into the cache (default target/package/cache), checked against
its SHA-512, and unpacked into DEST (which must not exist yet). Its licence
and notices are left at DEST's top (LICENSE.txt, ThirdPartyNotices.txt),
where the package script picks them up.
"""

import hashlib
import sys
import tarfile
import urllib.request
import zipfile
from pathlib import Path

RIDS = {
    "x86_64-pc-windows-msvc": "win-x64",
    "x86_64-unknown-linux-gnu": "linux-x64",
    "aarch64-unknown-linux-gnu": "linux-arm64",
    "aarch64-apple-darwin": "osx-arm64",
}

REPO = Path(__file__).resolve().parent.parent


def pinned(rid):
    for line in (REPO / "tools/release/dotnet-runtime.txt").read_text(encoding="utf-8").splitlines():
        parts = line.split()
        if len(parts) == 4 and not line.startswith("#") and parts[0] == rid:
            return parts[1], parts[2], parts[3].lower()
    sys.exit(f"fetch-dotnet: no runtime for {rid} in tools/release/dotnet-runtime.txt")


def sha512(path):
    h = hashlib.sha512()
    with open(path, "rb") as f:
        for block in iter(lambda: f.read(1 << 20), b""):
            h.update(block)
    return h.hexdigest()


def fetch(url, digest, cache):
    cache.mkdir(parents=True, exist_ok=True)
    path = cache / url.rsplit("/", 1)[1]
    if path.is_file() and sha512(path) == digest:
        return path
    tmp = path.with_suffix(path.suffix + ".part")
    print(f"fetch-dotnet: downloading {url}")
    req = urllib.request.Request(url, headers={"User-Agent": "ffx-rust-release"})
    with urllib.request.urlopen(req, timeout=300) as r, open(tmp, "wb") as f:
        while block := r.read(1 << 20):
            f.write(block)
    got = sha512(tmp)
    if got != digest:
        tmp.unlink()
        sys.exit(f"fetch-dotnet: {url}: SHA-512 {got} is not the pinned {digest}")
    tmp.replace(path)
    return path


def unpack(archive, dest):
    dest.mkdir(parents=True)
    if archive.name.endswith(".zip"):
        with zipfile.ZipFile(archive) as z:
            for info in z.infolist():
                target = (dest / info.filename).resolve()
                if not str(target).startswith(str(dest.resolve())):
                    sys.exit(f"fetch-dotnet: {info.filename} leaves the folder")
            z.extractall(dest)
    else:
        with tarfile.open(archive) as t:
            t.extractall(dest, filter="data")


def main():
    args = sys.argv[1:]
    cache = REPO / "target/package/cache"
    if "--cache" in args:
        i = args.index("--cache")
        cache = Path(args[i + 1])
        del args[i : i + 2]
    if len(args) != 2 or args[0] not in RIDS:
        sys.exit(__doc__)
    target, dest = args[0], Path(args[1])
    if dest.exists():
        sys.exit(f"fetch-dotnet: {dest} exists")
    version, url, digest = pinned(RIDS[target])
    unpack(fetch(url, digest, cache), dest)
    print(f"fetch-dotnet: .NET {version} ({RIDS[target]}) in {dest}")


if __name__ == "__main__":
    main()
