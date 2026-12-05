"""Exercise build identities and Cargo invalidation on private, disposable inputs."""
import json
import os
from pathlib import Path
import shutil
import subprocess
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

    def script(self, name, **overrides):
        folder = "daily_report" if name == "ai-daily-report" else name
        return run([self.programs[folder]], cwd=self.rust,
                   env={**self.env, "CARGO_MANIFEST_DIR": str(self.rust / folder), **overrides})

    def identity(self, **overrides):
        result = self.script("daily_parsers", **overrides)
        self.assertEqual(result.returncode, 0, result.stderr)
        digest = next(line.split("=", 2)[2] for line in result.stdout.splitlines()
                      if line.startswith("cargo:rustc-env=DAILY_PARSER_IDENTITY="))
        self.assertRegex(digest, "^[0-9a-f]{64}$")
        self.assertIn("cargo::metadata=identity=" + digest, result.stdout)
        return digest

    def test_parser_request_budget_and_pins_invalidate(self):
        baseline = self.identity()
        for name in (
            "daily_parsers/src/text/mod.rs",
            "daily_parsers/src/office/xlsx.rs",
            "daily_parsers/src/pdf_wire.rs",
            "pdf_worker/src/reader.rs",
            "daily_report/src/scan/parse.rs",
            "daily_report/src/scan/config.rs",
            "daily_report/src/scan/cache/schema.sql",
            "daily_report/src/infra/fs.rs",
            "daily_report/src/infra/json.rs",
            "daily_report/src/infra/locking.rs",
            "daily_report/src/types.rs",
            "daily_report/src/run/app.rs",
            "daily_report/src/config/schema.rs",
            "daily_report/src/config/load.rs",
            "daily_report/src/config/validate.rs",
            "daily_report/src/config.defaults.json",
            "Cargo.lock",
            "build-inputs.json",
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
        for name in ("missing.rs", "../outside.rs"):
            with self.subTest(name=name):
                path.write_text(json.dumps({"schema": "ai_daily_parser_inputs_v2", "sources": [name]}), encoding="utf-8")
                self.assertNotEqual(self.script("daily_parsers").returncode, 0)

    def test_engine_attests_to_its_parser_and_template_bytes(self):
        template = self.rust.parent / "templates/daily_prompt.md"
        template.parent.mkdir()
        template.write_text("one", encoding="utf-8")
        shutil.copyfile(RUST / "daily_report/build.rs", self.rust / "daily_report/build.rs")
        def engine(parser):
            result = self.script("ai-daily-report", DEP_DAILY_PARSERS_IDENTITY=parser)
            self.assertEqual(result.returncode, 0, result.stderr)
            return next(line for line in result.stdout.splitlines()
                        if line.startswith("cargo:rustc-env=AI_DAILY_REPORT_BUILD="))
        parser = self.identity()
        baseline = engine(parser)
        self.assertNotEqual(engine("0" * 64), baseline)
        template.write_text("two", encoding="utf-8")
        self.assertNotEqual(engine(parser), baseline)

    def test_cargo_incremental_input_changes(self):
        def identities():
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
            self.cargo_root / "daily_report/src/fixture/unused.rs",
            self.cargo_root.parent / "templates/fixture/unused.md",
        )
        for path in extra_inputs:
            path.parent.mkdir(exist_ok=True)
        baseline = identities()
        baseline_engine, baseline_parser = baseline

        for path in extra_inputs:
            with self.subTest(path=path.name):
                path.write_text("// unreferenced fixture\n", encoding="utf-8")
                try:
                    engine, parser = identities()
                    self.assertNotEqual(engine, baseline_engine)
                    self.assertEqual(parser, baseline_parser)
                finally:
                    path.unlink()
                self.assertEqual(identities(), baseline)

        scan = self.cargo_root / "daily_report/src/scan/config.rs"
        original = scan.read_bytes()
        scan.write_bytes(original + b"\n")
        try:
            engine, parser = identities()
            self.assertNotEqual(engine, baseline_engine)
            self.assertNotEqual(parser, baseline_parser)
        finally:
            scan.write_bytes(original)
        self.assertEqual(identities(), baseline)


if __name__ == "__main__":
    unittest.main()
