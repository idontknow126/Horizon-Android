"""PR-A: the engine-data unpack is gated on a versionCode stamp.

`android_main` must not recopy `engine-data.zip` from APK assets on every
process start: the copy happens only when the destination is missing or the
`engine-data.stamp` versionCode does not match the running APK. Copy failure
stays non-fatal (the launcher's "missing engine data" gate self-heals), and no
shader, protocol, Cargo-manifest, or world-format path is touched.
"""

import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def _strip_comments_and_strings(source: str) -> str:
    token_re = re.compile(
        r"//[^\n]*|"
        r"/\*[\s\S]*?\*/|"
        r'(?<![a-zA-Z0-9_])b?"(?:\\[\s\S]|[^"\\])*"'
    )
    return token_re.sub(" ", source)


class AndroidStartupStampTests(unittest.TestCase):
    def setUp(self) -> None:
        self.android_main = _strip_comments_and_strings(
            (ROOT / "crates/horizon-client/src/android_main.rs").read_text(encoding="utf-8")
        )
        self.engine_data = _strip_comments_and_strings(
            (ROOT / "crates/horizon-client/src/android/engine_data.rs").read_text(encoding="utf-8")
        )
        self.lib_rs = (ROOT / "crates/horizon-client/src/lib.rs").read_text(encoding="utf-8")

    def test_android_main_uses_the_gated_unpack(self) -> None:
        # The unconditional inline copy is gone; the gated helper replaces it.
        self.assertNotIn('engine-data.partial', self.android_main)
        self.assertIn("engine_data::unpack(", self.android_main)
        self.assertIn("engine_data::version_code()", self.android_main)

    def test_unpack_skip_keys_on_destination_and_stamp_match(self) -> None:
        # Existence check and stamp comparison both gate the Keep plan.
        self.assertIn("is_file()", self.engine_data)
        self.assertRegex(
            self.engine_data,
            r"Some\s*\(\s*stored\s*\)\s*if\s+stored\s*==\s*code\s*=>\s*EngineDataPlan\s*:\s*:\s*Keep",
        )
        # An unavailable version code never skips.
        self.assertRegex(
            self.engine_data,
            r"let\s+Some\s*\(\s*code\s*\)\s*=\s*version_code\s+else\s*\{\s*return\s+EngineDataPlan\s*:\s*:\s*Recopy",
        )

    def test_stamp_is_written_only_after_a_successful_rename(self) -> None:
        rename = self.engine_data.index("std::fs::rename")
        stamp_write = self.engine_data.index("std::fs::write")
        self.assertLess(rename, stamp_write, "the stamp must follow the atomic rename")

    def test_engine_data_module_exists_with_host_tests(self) -> None:
        self.assertIn('#[path = "android/engine_data.rs"]', self.lib_rs)
        self.assertIn("mod android_engine_data_tests;", self.lib_rs)
        module = (ROOT / "crates/horizon-client/src/android/engine_data.rs").read_text(
            encoding="utf-8"
        )
        self.assertIn("#[cfg(test)]", module)
        self.assertIn("fn first_run_without_a_stamp_recopies_and_writes_it", module)
        self.assertIn("fn a_stale_stamp_after_an_apk_update_recopies", module)


if __name__ == "__main__":
    unittest.main()
