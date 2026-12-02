"""Package target/dist/say-type-macos (universal) and say-type-windows-x64.exe.

Using the release toolchains and Python 3.11+, run from the project directory:
    python3 packaging/notices.py --llvm-mingw /path/to/llvm-mingw
    python3 packaging/bundle.py
"""

import json
import stat
import tempfile
import tomllib
from pathlib import Path
from zipfile import ZIP_DEFLATED, ZipFile, ZipInfo


PACKAGING = Path(__file__).resolve().parent
PROJECT = PACKAGING.parent
DIST = PROJECT / "target" / "dist"


def provider_guide():
    readme = (PROJECT / "README.md").read_text(encoding="utf-8")
    xfyun = readme[readme.index("## 默认识别器"):readme.index("## 使用流程")]
    plugins = readme[readme.index("## JSON 配置"):readme.index("## 模块与平台适配")]
    return ("# SayType\n\n[使用说明](docs/使用说明.md)包含首次配置、听写、"
            "切换到小米 MiMo 和排查问题的步骤。\n\n"
            + xfyun + plugins).encode("utf-8")


def add(archive, name, data, executable=False):
    # Explicit names, permissions and timestamps keep host metadata out of the ZIP.
    entry = ZipInfo(f"{Path(archive.filename).stem}/{name}")
    entry.create_system = 3
    entry.external_attr = (stat.S_IFREG | (0o755 if executable else 0o644)) << 16
    archive.writestr(entry, data, compress_type=ZIP_DEFLATED, compresslevel=9)


def main():
    with (PROJECT / "Cargo.toml").open("rb") as manifest:
        version = tomllib.load(manifest)["package"]["version"]
    template = (PACKAGING / "xfyun.example.json").read_bytes()
    if json.loads(template) != dict.fromkeys(("app_id", "api_key", "api_secret"), ""):
        raise ValueError("发行包内的讯飞凭据模板必须为空")
    config = (PROJECT / "config.example.json").read_bytes()
    config_fields = json.loads(config)
    if set(config_fields) != {"hotkey"} or not isinstance(config_fields["hotkey"], str):
        raise ValueError("发行包内的默认配置应只包含快捷键")
    guide = provider_guide()
    notices = (DIST / "THIRD-PARTY-NOTICES.txt").read_bytes()
    targets = [
        ("macos-universal", "macos", "say-type-macos", "say-type", "command"),
        ("windows-x64", "windows", "say-type-windows-x64.exe", "say-type.exe", "cmd"),
    ]
    with tempfile.TemporaryDirectory(dir=DIST) as staging:
        for target, platform, binary, installed, ext in targets:
            stem = f"SayType-{version}-{target}"
            path = Path(staging) / (stem + ".zip")
            with ZipFile(path, "w") as archive:
                add(archive, installed, (DIST / binary).read_bytes(), executable=True)
                for script in (f"Start.{ext}", f"Configure-Xfyun.{ext}"):
                    add(archive, script, (PACKAGING / platform / script).read_bytes(), executable=True)
                add(archive, "config.json", config)
                add(archive, "xfyun.example.json", template)
                add(archive, "使用说明.txt", (PACKAGING / platform / "使用说明.txt").read_bytes())
                for name in ("docs/使用说明.md", "docs/转译.md", "translation.example.json",
                             "plugins/argos_translate.py", "plugins/local_gpt_audio.py",
                             "plugins/local-gpt-audio.example.json"):
                    add(archive, name, (PROJECT / name).read_bytes())
                add(archive, "README.md", guide)
                add(archive, "THIRD-PARTY-NOTICES.txt", notices)
        for path in sorted(Path(staging).glob("*.zip")):
            print(path.replace(DIST / path.name))


if __name__ == "__main__":
    main()
