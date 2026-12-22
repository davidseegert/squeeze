#!/usr/bin/env python3
"""Copy the non-system dylibs an executable needs into a macOS app bundle.

Usage: bundle-dylibs.py <executable> <Frameworks directory>

Homebrew dylibs carry absolute install names such as
`/opt/homebrew/opt/libavif/lib/libavif.16.dylib` and depend on each other by
absolute path or by `@rpath`. This script:

  1. walks the dependency graph from the executable (outside /usr/lib,
     /System/Library, /Library/Apple),
  2. copies each real dylib into the Frameworks directory under its versioned
     basename (e.g. libavif.16.dylib),
  3. rewrites the executable to load them via `@rpath/<name>` and adds an
     `@executable_path/../Frameworks` rpath, and rewrites dylibs to refer to
     each other via `@loader_path/<name>` and to use `@rpath/<name>` as their id,
  4. verifies no absolute non-system references remain.

Only the Python standard library and Xcode's otool/install_name_tool are used.
"""

from __future__ import annotations

import argparse
import os
import re
import shutil
import subprocess
import sys

SYSTEM_PREFIXES = (
    "/usr/lib/",
    "/System/Library/",
    "/System/iOSSupport/",
    "/Library/Apple/",
)


def is_system(path: str) -> bool:
    return path.startswith(SYSTEM_PREFIXES)


def otool_deps(path: str) -> list[str]:
    out = subprocess.check_output(["otool", "-L", path], text=True)
    deps: list[str] = []
    for line in out.splitlines()[1:]:
        line = line.strip()
        if not line:
            continue
        # "  /path/to/lib.dylib (compatibility version ...)" — paths may contain spaces.
        m = re.match(r"^(.*?) \(compatibility version ", line)
        deps.append(m.group(1) if m else line.split(" (")[0])
    return deps


def otool_install_name(path: str) -> str | None:
    out = subprocess.check_output(["otool", "-D", path], text=True)
    lines = [l.strip() for l in out.splitlines() if l.strip()]
    return lines[1] if len(lines) > 1 else None


def otool_rpaths(path: str) -> list[str]:
    out = subprocess.check_output(["otool", "-l", path], text=True)
    rpaths: list[str] = []
    lines = out.splitlines()
    for i, line in enumerate(lines):
        if "cmd LC_RPATH" in line:
            for j in range(i, min(i + 6, len(lines))):
                m = re.search(r"path (.*) \(offset \d+\)", lines[j])
                if m:
                    rpaths.append(m.group(1))
                    break
    return rpaths


def resolve_dep(dep: str, owner: str, executable: str) -> str:
    """Return the real path of a dependency as loaded from `owner`."""
    if dep.startswith("@rpath/"):
        rest = dep[len("@rpath/"):]
        candidates = []
        for rpath in otool_rpaths(owner):
            expanded = rpath
            expanded = expanded.replace("@loader_path", os.path.dirname(owner))
            expanded = expanded.replace("@executable_path", os.path.dirname(executable))
            candidates.append(os.path.join(expanded, rest))
        # Homebrew dylibs commonly share a directory; try that too.
        candidates.append(os.path.join(os.path.dirname(os.path.realpath(owner)), rest))
        candidates.append(os.path.join(os.path.dirname(owner), rest))
    elif dep.startswith("@loader_path/"):
        candidates = [os.path.join(os.path.dirname(owner), dep[len("@loader_path/"):])]
    elif dep.startswith("@executable_path/"):
        candidates = [os.path.join(os.path.dirname(executable), dep[len("@executable_path/"):])]
    else:
        candidates = [dep]

    for candidate in candidates:
        if os.path.isfile(candidate):
            return os.path.realpath(candidate)
    raise RuntimeError(f"cannot resolve dependency {dep!r} of {owner!r}")


def run(*args: str) -> None:
    subprocess.run(args, check=True, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)


def collect(executable: str) -> dict[str, str]:
    """BFS over dependencies. Returns {basename: real source path} plus binary refs."""
    libs: dict[str, str] = {}
    queue = [executable]
    seen_files = {os.path.realpath(executable)}
    while queue:
        owner = queue.pop(0)
        for dep in otool_deps(owner):
            if is_system(dep):
                continue
            if dep.startswith("@executable_path/"):
                # Already bundle-relative; make sure the referenced file is present in the bundle.
                resolved = resolve_dep(dep, owner, executable)
            else:
                resolved = resolve_dep(dep, owner, executable)
            name = os.path.basename(resolved)
            if name not in libs:
                libs[name] = resolved
            real = os.path.realpath(resolved)
            if real not in seen_files:
                seen_files.add(real)
                queue.append(real)
    return libs


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("executable", help="path to the app's main executable")
    parser.add_argument("frameworks", help="destination Contents/Frameworks directory")
    args = parser.parse_args()

    executable = os.path.abspath(args.executable)
    frameworks = os.path.abspath(args.frameworks)
    if not os.path.isfile(executable):
        sys.exit(f"bundle-dylibs: executable not found: {executable}")

    libs = collect(executable)
    if not libs:
        print("No non-system dylibs to bundle.")
        return 0

    os.makedirs(frameworks, exist_ok=True)
    by_name = {name: os.path.join(frameworks, name) for name in libs}

    # 1. Copy real dylib files (dereferencing Homebrew's opt/Cellar symlinks).
    for name, source in sorted(libs.items()):
        dest = by_name[name]
        if os.path.exists(dest):
            os.chmod(dest, 0o755)
            os.remove(dest)
        shutil.copy2(source, dest, follow_symlinks=True)
        os.chmod(dest, 0o755)
        print(f"  bundled {name} ← {source}")

    # 2. Rewrite install names. Dependencies are resolved against the ORIGINAL
    #    bottles (Homebrew's rpaths are relative to the original install layout),
    #    while install_name_tool edits the copied files in Frameworks.
    def rewrite(owner: str, resolve_owner: str, is_executable: bool) -> None:
        original_deps = otool_deps(owner)
        original_id = None if is_executable else otool_install_name(owner)
        for dep in original_deps:
            if is_system(dep):
                continue
            resolved = resolve_dep(dep, resolve_owner, executable)
            name = os.path.basename(resolved)
            if name not in by_name:
                raise RuntimeError(f"{owner}: dependency {dep!r} resolved to {name!r}, which was not bundled")
            target = f"@rpath/{name}" if is_executable else f"@loader_path/{name}"
            if dep != target:
                run("install_name_tool", "-change", dep, target, owner)
        if not is_executable:
            target_id = f"@rpath/{os.path.basename(owner)}"
            if original_id != target_id:
                run("install_name_tool", "-id", target_id, owner)

    for name in sorted(by_name):
        rewrite(by_name[name], libs[name], is_executable=False)

    rewrite(executable, executable, is_executable=True)
    rpath = "@executable_path/../Frameworks"
    if rpath not in otool_rpaths(executable):
        run("install_name_tool", "-add_rpath", rpath, executable)

    # 3. Verify: every non-system reference must be bundle-relative and present.
    problems: list[str] = []
    files = [(executable, "executable")] + [(by_name[n], n) for n in sorted(by_name)]
    for path, label in files:
        for dep in otool_deps(path):
            if is_system(dep):
                continue
            if dep.startswith("@rpath/") or dep.startswith("@loader_path/"):
                name = dep.rsplit("/", 1)[1]
                if name not in by_name:
                    problems.append(f"{label}: {dep} is not in Frameworks")
            elif dep.startswith("@executable_path/"):
                candidate = os.path.join(os.path.dirname(executable), dep[len("@executable_path/"):])
                if not os.path.exists(candidate):
                    problems.append(f"{label}: {dep} does not exist in the bundle")
            else:
                problems.append(f"{label}: still references {dep}")

    if problems:
        for problem in problems:
            print(f"bundle-dylibs: ERROR: {problem}", file=sys.stderr)
        return 1

    total = sum(os.path.getsize(path) for path in by_name.values())
    print(f"Bundled {len(by_name)} dylibs ({total / 1_048_576:.1f} MB) into Frameworks; all references are bundle-relative.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
