"""Generate an import library for Windows' built-in System32\\winsqlite3.dll.

DeskKeeper links against Windows 10/11's inbox SQLite 3 library so that:
- no C compiler is required to build (pure Rust + prebuilt import library);
- dk.exe remains a single portable executable with no bundled sqlite3.dll;
- the import library is stored locally in vendor/sqlite-lib/ and wired through
  .cargo/config.toml [env] (no system PATH or environment changes).

Re-run only if vendor/sqlite-lib/libwinsqlite3.a needs regeneration.
"""
from __future__ import annotations

import os
import struct
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DLL_PATH = Path(r"C:\Windows\System32\winsqlite3.dll")
OUT_DIR = ROOT / "vendor" / "sqlite-lib"


def read_exports(data: bytes) -> list[str]:
    pe_off = struct.unpack_from("<I", data, 0x3C)[0]
    assert data[pe_off : pe_off + 4] == b"PE\0\0"
    opt_off = pe_off + 24
    magic = struct.unpack_from("<H", data, opt_off)[0]
    dd_off = opt_off + (112 if magic == 0x20B else 96)
    export_rva = struct.unpack_from("<I", data, dd_off)[0]
    num_secs = struct.unpack_from("<H", data, pe_off + 6)[0]
    size_opt = struct.unpack_from("<H", data, pe_off + 20)[0]
    sec_off = opt_off + size_opt
    sections = []
    for i in range(num_secs):
        base = sec_off + i * 40
        vsize, vaddr, rsize, roff = struct.unpack_from("<IIII", data, base + 8)
        sections.append((vaddr, max(vsize, rsize), roff))

    def rva_to_off(rva: int) -> int:
        for vaddr, span, roff in sections:
            if vaddr <= rva < vaddr + span:
                return roff + (rva - vaddr)
        raise ValueError(f"RVA {rva:x} outside sections")

    eoff = rva_to_off(export_rva)
    n_names = struct.unpack_from("<I", data, eoff + 24)[0]
    names_off = rva_to_off(struct.unpack_from("<I", data, eoff + 32)[0])
    names = []
    for i in range(n_names):
        noff = rva_to_off(struct.unpack_from("<I", data, names_off + 4 * i)[0])
        end = data.index(b"\0", noff)
        names.append(data[noff:end].decode("ascii"))
    return sorted(names)


def find_dlltool() -> Path:
    rustup_home = Path(os.environ.get("RUSTUP_HOME", Path.home() / ".rustup"))
    for candidate in sorted(
        rustup_home.glob(
            "toolchains/stable-x86_64-pc-windows-gnu/lib/rustlib/"
            "x86_64-pc-windows-gnu/bin/self-contained/dlltool.exe"
        )
    ):
        return candidate
    raise SystemExit("dlltool.exe not found under rustup self-contained toolchain")


def main() -> None:
    OUT_DIR.mkdir(parents=True, exist_ok=True)
    names = read_exports(DLL_PATH.read_bytes())
    assert "sqlite3_open_v2" in names
    def_path = OUT_DIR / "winsqlite3.def"
    def_path.write_text(
        "LIBRARY winsqlite3.dll\nEXPORTS\n" + "".join(f"    {n}\n" for n in names),
        encoding="ascii",
    )
    out_a = OUT_DIR / "libwinsqlite3.a"
    dlltool = find_dlltool()
    assembler = dlltool.with_name("as.exe")
    if not assembler.is_file():
        raise SystemExit("as.exe not found beside rustup dlltool.exe")
    # dlltool spawns GNU as; explicit sibling, not a runner PATH guess.
    env = os.environ.copy()
    env["PATH"] = str(assembler.parent) + os.pathsep + env.get("PATH", "")
    subprocess.run(
        [
            str(dlltool),
            "--as",
            str(assembler),
            "-m",
            "i386:x86-64",
            "-d",
            str(def_path),
            "-D",
            "winsqlite3.dll",
            "-l",
            str(out_a),
        ],
        check=True,
        env=env,
    )
    # libsqlite3-sys passes -lsqlite3 on non-bundled Windows GNU builds; the
    # import archive's internal DLL descriptor still names winsqlite3.dll.
    import shutil

    alias_a = OUT_DIR / "libsqlite3.a"
    shutil.copyfile(out_a, alias_a)
    print(f"wrote {out_a} and {alias_a} ({alias_a.stat().st_size} bytes, {len(names)} exports)")


if __name__ == "__main__":
    main()
