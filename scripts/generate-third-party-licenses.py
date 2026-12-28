#!/usr/bin/env python3
"""Regenerate THIRD-PARTY-LICENSES.md.

Rust crates come from `cargo about generate --format json --offline` (config in
src-tauri/about.toml). Runtime frontend packages and the bundled model/ONNX
Runtime notices are added explicitly. Run from the repository root.
"""
import json
import pathlib
import subprocess

ROOT = pathlib.Path(__file__).resolve().parent.parent
OUT = ROOT / "THIRD-PARTY-LICENSES.md"

ONNX_RUNTIME_MIT = """MIT License

Copyright (c) Microsoft Corporation

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
"""


def run_cargo_about():
    raw = subprocess.check_output(
        [
            "cargo",
            "about",
            "generate",
            "--manifest-path",
            str(ROOT / "src-tauri" / "Cargo.toml"),
            "--config",
            str(ROOT / "src-tauri" / "about.toml"),
            "--target",
            "aarch64-apple-darwin",
            "--target",
            "x86_64-apple-darwin",
            "--format",
            "json",
            "--offline",
        ],
        cwd=ROOT,
    )
    data = json.loads(raw)
    data["crates"] = [c for c in data["crates"] if c["package"]["name"] != "stackfoto"]
    data["licenses"] = [
        license
        for license in data["licenses"]
        if any(entry["crate"]["name"] != "stackfoto" for entry in license["used_by"])
    ]
    for license in data["licenses"]:
        license["used_by"] = [
            entry for entry in license["used_by"] if entry["crate"]["name"] != "stackfoto"
        ]
    return data


def frontend_section():
    api = ROOT / "node_modules/@tauri-apps/api"
    dialog = ROOT / "node_modules/@tauri-apps/plugin-dialog"
    svelte = ROOT / "node_modules/svelte"
    versions = {
        "@tauri-apps/api": json.loads((api / "package.json").read_text())["version"],
        "@tauri-apps/plugin-dialog": json.loads((dialog / "package.json").read_text())["version"],
        "svelte": json.loads((svelte / "package.json").read_text())["version"],
    }
    parts = [
        "## Frontend JavaScript packages\n",
        "These packages are bundled into the application UI:\n",
        f"- `@tauri-apps/api` {versions['@tauri-apps/api']} — Apache-2.0 OR MIT",
        f"- `@tauri-apps/plugin-dialog` {versions['@tauri-apps/plugin-dialog']} — MIT OR Apache-2.0",
        f"- `svelte` {versions['svelte']} — MIT",
        "",
        "### Tauri packages (MIT)\n",
        "```",
        (api / "LICENSE-MIT").read_text().strip(),
        "```\n",
        "### Tauri packages (Apache-2.0)\n",
        "```",
        (api / "LICENSE-APACHE-2.0").read_text().strip(),
        "```\n",
        "### Svelte (MIT)\n",
        "```",
        (svelte / "LICENSE.md").read_text().strip(),
        "```\n",
    ]
    return "\n".join(parts)


def main():
    data = run_cargo_about()
    partial = ["# Third-Party Licenses\n"]
    partial.append(
        "StackFoto is free software licensed under the GNU General Public License v3.0 or "
        "later; the full GPL-3.0 text accompanies this file as `LICENSE`. This file lists "
        "the third-party components included in the StackFoto application and their "
        "licenses.\n"
    )

    partial.append("## Bundled rotation classifier\n")
    partial.append(
        "`image-orientation-small-int8.onnx` is the int8 ONNX export of "
        "[`tinylens/image-orientation-small`](https://huggingface.co/tinylens/image-orientation-small) "
        "(revision `dfe36fa8bc66cd6242cde1fc85baba2053c60763`, SHA-256 "
        "`df53b42101d5b9eaf9acbfb88b82aed9ea491118c2f81b981571f971ceb0ee3c`), licensed under "
        "Apache-2.0. See also `src-tauri/models/README.md` and "
        "`src-tauri/models/LICENSE-APACHE-2.0.txt`.\n"
    )
    partial.append("### Apache License 2.0 (model)\n")
    partial.append("```")
    partial.append((ROOT / "src-tauri/models/LICENSE-APACHE-2.0.txt").read_text().strip())
    partial.append("```\n")

    partial.append("## ONNX Runtime\n")
    partial.append(
        "ONNX Runtime 1.31 is statically linked through `ort`/`ort-sys` to run the "
        "orientation model locally. Licensed under MIT:\n"
    )
    partial.append("```")
    partial.append(ONNX_RUNTIME_MIT.strip())
    partial.append("```\n")

    partial.append(frontend_section())

    crates = sorted(
        (c["package"]["name"], c["package"]["version"], c["license"])
        for c in data["crates"]
    )
    partial.append("## Rust crates\n")
    partial.append(
        "The Rust backend links the following crates (including build and target-specific "
        "dependencies) under permissive licenses compatible with GPL-3.0-or-later:\n"
    )
    partial.append("| Crate | Version | License |")
    partial.append("|---|---|---|")
    for name, version, license_expr in crates:
        partial.append(f"| `{name}` | {version} | {license_expr} |")
    partial.append("")

    partial.append("## Rust crate license texts\n")
    for license in data["licenses"]:
        used = sorted(
            {
                f"{entry['crate']['name']} {entry['crate']['version']}"
                for entry in license["used_by"]
            }
        )
        partial.append(f"### {license['name']} (`{license['id']}`)\n")
        partial.append("Used by: " + ", ".join(f"`{u}`" for u in used) + "\n")
        partial.append("```")
        partial.append(license["text"].strip())
        partial.append("```\n")

    OUT.write_text("\n".join(partial) + "\n")
    print(f"wrote {OUT} ({OUT.stat().st_size / 1024:.1f} KiB)")


if __name__ == "__main__":
    main()
