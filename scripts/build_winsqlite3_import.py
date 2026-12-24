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
import shutil
import struct
import subprocess
import tempfile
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


def rust_tool_bin() -> Path:
    rustup_home = Path(os.environ.get("RUSTUP_HOME", Path.home() / ".rustup"))
    return (
        rustup_home / "toolchains" / "stable-x86_64-pc-windows-gnu"
        / "lib" / "rustlib" / "x86_64-pc-windows-gnu" / "bin"
    )


def generator_commands(
    tool_bin: Path, def_path: Path, out_a: Path
) -> list[tuple[str, list[str], dict[str, str]]]:
    commands = []
    env = os.environ.copy()

    # Rust ships LLD with this target. COFF /lib emits a compatible import
    # archive directly, without launching GNU as (which may not be installed).
    lld = tool_bin / "rust-lld.exe"
    if lld.is_file():
        commands.append(("rust-lld", [
            str(lld), "-flavor", "link", "/lib", "/machine:x64",
            f"/def:{def_path}", f"/out:{out_a}",
        ], env))

    # Hosted Windows environments commonly provide standalone LLVM.
    llvm = shutil.which("llvm-dlltool.exe")
    if not llvm:
        installed = Path(os.environ.get("ProgramFiles", r"C:\Program Files")) / "LLVM" / "bin" / "llvm-dlltool.exe"
        if installed.is_file():
            llvm = str(installed)
    if llvm:
        commands.append(("llvm-dlltool", [
            llvm, "-m", "i386:x86-64", "-d", str(def_path),
            "-D", "winsqlite3.dll", "-l", str(out_a),
        ], env))

    # Retain the historical GNU route where rustup supplies a matched pair.
    dlltool = tool_bin / "self-contained" / "dlltool.exe"
    assembler = dlltool.with_name("as.exe")
    if dlltool.is_file() and assembler.is_file():
        gnu_env = env.copy()
        gnu_env["PATH"] = str(assembler.parent) + os.pathsep + env.get("PATH", "")
        commands.append(("gnu-dlltool", [
            str(dlltool), "--as", str(assembler), "-m", "i386:x86-64",
            "-d", str(def_path), "-D", "winsqlite3.dll", "-l", str(out_a),
        ], gnu_env))
    return commands


def generate_import_library(def_path: Path, out_a: Path) -> str:
    # Never mistake an old/partial destination for successful generation.
    # Use a disposable staging archive, replace destination only after success.
    errors = []
    with tempfile.TemporaryDirectory(prefix="winsqlite3-", dir=out_a.parent) as tmp:
        staging = Path(tmp) / out_a.name
        for name, command, env in generator_commands(rust_tool_bin(), def_path, staging):
            staging.unlink(missing_ok=True)
            try:
                subprocess.run(command, check=True, env=env)
                data = staging.read_bytes()
                if not data.startswith(b"!<arch>\n") or b"winsqlite3.dll" not in data or b"sqlite3_open_v2" not in data:
                    raise ValueError("output is not the expected SQLite import archive")
            except (OSError, subprocess.CalledProcessError, ValueError) as exc:
                errors.append(f"{name}: {exc}")
                print(f"{name} failed; trying the next available generator")
                continue
            staging.replace(out_a)
            return name
    raise SystemExit(
        "Unable to generate SQLite import library: "
        + ("; ".join(errors) if errors else "no supported import-library generator found")
    )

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
    generator = generate_import_library(def_path, out_a)
    # libsqlite3-sys passes -lsqlite3 on non-bundled Windows GNU builds; the
    # import archive's internal DLL descriptor still names winsqlite3.dll.
    alias_a = OUT_DIR / "libsqlite3.a"
    shutil.copyfile(out_a, alias_a)
    print(f"{generator}: wrote {out_a} and {alias_a} ({alias_a.stat().st_size} bytes, {len(names)} exports)")


if __name__ == "__main__":
    main()
