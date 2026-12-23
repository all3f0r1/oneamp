#!/usr/bin/env python3
"""What CHANGELOG.md says about a version, for its page on GitHub:

    packaging/release-notes.py v2.0.0

Such a page breaks a line wherever the text does, which a file doesn't, so the
lines of a paragraph or a list item are joined. Fails when the tag isn't the
version of the workspace, or when the changelog has nothing about it.
"""

import pathlib
import re
import sys
import tomllib

ROOT = pathlib.Path(__file__).resolve().parent.parent
# A list item, a heading, a row of a table, a quote or an empty line.
BLOCK = re.compile(r"\s*([-*] |\d+\. |#+ |\||> |$)")


def section(changelog, version):
    """The lines under the heading of `version`, up to the next version."""
    lines = changelog.splitlines()
    start = next(i for i, l in enumerate(lines) if l.startswith(f"## [{version}]"))
    after = (i for i, l in enumerate(lines) if i > start and re.match(r"## |\[.+\]: ", l))
    return lines[start + 1 : next(after, len(lines))]


def joined(lines):
    out, code = [""], False
    for line in lines:
        fence = line.lstrip().startswith("```")
        if code or fence or BLOCK.match(line) or BLOCK.fullmatch(out[-1]) or out[-1][0] == "#":
            out.append(line)
        else:
            out[-1] += " " + line.strip()
        code ^= fence
    return "\n".join(out).strip()


def main():
    version = sys.argv[1].removeprefix("v")
    workspace = tomllib.loads((ROOT / "Cargo.toml").read_text())["workspace"]
    if version != workspace["package"]["version"]:
        sys.exit(f"the workspace is at {workspace['package']['version']}, not {version}")
    try:
        lines = section((ROOT / "CHANGELOG.md").read_text(), version)
    except StopIteration:
        sys.exit(f"CHANGELOG.md has no section [{version}]")
    print(joined(lines))


main()
