"""Synthetic selection and failure-safety tests: no real DLL or archive writes."""
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import build_winsqlite3_import as generator


class ImportGeneratorTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix="dk-import-tests-")
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.bin = self.root / "rust-bin"
        self.bin.mkdir()
        self.definition = self.root / "test.def"
        self.archive = self.root / "test.a"
        self.definition.write_text("LIBRARY winsqlite3.dll\nEXPORTS\n sqlite3_open_v2\n")
        self.addCleanup(patch.stopall)
        patch.dict(os.environ, {"ProgramFiles": str(self.root / "program-files")}).start()
        patch.object(generator, "rust_tool_bin", return_value=self.bin).start()

    def create_tool(self, relative):
        path = self.bin / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.touch()
        return path

    def test_rust_lld_without_assembler(self):
        lld = self.create_tool("rust-lld.exe")
        with patch.object(generator.shutil, "which", return_value=None):
            routes = generator.generator_commands(self.bin, self.definition, self.archive)
        self.assertEqual([name for name, _, _ in routes], ["rust-lld"])
        self.assertEqual(routes[0][1], [
            str(lld), "-flavor", "link", "/lib", "/machine:x64",
            f"/def:{self.definition}", f"/out:{self.archive}",
        ])

    def test_standalone_llvm_before_gnu_pair(self):
        self.create_tool("self-contained/dlltool.exe")
        assembler = self.create_tool("self-contained/as.exe")
        with patch.object(generator.shutil, "which", return_value="llvm-dlltool.exe"):
            routes = generator.generator_commands(self.bin, self.definition, self.archive)
        self.assertEqual([name for name, _, _ in routes], ["llvm-dlltool", "gnu-dlltool"])
        self.assertEqual(routes[1][1][1:3], ["--as", str(assembler)])
        self.assertTrue(routes[1][2]["PATH"].startswith(str(assembler.parent) + os.pathsep))

    def test_unmatched_gnu_is_not_selected(self):
        self.create_tool("self-contained/dlltool.exe")
        with patch.object(generator.shutil, "which", return_value=None):
            routes = generator.generator_commands(self.bin, self.definition, self.archive)
        self.assertEqual(routes, [])

    def test_failed_preferred_route_uses_fallback(self):
        self.create_tool("rust-lld.exe")
        self.archive.write_bytes(b"old archive")
        valid_archive = b"!<arch>\nwinsqlite3.dll sqlite3_open_v2"
        def fake_run(command, **kwargs):
            if command[0].endswith("rust-lld.exe"):
                Path(command[-1].removeprefix("/out:")).write_bytes(b"partial")
                raise subprocess.CalledProcessError(1, command)
            target = Path(command[-1])
            self.assertFalse(target.exists(), "partial archive must be discarded")
            self.assertEqual(self.archive.read_bytes(), b"old archive")
            target.write_bytes(valid_archive)
        with patch.object(generator.shutil, "which", return_value="llvm-dlltool.exe"), patch.object(generator.subprocess, "run", side_effect=fake_run):
            result = generator.generate_import_library(self.definition, self.archive)
        self.assertEqual(result, "llvm-dlltool")
        self.assertEqual(self.archive.read_bytes(), valid_archive)

    def test_invalid_output_keeps_original(self):
        self.create_tool("rust-lld.exe")
        self.archive.write_bytes(b"old archive")
        def invalid_run(command, **kwargs):
            Path(command[-1].removeprefix("/out:")).write_bytes(b"not an archive")
        with patch.object(generator.shutil, "which", return_value=None), patch.object(generator.subprocess, "run", side_effect=invalid_run):
            with self.assertRaises(SystemExit):
                generator.generate_import_library(self.definition, self.archive)
        self.assertEqual(self.archive.read_bytes(), b"old archive")


if __name__ == "__main__":
    unittest.main()
