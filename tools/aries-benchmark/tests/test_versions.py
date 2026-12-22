from __future__ import annotations

import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from aries_benchmark.targets import collect_target_binaries
from aries_benchmark.versions import collect_versions


class VersionsTests(unittest.TestCase):
    def test_collect_versions_uses_aries_dash_version(self) -> None:
        commands: list[list[str]] = []

        def run(command: list[str], timeout: float = 5.0) -> str:
            del timeout
            commands.append(command)
            return "aries-engine 1.0.2"

        with tempfile.TemporaryDirectory() as temp_dir:
            binary = Path(temp_dir) / "aries-engine"
            binary.write_bytes(b"test binary")
            with patch("aries_benchmark.versions._run", side_effect=run):
                versions = collect_versions(binary)

        self.assertIn([str(binary), "--version"], commands)
        self.assertNotIn([str(binary), "version"], commands)
        self.assertEqual(versions["aries-engine"]["version"], "aries-engine 1.0.2")

    def test_target_metadata_uses_aries_dash_version(self) -> None:
        aries-engine = Path("/tmp/test-aries-engine")

        with (
            patch("aries_benchmark.targets.aries_binary", return_value=aries-engine),
            patch("aries_benchmark.targets.lightpanda_binary", return_value=None),
            patch("aries_benchmark.targets.chrome_binary", return_value=None),
            patch("aries_benchmark.targets.obscura_binary", return_value=None),
            patch(
                "aries_benchmark.targets._binary_info",
                side_effect=lambda path, args: {"path": path, "version_args": args},
            ) as binary_info,
        ):
            targets = collect_target_binaries()

        self.assertEqual(binary_info.call_args_list[0].args, (aries-engine, ("--version",)))
        self.assertEqual(targets["aries-engine"]["version_args"], ("--version",))


if __name__ == "__main__":
    unittest.main()
