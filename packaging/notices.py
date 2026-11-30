"""Generate the portable bundles' shared third-party notices using the release toolchains.

Run with cargo and rustc from the build on PATH, after fetching locked dependencies:
    python3 packaging/notices.py --llvm-mingw /path/to/llvm-mingw
"""

import argparse
import json
import re
import subprocess
from html.parser import HTMLParser
from pathlib import Path


PROJECT = Path(__file__).resolve().parent.parent
SUPPLEMENTS = PROJECT / "packaging" / "licenses"
TARGETS = ("aarch64-apple-darwin", "x86_64-apple-darwin", "x86_64-pc-windows-gnullvm")
NOTICE_NAME = re.compile(r"^(licen[cs]e|copying|copyright|notice|unlicense|authors|patents)(?:$|[-.])", re.I)

# These published crate tarballs refer to the workspace license at the given commit.
OBJC_COMMITS = {
    "block2": "b4167b582b2f75f9a1be75495c41b765344fd03c",
    "dispatch2": "8852b424193ca41602281b3d7540d7c8ed51e49a",
    "objc2": "d7d2fa23ceaa5e6096c923b081040e5d81b3b9df",
    "objc2-app-kit": "7b1abfd750a2cacaea71d6a56ecfb83cb7de560b",
    "objc2-core-foundation": "7b1abfd750a2cacaea71d6a56ecfb83cb7de560b",
    "objc2-encode": "8d214f5477365ffcbcbb7de058c86ed9a518efb7",
    "objc2-foundation": "7b1abfd750a2cacaea71d6a56ecfb83cb7de560b",
}
DASP_COMMIT = "97c3bb9b2363c0b46ac1633858bf1054fd02a980"


def command(*args):
    return subprocess.check_output(args, cwd=PROJECT, text=True)


def dependencies():
    selected = {}
    for target in TARGETS:
        flags = ("--offline", "--locked")
        metadata = json.loads(command("cargo", "metadata", "--format-version", "1",
                                      "--filter-platform", target, *flags))
        tree = command("cargo", "tree", "--target", target, "--edges", "normal,build",
                       "--prefix", "none", "--format", "{p}", *flags)
        tree_packages = set(re.findall(r"^([\w-]+) v(\S+)", tree, re.M))
        for package in metadata["packages"]:
            key = (package["name"], package["version"])
            if key in tree_packages and package["id"] != metadata["resolve"]["root"]:
                selected[key] = package
    return [selected[key] for key in sorted(selected)]


def crate_notices(package, rust_docs):
    root = Path(package["manifest_path"]).parent
    files = {p for p in root.rglob("*") if NOTICE_NAME.match(p.name)
             and p.is_file() and p.suffix.lower() not in (".rs", ".c", ".h")}
    if package["license_file"]:
        files.add(root / package["license_file"])
    for path in sorted(files):
        yield path.relative_to(root).as_posix(), path.read_text(encoding="utf-8")
    name = package["name"]
    if name == "futures-channel":
        # The queue's BSD notice lives in its source header.
        path = root / "src/mpsc/queue.rs"
        header = re.match(r"/\* Copyright.*?\*/", path.read_text(encoding="utf-8"), re.S)
        if not header:
            raise ValueError(f"Review the queue notice in {name} {package['version']}")
        yield "src/mpsc/queue.rs (copyright header)", header[0]
    if files:
        return
    commit = json.loads((root / ".cargo_vcs_info.json").read_text())["git"]["sha1"]
    if name in OBJC_COMMITS and OBJC_COMMITS[name] == commit:
        yield (f"https://github.com/madsmtm/objc2/blob/{commit}/LICENSE.md",
               (SUPPLEMENTS / "objc2-LICENSE.md").read_text(encoding="utf-8"))
        yield "MIT license text", (rust_docs / "licenses/MIT.txt").read_text(encoding="utf-8")
    elif name == "dasp_sample" and commit == DASP_COMMIT:
        for license_name in ("LICENSE-MIT", "LICENSE-APACHE"):
            yield (f"https://github.com/RustAudio/sample/blob/{commit}/{license_name}",
                   (SUPPLEMENTS / f"dasp_sample-{license_name}").read_text(encoding="utf-8"))
    else:
        raise ValueError(f"Missing upstream license text for {name} {package['version']}")


class StandardLibraryNotices(HTMLParser):
    """Keep upstream notice text and hyperlinks when rendering the Rust HTML as text."""
    def __init__(self):
        super().__init__()
        self.parts = []
        self.pre = False
        self.link = ""

    def handle_starttag(self, tag, attrs):
        if tag == "pre":
            self.pre = True
        if tag == "a":
            self.link = dict(attrs).get("href", "")

    def handle_endtag(self, tag):
        if tag == "pre":
            self.pre = False
        if tag == "a" and self.link.startswith(("https://", "http://")):
            self.parts.append(f" <{self.link}>")
        if tag in ("pre", "p", "summary", "li", "h1", "h2", "h3"):
            self.parts.append("\n")

    def handle_data(self, data):
        self.parts.append(data if self.pre else re.sub(r"\s+", " ", data))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--llvm-mingw", type=Path, required=True)
    args = parser.parse_args()
    sysroot = Path(command("rustc", "--print", "sysroot").strip())
    rust_docs = sysroot / "share/doc/rust"
    packages = dependencies()
    contents = [
        "SayType — third-party notices\n",
        "Rust packages in the normal and build dependency trees for the macOS and "
        "Windows release targets. Each label below points to a preserved notice text.\n",
    ]
    text_ids = {}
    for package in packages:
        name, version = package["name"], package["version"]
        contents.append(f"\n{name} {version}    {package['license'] or 'See license file'}\n"
                        f"  https://crates.io/crates/{name}/{version}\n")
        if name in OBJC_COMMITS and package["authors"]:
            contents.append("  Cargo authors: " + ", ".join(package["authors"]) + "\n")
        for filename, body in crate_notices(package, rust_docs):
            index = text_ids.setdefault(body, len(text_ids) + 1)
            contents.append(f"  [{index}] {filename}\n")
    for body, index in text_ids.items():
        contents.extend((f"\n============= [{index}] =============\n", body, "\n"))

    rust_version = command("rustc", "--version").strip()
    contents.append(f"\n============= Rust Standard Library ({rust_version}) =============\n")
    html = StandardLibraryNotices()
    html.feed((rust_docs / "COPYRIGHT-library.html").read_text(encoding="utf-8"))
    html.close()
    contents.append("".join(html.parts))
    for name in ("Apache-2.0", "MIT", "BSD-2-Clause", "Unicode-3.0", "LLVM-exception"):
        contents.extend((f"\n{ name }\n", (rust_docs / "licenses" / (name + ".txt")).read_text()))
    licenses = args.llvm_mingw / "x86_64-w64-mingw32/share/mingw32"
    if not (licenses / "COPYING.MinGW-w64-runtime.txt").is_file():
        parser.error(f"Missing MinGW-w64 runtime notices in {licenses}")
    contents.append("\n============= LLVM and MinGW-w64 (Windows toolchain) =============\n")
    for path in [args.llvm_mingw / "LICENSE.TXT", *sorted(licenses.glob("COPYING*"))]:
        contents.extend((f"\n{path.relative_to(args.llvm_mingw)}\n", path.read_text(encoding="utf-8"), "\n"))
    output = PROJECT / "target/dist/THIRD-PARTY-NOTICES.txt"
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text("".join(contents), encoding="utf-8")
    print(f"{output} ({len(packages)} Cargo packages, {len(text_ids)} distinct crate notice texts)")


if __name__ == "__main__":
    main()
