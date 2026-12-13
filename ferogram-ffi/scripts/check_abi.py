#!/usr/bin/env python3
"""Check that a built library and include/ferogram.h describe the same C ABI.

    check_abi.py /path/to/libferogram_ffi.so [path/to/ferogram.h]

Fails when a function declared in the header is missing from the library, when the library
exports an fg_* function the header does not declare (Linux and macOS, via nm), or when
fg_abi_version() differs from FG_ABI_VERSION.
"""
import ctypes
import re
import shutil
import subprocess
import sys
from pathlib import Path


def declared(header):
    text = re.sub(r"/\*.*?\*/", "", Path(header).read_text(), flags=re.S)
    return set(re.findall(r"\b(fg_[a-z0-9_]+)\s*\(", text))


def exported(lib):
    nm = shutil.which("nm")
    if not nm:
        return None
    out = subprocess.run([nm, "-D", "--defined-only", lib], capture_output=True, text=True)
    if out.returncode != 0:
        out = subprocess.run([nm, "-gU", lib], capture_output=True, text=True)
    names = re.findall(r"\b_?(fg_[a-z0-9_]+)\s*$", out.stdout, flags=re.M)
    return set(names) or None


def main():
    if len(sys.argv) not in (2, 3):
        sys.exit(__doc__)
    lib_path = sys.argv[1]
    header = sys.argv[2] if len(sys.argv) == 3 else str(Path(__file__).parent.parent / "include" / "ferogram.h")
    want = declared(header)
    lib = ctypes.CDLL(lib_path)
    problems = []

    for name in sorted(want):
        if not hasattr(lib, name):
            problems.append(f"declared in the header but missing from the library: {name}")

    have = exported(lib_path)
    if have is not None:
        for name in sorted(have - want):
            problems.append(f"exported by the library but not declared in the header: {name}")

    version = re.search(r"#define\s+FG_ABI_VERSION\s+(\d+)u?", Path(header).read_text())
    lib.fg_abi_version.restype = ctypes.c_uint32
    if not version:
        problems.append("FG_ABI_VERSION is not defined in the header")
    elif lib.fg_abi_version() != int(version.group(1)):
        problems.append(f"fg_abi_version() is {lib.fg_abi_version()}, the header says {version.group(1)}")

    if problems:
        print("\n".join(problems))
        sys.exit(1)
    print(f"ABI ok: {len(want)} functions, version {lib.fg_abi_version()}")


if __name__ == "__main__":
    main()
