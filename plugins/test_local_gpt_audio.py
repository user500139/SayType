import base64
from contextlib import contextmanager
from http.client import HTTPConnection
from http.server import BaseHTTPRequestHandler, HTTPServer
import io
import json
import os
from pathlib import Path
import struct
import sys
import tempfile
import threading
import unittest
from unittest.mock import Mock, patch

import local_gpt_audio as plugin


def chunk(kind, data):
    return kind + struct.pack("<I", len(data)) + data + b"\0" * (len(data) % 2)


def wav_file(pcm=b"\x03\x00\x00\x00", bits=16):
    fmt = struct.pack("<HHIIHH", 1, 1, 16000, 32000, 2, bits)
    body = b"WAVE" + chunk(b"fmt ", fmt) + chunk(b"JUNK", b"abc") + chunk(b"data", pcm)
    return b"RIFF" + struct.pack("<I", len(body)) + body


def invoke(wav):
    output = io.BytesIO()
    errors = io.BytesIO()
    with patch.object(sys, "stdin", Mock(buffer=io.BytesIO(wav))), \
            patch.object(sys, "stdout", Mock(buffer=output)), \
            patch.object(sys, "stderr", Mock(buffer=errors)):
        status = plugin.main()
    return status, output.getvalue(), errors.getvalue().decode()


@contextmanager
def local_service(status, body):
    requests = []

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_POST(self):
            received = self.rfile.read(int(self.headers["Content-Length"]))
            requests.append((self.path, self.headers, json.loads(received)))
            self.send_response(status)
            if status == 307:
                self.send_header("Location", "http://example.invalid/private-redirect")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    with HTTPServer(("127.0.0.1", 0), Handler) as server:
        thread = threading.Thread(target=server.serve_forever, args=(0.01,), daemon=True)
        thread.start()
        try:
            def connect(host, port, *, timeout):
                assert (host, port, timeout) == ("127.0.0.1", 18765, 50)
                return HTTPConnection(*server.server_address, timeout=timeout)

            with patch.object(plugin.http.client, "HTTPConnection", side_effect=connect), \
                    patch.object(plugin, "local_token", return_value="fixture-bearer"):
                yield requests
        finally:
            server.shutdown()
            thread.join()


class LocalAudioTests(unittest.TestCase):
    def test_audio_request_round_trip(self):
        utterance = "明天 9 点，review 一下。"
        response = {"choices": [{"finish_reason": "stop", "message": {"content": utterance}}]}
        audio = wav_file()
        with local_service(200, json.dumps(response).encode()) as requests:
            status, output, errors = invoke(audio)
        self.assertEqual((status, errors), (0, ""))
        self.assertEqual(json.loads(output.decode("utf-8")), {"text": utterance})
        (path, headers, request), = requests
        self.assertEqual(path, "/v1/chat/completions")
        self.assertEqual(headers["Authorization"], "Bearer fixture-bearer")
        self.assertEqual(headers["Content-Type"], "application/json")
        self.assertEqual(request["model"], "gpt-audio-1.5")
        self.assertEqual(request["modalities"], ["text"])
        message, = request["messages"]
        self.assertEqual(message["role"], "user")
        instructions, attachment = message["content"]
        self.assertIn("Transcribe", instructions["text"])
        self.assertEqual(attachment["type"], "input_audio")
        self.assertEqual(attachment["input_audio"]["format"], "wav")
        self.assertEqual(base64.b64decode(attachment["input_audio"]["data"], validate=True), audio)

    def test_digital_silence_skips_auth_and_network(self):
        for data in (b"", b"\0" * 64000):
            with self.subTest(size=len(data)), patch.object(plugin, "transcribe") as api:
                status, output, errors = invoke(wav_file(data))
                self.assertEqual((status, json.loads(output), errors), (0, {"text": ""}, ""))
                api.assert_not_called()

    def test_invalid_audio_is_rejected_before_network(self):
        audio = wav_file()
        invalid = [b"no WAV", audio[:-1], wav_file(bits=12), wav_file(b"\x02"),
                   audio[:4] + struct.pack("<I", len(audio) - 7) + audio[8:] + b"?"]
        for value in invalid:
            with self.subTest(value=value), patch.object(plugin, "transcribe") as api:
                status, output, errors = invoke(value)
                self.assertEqual((status, output), (1, b""))
                self.assertTrue(errors)
                api.assert_not_called()

    def test_input_limit_fits_server_and_rejects_oversize(self):
        base64_size = 4 * ((plugin.MAX_WAV + 2) // 3)
        self.assertLessEqual(base64_size + len(plugin.request_body(b"")), plugin.MAX_JSON)
        audio = wav_file()
        with patch.object(plugin, "MAX_WAV", len(audio) - 1), patch.object(plugin, "transcribe") as api:
            status, output, errors = invoke(audio)
        self.assertEqual((status, output), (1, b""))
        self.assertIn("分段", errors)
        api.assert_not_called()

    def test_errors_only_show_safe_status_and_ignore_redirects(self):
        for status, body, expected in [
            (502, b'{"error":{"message":"https://secret.invalid/TOKEN","upstream_status":401}}', "401"),
            (307, b"fixture-bearer upstream URL", "307"),
            (403, b'{"error":{"upstream_status":"fixture-bearer"}}', "403"),
            (503, b'{"error":{"code":"openai_api_key_unavailable","message":"TOKEN"}}', "配置 OpenAI API 密钥"),
            (502, b'{"error":{"code":"credit_balance_exhausted","upstream_status":429,"message":"TOKEN"}}',
             "上游 HTTP 429） OpenAI API 项目余额已用完。"),
        ]:
            with self.subTest(status=status), local_service(status, body) as requests:
                code, output, errors = invoke(wav_file())
                self.assertEqual(len(requests), 1)
                self.assertEqual((code, output), (1, b""))
                self.assertIn(str(status), errors)
                self.assertIn(expected, errors)
                for secret in ("https:", "secret", "TOKEN", "example", "fixture-bearer"):
                    self.assertNotIn(secret, errors)

    def test_invalid_or_partial_model_output_never_reaches_saytype(self):
        responses = [b'{"choices":[]}', b'{"choices":[{"message":{"content":3}}]}',
                     b"invalid json", b'{"choices":[{"message":{"content":"\\ud800"}}]}',
                     b'{"choices":[{"finish_reason":"length","message":{"content":"partial"}}]}',
                     b'{"choices":[{"message":{"refusal":"private reason","content":""}}]}']
        for body in responses:
            with self.subTest(body=body), local_service(200, body):
                status, output, errors = invoke(wav_file())
                self.assertEqual((status, output), (1, b""))
                self.assertTrue(errors)
                self.assertNotIn("partial", errors)
                self.assertNotIn("private reason", errors)

    def test_response_limit_and_timeouts(self):
        with patch.object(plugin, "MAX_RESPONSE", 32), local_service(200, b"private" * 12):
            status, output, errors = invoke(wav_file())
            self.assertEqual((status, output), (1, b""))
            self.assertNotIn("private", errors)
        with patch.object(plugin, "local_token", return_value="fixture"), \
                patch.object(plugin.http.client, "HTTPConnection") as connection:
            connection.return_value.request.side_effect = TimeoutError("private URL")
            status, output, errors = invoke(wav_file())
            self.assertEqual((status, output), (1, b""))
            self.assertIn("超时", errors)
            self.assertNotIn("private", errors)

    def test_per_user_token_locations_and_malformed_headers(self):
        with tempfile.TemporaryDirectory() as directory:
            home = Path(directory)
            for platform, base in [("darwin", home / "Library" / "Application Support"), ("win32", home)]:
                with self.subTest(platform=platform), patch.object(Path, "home", return_value=home), \
                        patch.object(sys, "platform", platform), patch.dict(os.environ, LOCALAPPDATA=directory):
                    token_file = base / "LocalGPT" / "api-token"
                    token_file.parent.mkdir(parents=True)
                    with self.assertRaises(plugin.ProviderError):
                        plugin.local_token()
                    token_file.write_bytes(b"fake-token\r\n")
                    self.assertEqual(plugin.local_token(), "fake-token")
                    token_file.write_bytes(b"fake-token\r\nX-Header: injected")
                    with self.assertRaises(plugin.ProviderError) as raised:
                        plugin.local_token()
                    self.assertNotIn("fake-token", str(raised.exception))


if __name__ == "__main__":
    unittest.main()
