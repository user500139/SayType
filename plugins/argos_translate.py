"""SayType translation protocol v1 adapter for a locally installed Argos model.

Install argostranslate and the required language packages before use. Set
translation.source_language explicitly (e.g. zh); Argos does not detect it.
No package download or installation is performed by this adapter.
"""
import contextlib
import json
import sys

MAX_INPUT = 512 * 1024
MAX_TEXT = 64 * 1024


def translate(request):
    if not isinstance(request, dict) or type(request.get("version")) is not int or request["version"] != 1:
        raise ValueError("Expected translation protocol version 1")
    for key in ("text", "source_language", "target_language"):
        if not isinstance(request.get(key), str):
            raise ValueError("Expected text, source_language and target_language strings")
    text = request["text"]
    source = request["source_language"]
    target = request["target_language"]
    if len(text.encode("utf-8")) > MAX_TEXT:
        raise ValueError("Source text exceeds 64 KiB")
    if not source or source == "auto":
        raise ValueError("Argos requires translation.source_language, for example zh")
    if not target or target == "auto":
        raise ValueError("Argos requires a target language code, for example en")
    if not text.strip():
        return {"text": ""}
    if source == target:
        return {"text": text}
    try:
        from argostranslate import translate as argos
    except ImportError:
        raise ValueError("Install argostranslate in the Python environment selected by program") from None
    source_lang = argos.get_language_from_code(source)
    target_lang = argos.get_language_from_code(target)
    route = source_lang.get_translation(target_lang) if source_lang and target_lang else None
    if route is None:
        raise ValueError("Install the Argos language package for the configured language direction")
    output = route.translate(text)
    if not isinstance(output, str) or not output.strip():
        raise ValueError("Argos returned no translation")
    return {"text": output}


def main():
    try:
        data = sys.stdin.buffer.read(MAX_INPUT + 1)
        if len(data) > MAX_INPUT:
            raise ValueError("Translation request is too large")
        request = json.loads(data)
        # Model libraries may write progress messages; stdout is protocol-only.
        with contextlib.redirect_stdout(sys.stderr):
            result = translate(request)
        sys.stdout.write(json.dumps(result, ensure_ascii=False))
        return 0
    except (ValueError, UnicodeError) as error:
        print(str(error), file=sys.stderr)
    except Exception:
        print("Local translation failed; check installed Argos packages and resources", file=sys.stderr)
    return 1


if __name__ == "__main__":
    sys.exit(main())
