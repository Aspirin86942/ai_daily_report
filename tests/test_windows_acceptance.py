"""Check Windows acceptance prerequisites with synthetic packages only."""

import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

if __package__:
    from . import windows_kernel_v2_recovery as recovery
else:
    import windows_kernel_v2_recovery as recovery


def sha256(data):
    return hashlib.sha256(data).hexdigest()


def write_manifest(directory, info):
    raw = json.dumps(info).encode("utf-8-sig")
    (directory / "manifest.json").write_bytes(raw)
    return sha256(raw)


class PackageTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name).resolve()
        self.previous = self.root / "previous"
        self.candidate = self.root / "candidate"
        self.old_info, self.old_sha = self.bundle(self.previous)
        self.info, self.expected = self.bundle(self.candidate, candidate=True)

    def bundle(self, directory, *, candidate=False):
        (directory / "templates").mkdir(parents=True)
        rows = []
        for name in (recovery.MAIN, "templates/daily.md"):
            data = f"synthetic {directory.name} {name}".encode()
            (directory / name).write_bytes(data)
            rows.append({"path": name, "size": len(data), "sha256": sha256(data)})
        info = {"target": "x86_64-pc-windows-msvc", "engine_build": directory.name,
                "pdf_worker_protocol": 3, "files": rows}
        if candidate:
            info.update(schema_version="ai_daily_rust_release_v2", ocr_enabled=False,
                        git_commit="synthetic", source_dirty=False, worker_protocol=1)
        return info, write_manifest(directory, info)

    def test_historical_and_candidate_metadata(self):
        for directory, info, expected, candidate in (
            (self.previous, self.old_info, self.old_sha, False),
            (self.candidate, self.info, self.expected, True),
        ):
            with self.subTest(package=directory.name):
                result = recovery.verify_package(directory, expected, candidate=candidate)
                self.assertEqual(result, {
                    "directory": str(directory), "manifest_sha256": expected, "file_count": 2,
                    "commit": "synthetic" if candidate else None, "engine": directory.name,
                    "worker_protocol": 1 if candidate else 3, "source_dirty": False if candidate else None,
                    "files": {row["path"]: row["sha256"] for row in info["files"]},
                })

    def test_recovery_receipt_needs_no_baseline_code(self):
        baseline = self.root / "baseline/history.json"
        baseline.parent.mkdir()
        baseline.write_bytes(b"{}")
        output = self.root / "output"
        with (
            patch.object(recovery, "OLD_MANIFEST", self.old_sha),
            patch.object(recovery, "model_fixture", side_effect=RuntimeError("stop before server")),
        ):
            with self.assertRaisesRegex(RuntimeError, "stop before server"):
                recovery.verify(self.previous, self.candidate, output, baseline,
                                self.root / "reports", self.expected)
        receipt = json.loads((output / "receipt.json").read_bytes())
        self.assertEqual(receipt["status"], "failed")
        self.assertEqual(receipt["old_manifest_sha256"], self.old_sha)
        self.assertEqual(receipt["candidate_manifest_sha256"], self.expected)
        self.assertEqual(receipt["old_executable_sha256"], self.old_info["files"][0]["sha256"])
        self.assertEqual(receipt["new_executable_sha256"], self.info["files"][0]["sha256"])
        self.assertEqual(receipt["commands"], [])

    def test_recovery_rejects_ocr_candidate_before_creating_output(self):
        expected = write_manifest(self.candidate, self.info | {"ocr_enabled": True})
        output = self.root / "output"
        with (
            patch.object(recovery, "OLD_MANIFEST", self.old_sha),
            patch.object(recovery, "model_fixture") as fixture,
            self.assertRaisesRegex(AssertionError, "OCR disabled"),
        ):
            recovery.verify(self.previous, self.candidate, output, self.root / "baseline/history.json",
                            self.root / "reports", expected)
        fixture.assert_not_called()
        self.assertFalse(output.exists())

    def test_tampered_manifest_rejected_before_parsing(self):
        (self.previous / "manifest.json").write_bytes(b"invalid")
        with self.assertRaisesRegex(AssertionError, "Manifest SHA-256 mismatch"):
            recovery.verify_package(self.previous, self.old_sha)

    def test_rejects_invalid_target_candidate_settings_and_file_entries(self):
        main, template = self.info["files"]
        for change in (
            {"target": "other"}, {"schema_version": "old"}, {"ocr_enabled": True}, {"ocr_enabled": 0},
            {"files": [main, template, template]}, {"files": [main]},
            {"files": [main, dict(template, size=template["size"] + 1)]},
        ):
            with self.subTest(change=change), self.assertRaises(AssertionError):
                expected = write_manifest(self.candidate, self.info | change)
                recovery.verify_package(self.candidate, expected, candidate=True)

    def test_manifest_cannot_redirect_hashing_outside_the_package(self):
        outside = dict(self.old_info["files"][1], path="../previous/templates/daily.md")
        expected = write_manifest(self.candidate, self.info | {"files": [outside, *self.info["files"]]})
        with patch.object(recovery, "digest") as digest, self.assertRaisesRegex(AssertionError, "previous"):
            recovery.verify_package(self.candidate, expected, candidate=True)
        digest.assert_not_called()

    def test_file_added_during_last_digest_is_rejected(self):
        digest = recovery.digest

        def add_unlisted_file(path):
            checksum = digest(path)
            if path.name == "daily.md":
                path.with_name("unlisted.md").write_bytes(b"late addition")
            return checksum

        for directory, expected, candidate in (
            (self.previous, self.old_sha, False),
            (self.candidate, self.expected, True),
        ):
            with self.subTest(package=directory.name), patch.object(recovery, "digest", add_unlisted_file):
                with self.assertRaises(AssertionError) as failure:
                    recovery.verify_package(directory, expected, candidate=candidate)
                self.assertTrue((directory / "templates/unlisted.md").is_file())
                self.assertEqual(failure.exception.args, (directory,))

    def test_candidate_checks_file_hash_then_inventory_then_schema_then_ocr(self):
        main = self.info["files"][0]
        invalid = self.info | {"schema_version": "old", "ocr_enabled": True}
        for change, first_error in (
            ({"files": [dict(main, sha256="0" * 64)]}, recovery.MAIN),
            ({"files": [main]}, self.candidate),
            ({}, "Invalid candidate schema"),
            ({"schema_version": self.info["schema_version"]}, "Candidate must have OCR disabled"),
        ):
            with self.subTest(first_error=first_error):
                expected = write_manifest(self.candidate, invalid | change)
                with self.assertRaises(AssertionError) as failure:
                    recovery.verify_package(self.candidate, expected, candidate=True)
                self.assertEqual(failure.exception.args, (first_error,))

    def test_same_size_tampering_and_missing_file(self):
        path = self.candidate / "templates/daily.md"
        path.write_bytes(b"x" * path.stat().st_size)
        with self.assertRaisesRegex(AssertionError, "templates/daily.md"):
            recovery.verify_package(self.candidate, self.expected, candidate=True)
        path.rename(self.root / "removed.md")
        with self.assertRaises(FileNotFoundError) as missing:
            recovery.verify_package(self.candidate, self.expected, candidate=True)
        self.assertEqual(Path(missing.exception.filename), path)


class AssertionModeTests(unittest.TestCase):
    def test_optimization_fails_before_importing_ocr_dependencies_or_parsing_arguments(self):
        scripts = ("windows_kernel_v2_recovery.py", "windows_pdf_ocr_acceptance.py")
        environment = {key: os.environ[key] for key in ("SystemRoot", "WINDIR") if key in os.environ}
        with tempfile.TemporaryDirectory() as directory:
            for name in scripts:
                script = Path(__file__).resolve().with_name(name)
                for flags, settings in ((["-O"], {}), (["-OO"], {}), ([], {"PYTHONOPTIMIZE": "1"})):
                    with self.subTest(script=name, flags=flags, settings=settings):
                        result = subprocess.run(
                            [sys.executable, "-B", "-S", *flags, str(script), "--help"],
                            cwd=directory, env=environment | settings, capture_output=True, timeout=15,
                            creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
                        )
                        self.assertEqual(result.returncode, 1, result.stderr)
                        self.assertIn(b"Python optimization disables acceptance assertions", result.stderr)
                        self.assertIn(b"-O", result.stderr)
                        self.assertIn(b"PYTHONOPTIMIZE", result.stderr)
                        self.assertEqual(result.stdout, b"")
                        self.assertEqual(list(Path(directory).iterdir()), [])


if __name__ == "__main__":
    unittest.main()
