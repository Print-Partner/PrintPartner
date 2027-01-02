"""Assemble the local Linux plugin and check the actual files shipped to Codex."""
import argparse
import json
import os
from pathlib import Path
import re
import shutil
import tarfile
from xml.etree import ElementTree

import yaml

ROOT = Path(__file__).resolve().parents[1] / "plugins"
NAME = "print-partner"
FILES = ["plugin.json", "mcp.json", "skills/workshop/SKILL.md", "assets/mark.svg"]


def check(condition, reason):
    if not condition:
        raise ValueError(reason)


def validate(root):
    plugin = json.loads((root / "plugin.json").read_bytes())
    check(plugin["name"] == NAME and re.fullmatch(r"\d+\.\d+\.\d+", plugin["version"]), "Bad identity")
    schema = "https://agent-plugins.org/schemas/1.0.0/"
    check(plugin["$schema"] == schema + "plugin.schema.json", "Bad manifest schema")
    ui = plugin["extensions"]["com.openai"]["interface"]
    check(0 < len(ui["shortDescription"]) <= 30 and ui["category"] == "Productivity", "Bad listing")
    for name in ("logo", "composerIcon"):
        check(ui[name] == "./assets/mark.svg", "Unexpected artwork")
    icon = ElementTree.parse(root / "assets/mark.svg").getroot()
    check(icon.get("width") == icon.get("height") and int(icon.get("height")) >= 48, "Invalid icon")
    skill = (root / "skills/workshop/SKILL.md").read_text(encoding="utf-8")
    header, metadata, instructions = skill.split("---\n", 2)
    fields = yaml.safe_load(metadata)
    check(not header and instructions.strip() and fields["name"] == "workshop"
          and isinstance(fields["description"], str) and fields["description"].strip(), "Invalid skill")
    mcp = json.loads((root / "mcp.json").read_bytes())
    check(mcp["$schema"] == schema + "mcp.schema.json", "Bad MCP schema")
    check(mcp["mcpServers"] == {NAME: {
        "type": "stdio", "command": "./bin/pp-codex", "args": [], "cwd": "${PLUGIN_ROOT}"
    }}, "Unexpected server or runtime")
    check(os.access(root / "bin/pp-codex", os.X_OK), "Build the pp-codex executable first")
    return plugin["version"]


def build(binary, destination):
    market = destination / "print-partner-local"
    root = market / "plugins" / NAME
    check(not market.exists(), "Choose a new output directory")
    check(binary.is_file() and not binary.is_symlink(), "Use the compiled Rust client")
    (root / "bin").mkdir(parents=True)
    shutil.copy2(binary, root / "bin/pp-codex")
    for rel in FILES:
        source = ROOT / NAME / rel
        check(source.is_file() and not source.is_symlink(), "Missing or linked plugin file")
        (root / rel).parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(source, root / rel)
    version = validate(root)
    listing = market / ".agents/plugins/marketplace.json"
    listing.parent.mkdir(parents=True)
    shutil.copy2(ROOT / "marketplace.json", listing)
    archive = destination / f"{NAME}-{version}-linux-x86_64.tar.gz"
    files = {f"{NAME}/{p}": root / p for p in FILES + ["bin/pp-codex"]}
    with tarfile.open(archive, "x:gz") as tar:
        for name, path in files.items():
            item = tar.gettarinfo(str(path), arcname=name)
            item.uid = item.gid = 0
            item.uname = item.gname = ""
            item.mode = 0o755 if name.endswith("/pp-codex") else 0o644
            with path.open("rb") as stream:
                tar.addfile(item, stream)
    with tarfile.open(archive) as tar:
        check(tar.getnames() == list(files), "Unexpected archive entries")
        for item in tar:
            check(item.isfile() and tar.extractfile(item).read() == files[item.name].read_bytes(),
                  "Packaged contents differ")
    print(f"PASS {NAME} {version} manifests, skill, artwork and executable in {archive.name}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("destination", type=Path)
    args = parser.parse_args()
    build(args.binary, args.destination)
