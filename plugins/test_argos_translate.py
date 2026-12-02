import json
from pathlib import Path
import subprocess
import sys
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

import argos_translate


class LocalTranslationTest(unittest.TestCase):
    def test_routes_text_to_the_configured_local_language_pair(self):
        route = SimpleNamespace(translate=Mock(return_value="Hello.\nSee you tomorrow."))
        target = object()
        source = SimpleNamespace(get_translation=Mock(return_value=route))
        engine = SimpleNamespace(get_language_from_code=Mock(side_effect=[source, target]))
        with patch.dict(sys.modules, {"argostranslate": SimpleNamespace(translate=engine)}):
            out = argos_translate.translate({"version": 1, "text": "你好。\n明天见。", "source_language": "zh", "target_language": "en"})
        self.assertEqual(out, {"text": "Hello.\nSee you tomorrow."})
        self.assertEqual([c.args for c in engine.get_language_from_code.call_args_list], [("zh",), ("en",)])
        source.get_translation.assert_called_once_with(target)
        route.translate.assert_called_once_with("你好。\n明天见。")

    def test_cli_protocol_and_failure_exit_without_a_model(self):
        script = Path(argos_translate.__file__)
        for source, ok in [("en", True), ("auto", False)]:
            request = {"version": 1, "text": "Keep this text.", "source_language": source, "target_language": "en"}
            output = subprocess.run([sys.executable, str(script)], input=json.dumps(request).encode(), capture_output=True, timeout=5)
            if ok:
                self.assertEqual(output.returncode, 0)
                self.assertEqual(json.loads(output.stdout), {"text": "Keep this text."})
            else:
                self.assertNotEqual(output.returncode, 0)
                self.assertEqual(output.stdout, b"")
                self.assertIn(b"source_language", output.stderr)

    def test_rejects_invalid_version_and_non_string_text(self):
        for version, text in [(2, "hello"), (True, "hello"), (1, None)]:
            with self.assertRaises(ValueError):
                argos_translate.translate({"version": version, "text": text, "source_language": "zh", "target_language": "en"})


if __name__ == "__main__":
    unittest.main()
