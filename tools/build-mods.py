#!/usr/bin/env python3
"""The mods' .NET parts of a package (docs/mods.md, "Packages").

    python3 -I tools/build-mods.py STAGE

Builds the SDK (mods/sdk) into STAGE/modding and each bundled mod
(tools/release/bundled-mods.txt: folders under mods/) into
STAGE/mods/<its id>, with `dotnet build -c Release`. The builds are
deterministic and carry no path of this machine (PathMap, no PDBs); a mod's
folder gets no copy of the SDK (ffx-rust's modding/ is the one), no PDBs
and no XML docs. A mod without a project (no code: `ffx-rust.fixes`, whose
switches the launcher and the F8 window show) is copied as it is: its
`mod.toml`, `settings.default.toml` and `README.txt`. Needs the .NET 10 SDK
(`dotnet`, or DOTNET) when a bundled mod has code.
"""

import os
import shutil
import subprocess
import sys
import tempfile
import tomllib
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent


def dotnet():
    return os.environ.get("DOTNET") or shutil.which("dotnet") or shutil.which("dotnet.exe") or "dotnet"


def build(project, out):
    cmd = [
        dotnet(),
        "build",
        str(project),
        "-c",
        "Release",
        "-o",
        str(out),
        "--nologo",
        "-v",
        "quiet",
        "-p:Deterministic=true",
        "-p:ContinuousIntegrationBuild=true",
        "-p:DebugType=none",
        "-p:GenerateDocumentationFile=false",
        f"-p:PathMap={REPO}=/ffx-rust",
    ]
    r = subprocess.run(cmd, check=False)
    if r.returncode != 0:
        sys.exit(f"build-mods: dotnet build {project} failed")


def bundled():
    lines = (REPO / "tools/release/bundled-mods.txt").read_text(encoding="utf-8").splitlines()
    return [l.strip() for l in lines if l.strip() and not l.lstrip().startswith("#")]


# What a mod without code carries into the package (tools/release-files.py
# allows these by place and kind).
CODELESS_FILES = ("mod.toml", "settings.default.toml", "README.txt")


def copy_codeless(src, dest):
    """A mod with no project: its manifest and settings, nothing built."""
    dest.mkdir(parents=True)
    for name in CODELESS_FILES:
        if (src / name).is_file():
            shutil.copy2(src / name, dest / name)


def main():
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    stage = Path(sys.argv[1])
    sdk_out = stage / "modding"
    build(REPO / "mods/sdk", sdk_out)
    for p in sdk_out.iterdir():
        if p.suffix in (".pdb", ".xml"):
            p.unlink()
    for folder in bundled():
        src = REPO / "mods" / folder
        manifest = tomllib.loads((src / "mod.toml").read_text(encoding="utf-8"))
        mod_id = manifest.get("id") or folder
        dest = stage / "mods" / mod_id
        project = next(src.glob("*.csproj"), None)
        if project is None:
            if "assembly" in manifest:
                sys.exit(f"build-mods: {folder} names an assembly but has no .csproj")
            copy_codeless(src, dest)
            continue
        with tempfile.TemporaryDirectory() as tmp:
            build(project, Path(tmp))
            dest.mkdir(parents=True)
            for p in Path(tmp).iterdir():
                if p.name.startswith("FfxRust.Modding.") or p.suffix in (".pdb", ".xml"):
                    continue
                if p.is_dir():
                    shutil.copytree(p, dest / p.name)
                else:
                    shutil.copy2(p, dest / p.name)
        for extra in ("mod.toml", "settings.default.toml", "README.txt"):
            if (src / extra).is_file() and not (dest / extra).exists():
                shutil.copy2(src / extra, dest / extra)
        print(f"build-mods: {mod_id} from mods/{folder}")
    print(f"build-mods: the SDK in {sdk_out}")


if __name__ == "__main__":
    main()
