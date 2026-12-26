"""Exercise build identities and Cargo invalidation on private, disposable inputs."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
RUST = ROOT / "rust"
CREATE_FLAGS = getattr(subprocess, "CREATE_NO_WINDOW", 0)


def run(command, **kwargs):
    return subprocess.run(command, capture_output=True, text=True, encoding="utf-8",
                          errors="replace", creationflags=CREATE_FLAGS, **kwargs)


def copy_parser_inputs(rust):
    inputs = json.loads((RUST / "parser-inputs.json").read_bytes())["sources"]
    for name in inputs:
        src, dst = RUST / name, rust / name
        dst.parent.mkdir(parents=True, exist_ok=True)
        if src.is_dir():
            shutil.copytree(src, dst)
        else:
            shutil.copyfile(src, dst)


class ParserContentIdentityTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cargo_name = "cargo.exe" if os.name == "nt" else "cargo"
        cls.cargo = shutil.which("cargo") or str(Path.home() / ".cargo/bin" / cargo_name)
        cls.rustc = str(Path(cls.cargo).with_name("rustc.exe" if os.name == "nt" else "rustc"))
        temp = tempfile.TemporaryDirectory()
        cls.addClassCleanup(temp.cleanup)
        root = Path(temp.name)
        cls.cargo_root = root / "rust"
        copy_parser_inputs(cls.cargo_root)

        # Keep the real input list and build scripts, with tiny Rust targets that expose the digests.
        manifest = (RUST / "Cargo.toml").read_text(encoding="utf-8")
        deps = manifest.split("[workspace.dependencies]", 1)[1].split("\n[", 1)[0]
        files = {
            "rust/Cargo.toml": '''[workspace]
members = ["daily_parsers", "daily_report"]
resolver = "2"

[workspace.dependencies]''' + deps,
            "rust/daily_parsers/Cargo.toml": '''[package]
name = "daily_parsers"
version = "0.1.0"
edition = "2021"
links = "daily_parsers"

[build-dependencies]
serde.workspace = true
serde_json.workspace = true
sha2.workspace = true
''',
            "rust/daily_parsers/src/lib.rs":
                'pub const IDENTITY: &str = env!("DAILY_PARSER_IDENTITY");\n',
            "rust/daily_report/Cargo.toml": '''[package]
name = "ai-daily-report"
version = "0.1.0"
edition = "2021"

[dependencies]
daily_parsers = { path = "../daily_parsers" }

[build-dependencies]
sha2.workspace = true
''',
            "rust/daily_report/src/main.rs": '''fn main() {
    println!("{} {}", env!("AI_DAILY_REPORT_BUILD"), daily_parsers::IDENTITY);
}
''',
            "templates/daily_prompt.md": "baseline\n",
        }
        for name, content in files.items():
            path = root / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(content, encoding="utf-8")
        shutil.copyfile(RUST / "daily_report/build.rs", cls.cargo_root / "daily_report/build.rs")

        lock = run([cls.cargo, "generate-lockfile", "--offline"], cwd=cls.cargo_root)
        if lock.returncode:
            raise AssertionError(lock.stderr)
        cls.programs = {
            Path(event["manifest_path"]).parent.name: event["filenames"][0]
            for event in cls.cargo_artifacts() if "custom-build" in event["target"]["kind"]
        }
        if not {"daily_parsers", "daily_report"} <= cls.programs.keys():
            raise AssertionError(f"Missing current build scripts: {list(cls.programs)}")

    @classmethod
    def cargo_artifacts(cls):
        build = run(
            [cls.cargo, "build", "--locked", "--offline", "-p", "ai-daily-report",
             "--target-dir", str(cls.cargo_root.parent / "target"),
             "--message-format", "json-render-diagnostics"],
            cwd=cls.cargo_root,
        )
        if build.returncode:
            raise AssertionError(build.stderr)
        return [
            event for event in map(json.loads, build.stdout.splitlines())
            if event["reason"] == "compiler-artifact"
        ]

    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.rust = Path(temp.name) / "rust"
        self.rust.mkdir()
        self.env = {**os.environ, "RUSTC": self.rustc, "TARGET": "x86_64-pc-windows-msvc",
                    "PROFILE": "release", "CARGO_CFG_TARGET_FEATURE": "crt-static",
                    "CARGO_ENCODED_RUSTFLAGS": ""}
        self.env.pop("CARGO_FEATURE_OCR", None)
        copy_parser_inputs(self.rust)
        shutil.copyfile(RUST / "daily_report/build.rs", self.rust / "daily_report/build.rs")
        self.template = self.rust.parent / "templates/daily_prompt.md"
        self.template.parent.mkdir()
        self.template.write_bytes(b"baseline\n")

    def script(self, name, **overrides):
        folder = "daily_report" if name == "ai-daily-report" else name
        return run([self.programs[folder]], cwd=self.rust, timeout=30,
                   env={**self.env, "CARGO_MANIFEST_DIR": str(self.rust / folder), **overrides})

    def identity(self, **overrides):
        result = self.script("daily_parsers", **overrides)
        self.assertEqual(result.returncode, 0, result.stderr)
        digest = next(line.split("=", 2)[2] for line in result.stdout.splitlines()
                      if line.startswith("cargo:rustc-env=DAILY_PARSER_IDENTITY="))
        self.assertRegex(digest, "^[0-9a-f]{64}$")
        self.assertIn("cargo::metadata=identity=" + digest, result.stdout)
        return digest

    def engine(self, parser, **overrides):
        result = self.script("ai-daily-report", DEP_DAILY_PARSERS_IDENTITY=parser, **overrides)
        self.assertEqual(result.returncode, 0, result.stderr)
        return next(line.split("=", 2)[2] for line in result.stdout.splitlines()
                    if line.startswith("cargo:rustc-env=AI_DAILY_REPORT_BUILD="))

    def test_parser_request_budget_and_pins_invalidate(self):
        baseline = self.identity()
        for name in (
            "daily_parsers/src/text/mod.rs",
            "daily_parsers/src/office/xlsx.rs",
            "daily_parsers/src/pdf_wire.rs",
            "pdf_worker/src/reader.rs",
            "pdf_worker/src/ocr/inference.rs",
            "daily_report/src/scan/parse.rs",
            "daily_report/src/scan/config.rs",
            "daily_report/src/scan/cache/schema.sql",
            "daily_report/src/infra/fs.rs",
            "daily_report/src/infra/json.rs",
            "daily_report/src/infra/locking.rs",
            "daily_report/src/types.rs",
            "daily_report/src/run/app.rs",
            "daily_report/src/run/input.rs",
            "daily_report/src/config/schema.rs",
            "daily_report/src/config/load.rs",
            "daily_report/src/config/validate.rs",
            "daily_report/src/config.defaults.json",
            "Cargo.lock",
            "Cargo.toml",
            "build-inputs.json",
            "build_identity.rs",
            "parser-inputs.json",
            "daily_parsers/build.rs",
            "pdf_worker/Cargo.toml",
            "daily_report/Cargo.toml",
        ):
            with self.subTest(name=name):
                path = self.rust / name
                saved = path.read_bytes()
                path.write_bytes(saved + b"\n")
                self.assertNotEqual(self.identity(), baseline)
                path.write_bytes(saved)
        self.assertEqual(self.identity(), baseline)

    def test_abi_compiler_options_and_ocr_are_distinct(self):
        baseline = self.identity()
        # Python also accepts -vV, returning a different compiler identity on both platforms.
        self.assertNotEqual(self.identity(RUSTC=sys.executable), baseline)
        for key, value in (("TARGET", "other-target"), ("PROFILE", "debug"),
                           ("CARGO_CFG_TARGET_FEATURE", "sse2"),
                           ("CARGO_ENCODED_RUSTFLAGS", "-Copt-level=2"), ("CARGO_FEATURE_OCR", "1")):
            with self.subTest(key=key):
                self.assertNotEqual(self.identity(**{key: value}), baseline)

    def test_report_only_changes_and_external_build_labels_do_not_change_parser(self):
        baseline = self.identity()
        path = self.rust / "daily_report/src/publish.rs"
        path.write_bytes(b"report-only formatting change")
        self.assertEqual(self.identity(AI_DAILY_ENGINE_BUILD="foreign-build"), baseline)

    def test_missing_or_nonlocal_input_fails_closed(self):
        path = self.rust / "parser-inputs.json"
        for name in ("missing.rs", "../outside.rs", "", "/outside.rs", "C:/outside.rs",
                     "daily_report/../Cargo.toml"):
            with self.subTest(name=name):
                path.write_text(json.dumps({"schema": "ai_daily_parser_inputs_v2", "sources": [name]}), encoding="utf-8")
                self.assertNotEqual(self.script("daily_parsers").returncode, 0)

    def test_engine_attests_to_its_parser_templates_and_shared_build_source(self):
        parser = self.identity()
        baseline = self.engine(parser)
        self.assertNotEqual(self.engine("0" * 64), baseline)
        for path in (self.template, self.rust / "build_identity.rs"):
            with self.subTest(path=path.name):
                original = path.read_bytes()
                path.write_bytes(original + b"\n")
                self.assertNotEqual(self.engine(parser), baseline)
                path.write_bytes(original)
        self.assertEqual(self.engine(parser), baseline)

    def test_only_parser_excludes_reviewed_standalone_test_files(self) -> None:
        # Rust 架构测试从实际模块声明核对排除清单，这里逐项检查构建脚本的行为。
        manifest = json.loads((RUST / "parser-inputs.json").read_text(encoding="utf-8"))
        excluded = manifest["excluded_files"]
        self.assertTrue(excluded)
        root = self.rust.resolve(strict=True)

        parser = self.identity()
        engine = self.engine(parser)
        for name in excluded:
            with self.subTest(name=name):
                path = (root / name).resolve(strict=True)
                self.assertTrue(path.is_relative_to(root))
                self.assertEqual(path.name, "tests.rs")
                saved = path.read_bytes()
                try:
                    path.write_bytes(saved + b"// test-only change\n")
                    self.assertEqual(self.identity(), parser)
                    self.assertEqual(self.engine(parser) != engine, name.startswith("daily_report/"))
                finally:
                    path.write_bytes(saved)
        inline = self.rust / "daily_report/src/scan/config.rs"
        # 私有副本模拟回退到内联声明。混合源码始终按整份文件计算身份。
        source = b"fn production() {}\n#[cfg(test)]\nmod tests {}\n"
        inline.write_bytes(source)
        mixed = self.identity()
        mixed_engine = self.engine(mixed)
        inline.write_bytes(source.replace(b"mod tests {}", b"mod tests { /* retained */ }", 1))
        self.assertNotEqual(self.identity(), mixed)
        self.assertNotEqual(self.engine(mixed), mixed_engine)

    def test_hash_uses_relative_names_sorted_children_and_raw_length_frames(self):
        parser = "1" * 64
        files = {
            "rust/Cargo.lock": b"",
            "rust/build_identity.rs": b"helper",
            "rust/daily_report/Cargo.toml": b"manifest",
            "rust/daily_report/build.rs": b"script",
            "rust/daily_report/src/B.rs": b"uppercase",
            "rust/daily_report/src/a/nested.rs": b"\x00\xff\r\n",
            "rust/daily_report/src/z.rs": bytes(range(256)),
            "templates/模板 1.md": b"\n\x00",
        }
        expected = hashlib.sha256(parser.encode("ascii"))
        for name, data in files.items():
            expected.update(name.encode("utf-8") + b"\0" + len(data).to_bytes(8, "little") + data)
        for label, entries in (("tree one", files.items()), ("tree two", reversed(files.items()))):
            tree = self.rust.parent / label
            for name, data in entries:
                path = tree / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(data)
            result = self.engine(parser, CARGO_MANIFEST_DIR=str(tree / "rust/daily_report"))
            self.assertEqual(result, expected.hexdigest())

    def assert_redirect_rejected(self, package, link, **overrides):
        result = self.script(package, DEP_DAILY_PARSERS_IDENTITY="0" * 64, **overrides)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("redirected build input: " + str(link), result.stderr)
        self.assertNotIn("cargo:rerun-if-changed=" + str(link) + os.sep, result.stdout)

    def symlink(self, path, target):
        try:
            path.symlink_to(target, target_is_directory=target.is_dir())
        except OSError as error:
            if getattr(error, "winerror", None) == 1314:
                self.skipTest("Windows account lacks symbolic-link privileges")
            raise
        self.addCleanup(path.unlink)

    def test_file_symlink_is_rejected_including_at_an_excluded_path(self):
        link = self.rust / "daily_report/src/scan/tests.rs"
        link.unlink()
        self.symlink(link, self.template)
        for package in ("daily_parsers", "ai-daily-report"):
            self.assert_redirect_rejected(package, link)

    def test_directory_symlink_is_rejected_before_descent(self):
        link = self.rust / "daily_report/src/scan/redirect"
        self.symlink(link, self.template.parent)
        for package in ("daily_parsers", "ai-daily-report"):
            self.assert_redirect_rejected(package, link)

    def test_manifest_symlink_is_rejected_before_decoding(self):
        link = self.rust / "parser-inputs.json"
        link.unlink()
        self.symlink(link, self.template)
        self.assert_redirect_rejected("daily_parsers", link)

    @unittest.skipUnless(os.name == "nt", "Windows junctions")
    def test_junctions_are_rejected_in_source_walks_and_explicit_ancestors(self):
        alternate = self.rust.parent / "linked workspace"
        alternate.mkdir()
        nested = self.rust / "daily_report/src/scan/redirect"
        ancestor = alternate / "rust"
        for link, target in ((nested, self.template.parent), (ancestor, self.rust)):
            result = run([os.environ["COMSPEC"], "/d", "/c", "mklink", "/J", str(link), str(target)])
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.addCleanup(link.rmdir)
        for package, folder in (("daily_parsers", "daily_parsers"), ("ai-daily-report", "daily_report")):
            self.assert_redirect_rejected(package, nested)
            self.assert_redirect_rejected(package, ancestor, CARGO_MANIFEST_DIR=str(ancestor / folder))

    @unittest.skipUnless(hasattr(os, "mkfifo"), "POSIX special files")
    def test_nonregular_file_fails_before_read(self):
        fifo = self.rust / "daily_report/src/scan/pipe"
        os.mkfifo(fifo)
        for package in ("daily_parsers", "ai-daily-report"):
            result = self.script(package, DEP_DAILY_PARSERS_IDENTITY="0" * 64)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("expected ordinary file or directory: " + str(fifo), result.stderr)

    def test_cargo_incremental_input_changes(self) -> None:
        def identities() -> tuple[str, str]:
            executable = next(
                event["executable"] for event in self.cargo_artifacts()
                if event["target"]["name"] == "ai-daily-report" and event["executable"]
            )
            result = run([executable], cwd=self.cargo_root)
            self.assertEqual(result.returncode, 0, result.stderr)
            engine, parser = result.stdout.split()
            self.assertRegex(engine, "^[0-9a-f]{64}$")
            self.assertRegex(parser, "^[0-9a-f]{64}$")
            return engine, parser

        extra_inputs = (
            (self.cargo_root / "daily_report/src/fixture/unused.rs", False),
            (self.cargo_root.parent / "templates/fixture/unused.md", False),
            (self.cargo_root / "pdf_worker/src/fixture/tests.rs", True),
        )
        for path, _ in extra_inputs:
            path.parent.mkdir(exist_ok=True)
        baseline = identities()
        baseline_engine, baseline_parser = baseline

        for path, parser_input in extra_inputs:
            with self.subTest(path=path):
                path.write_text("// unreferenced fixture\n", encoding="utf-8")
                try:
                    engine, parser = identities()
                    self.assertNotEqual(engine, baseline_engine)
                    self.assertEqual(parser != baseline_parser, parser_input)
                finally:
                    path.unlink()
                self.assertEqual(identities(), baseline)

        for name, engine_changes, parser_changes in (
            ("daily_report/src/run/input.rs", True, True),
            ("build_identity.rs", True, True),
            ("daily_report/src/scan/config.rs", True, True),
            ("daily_report/src/scan/allocation/tests.rs", True, False),
            ("daily_report/src/scan/config/tests.rs", True, False),
            ("daily_report/src/scan/tests.rs", True, False),
            ("daily_parsers/src/text/tests.rs", False, False),
            ("pdf_worker/src/excerpt/tests.rs", False, False),
        ):
            with self.subTest(name=name):
                path = self.cargo_root / name
                original = path.read_bytes()
                path.write_bytes(original + b"\n")
                try:
                    engine, parser = identities()
                    self.assertEqual(engine != baseline_engine, engine_changes)
                    self.assertEqual(parser != baseline_parser, parser_changes)
                finally:
                    path.write_bytes(original)
                self.assertEqual(identities(), baseline)


if __name__ == "__main__":
    unittest.main()
