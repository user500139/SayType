import base64
import http.client
import io
import json
import os
from pathlib import Path
import runpy
import sys
import tempfile
import unittest
from unittest.mock import Mock, patch

from test_local_gpt_audio import wav_file


SCRIPT = Path(__file__).with_name("local_gpt_audio.py")
FIXTURE_KEY = "sk-or-test-only"


class OpenRouterMimoTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        home = Path(directory.name)
        key_file = home / "Library" / "Application Support" / "LocalGPT" / "openrouter-api-key"
        key_file.parent.mkdir(parents=True)
        key_file.write_text(FIXTURE_KEY + "\n", encoding="ascii")

        for override in (
            patch.dict(os.environ, {"HOME": str(home)}, clear=True),
            patch.object(Path, "home", return_value=home),
            patch.object(sys, "platform", "darwin"),
            patch.object(http.client, "HTTPConnection", side_effect=AssertionError("unexpected HTTP")),
        ):
            override.start()
            self.addCleanup(override.stop)
        https = patch.object(http.client, "HTTPSConnection")
        self.connect = https.start()
        self.addCleanup(https.stop)

    def invoke(self, wav, status, body):
        response = self.connect.return_value.getresponse.return_value
        response.status = status
        response.read.side_effect = io.BytesIO(body).read
        output = io.BytesIO()
        errors = io.BytesIO()
        with patch.object(sys, "argv", [str(SCRIPT), "--openrouter-mimo"]), \
                patch.object(sys, "stdin", Mock(buffer=io.BytesIO(wav))), \
                patch.object(sys, "stdout", Mock(buffer=output)), \
                patch.object(sys, "stderr", Mock(buffer=errors)), self.assertRaises(SystemExit) as exit_status:
            runpy.run_path(str(SCRIPT), run_name="__main__")
        return exit_status.exception.code, output.getvalue(), errors.getvalue().decode("utf-8")

    def test_command_transcribes_wav_with_mimo(self):
        wav = wav_file()
        transcript = "明天下午 review。"
        completion = {"choices": [{"finish_reason": "stop", "message": {"content": transcript}}]}
        code, output, errors = self.invoke(wav, 200, json.dumps(completion).encode())
        self.assertEqual((code, json.loads(output), errors), (0, {"text": transcript}, ""))
        self.connect.assert_called_once()
        self.assertEqual(self.connect.call_args.args[0], "openrouter.ai")
        request = self.connect.return_value.request
        request.assert_called_once()
        args, kwargs = request.call_args
        fields = dict(zip(("method", "url", "body", "headers"), args), **kwargs)
        self.assertEqual((fields["method"], fields["url"]), ("POST", "/api/v1/chat/completions"))
        headers = fields["headers"]
        self.assertEqual(headers["Authorization"], "Bearer " + FIXTURE_KEY)
        self.assertEqual(headers["Content-Type"], "application/json")
        payload = json.loads(fields["body"])
        self.assertEqual(payload["model"], "xiaomi/mimo-v2.6-flash")
        self.assertEqual(payload["modalities"], ["text"])
        self.assertIs(payload["reasoning"]["enabled"], False)
        message, = payload["messages"]
        self.assertEqual(message["role"], "user")
        audio, instructions = message["content"]
        self.assertEqual(audio["type"], "input_audio")
        self.assertEqual(audio["input_audio"]["format"], "wav")
        self.assertEqual(base64.b64decode(audio["input_audio"]["data"], validate=True), wav)
        self.assertEqual(instructions["type"], "text")
        self.assertTrue(instructions["text"].strip())

    def test_command_reports_failures_without_returning_private_data(self):
        upstream_error = {"error": {"message": "private error details " + FIXTURE_KEY}}
        partial = {"finish_reason": "length", "message": {
            "content": "private transcript", "reasoning": "private model reasoning",
        }}
        for case, status, body in [
            ("unauthorized", 401, json.dumps(upstream_error).encode()),
            ("empty response", 200, b""),
            ("truncated", 200, json.dumps({"choices": [partial]}).encode()),
        ]:
            with self.subTest(case=case):
                code, output, errors = self.invoke(wav_file(), status, body)
                self.assertNotEqual(code, 0)
                self.assertEqual(output, b"")
                self.assertTrue(errors.strip())
                if status == 401:
                    self.assertIn("401", errors)
                self.assertNotIn(FIXTURE_KEY, errors)
                self.assertNotIn("private", errors)


if __name__ == "__main__":
    unittest.main()
