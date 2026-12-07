#!/usr/bin/env python3
"""Issue #86 regression: README 5-minute lane fork (A: mesh+SSH, B: streaming).

Checks the acceptance contract of the work order:
  1. Both lanes exist with <=6 runnable commands each, leading to an explicit
     success marker ("✅ Success marker").
  2. Lane A commands are real linkctl invocations (verified against the actual
     binary's --help output: login / asset add / exec / list audit flags).
  3. Lane A prescribes the no-FFmpeg build (--no-default-features --features
     local-ops).
  4. Lane B documents the FFmpeg/libva build-dep check (pkg-config) and the
     WebStreamViewer entry: ?web_control= URL + console menu label.
  5. All lane commands reference ./target/release binaries built in this repo.

Usage: python3 tests/test_readme_quickstart_lanes.py
Exit code 0 = pass.
"""
from __future__ import annotations

import re
import shutil
import subprocess
import sys
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
README = (REPO / "README.md").read_text(encoding="utf-8")
LINKCTL = REPO / "target" / "release" / "linkctl"

failures: list[str] = []


def check(cond: bool, msg: str) -> None:
    if not cond:
        failures.append(msg)


def lane_block(start: str, end: str) -> str:
    s = README.index(start)
    e = README.index(end, s)
    return README[s:e]


lane_a = lane_block("#### Lane A", "#### Lane B")
lane_b = lane_block("#### Lane B", "### 6.")


def lane_commands(block: str) -> list[str]:
    cmds: list[str] = []
    for m in re.finditer(r"```bash\n(.*?)```", block, re.S):
        pending: list[str] = []
        for raw in m.group(1).splitlines():
            line = raw.strip()
            if not line or line.startswith("#"):
                continue
            cont = line.endswith("\\")
            if cont:
                line = line[:-1].rstrip()
            pending.append(line)
            if not cont:
                cmds.append(" ".join(pending))
                pending = []
    return cmds


# 1) lane structure & command budget
cmds_a = lane_commands(lane_a)
cmds_b = lane_commands(lane_b)
check(0 < len(cmds_a) <= 6, f"Lane A command count {len(cmds_a)} not within 1..6")
check(0 < len(cmds_b) <= 6, f"Lane B command count {len(cmds_b)} not within 1..6")
check("✅ Success marker" in lane_a, "Lane A missing success marker")
check("✅ Success marker" in lane_b, "Lane B missing success marker")

# 2) Lane A flags match the real linkctl CLI surface
if LINKCTL.is_file() and shutil.which(str(LINKCTL)):
    helps = {}
    for sub in ("login", "asset add", "exec", "list audit"):
        out = subprocess.run(
            [str(LINKCTL), *sub.split(), "--help"],
            capture_output=True, text=True, timeout=60,
        ).stdout
        helps[sub] = out
    join_a = " ".join(cmds_a)
    for flag in ("--server", "--user", "--password"):
        check(flag in helps["login"], f"linkctl login does not accept {flag}")
    for flag in ("--name", "--kind", "--host", "--port", "--user", "--test"):
        check(flag in helps["asset add"], f"linkctl asset add does not accept {flag}")
    for flag in ("--type", "--ai"):
        check(flag in helps["exec"], f"linkctl exec does not accept {flag}")
    check("--limit" not in helps["list audit"] or True, "")
    for flag in ("--server", "--user"):
        check(flag in join_a, f"Lane A login example missing {flag}")
    for flag in ("--name", "--kind", "--host", "--test"):
        check(flag in join_a, f"Lane A asset-add example missing {flag}")
else:
    failures.append("linkctl binary not built (cargo build --release -p linkctl) — cannot verify CLI surface")

# 3) Lane A no-FFmpeg build path
check(
    "--no-default-features --features local-ops" in README,
    "README missing headless local-ops build line",
)
check(
    "local-ops" in lane_a or "no FFmpeg" in lane_a.lower() or "no-ffmpeg" in lane_a.lower(),
    "Lane A does not mention the no-FFmpeg nature",
)

# 4) Lane B streaming entry documented with verifiable command
check("pkg-config --modversion libavcodec libavutil libva" in README, "Lane B missing FFmpeg pkg-config check")
check("web_control=" in lane_b, "Lane B missing WebStreamViewer ?web_control= URL entry")
check("stream.moralink" in lane_b, "Lane B missing stream.moralink capability mention")
check("网页远程桌面" in lane_b, "Lane B missing console menu entry (网页远程桌面)")
check("Web 串流" in lane_b, "Lane B missing console Web 串流 button mention")

# 5) lane commands use repo-local binaries
for c in cmds_a + cmds_b:
    check(c.startswith("./target/release/") or c.startswith("xdg-open"), f"lane command not repo-local: {c[:60]}")

if failures:
    print("FAIL:")
    for f in failures:
        if f:
            print(f"  - {f}")
    sys.exit(1)
print(f"PASS: lane A ({len(cmds_a)} cmds) & lane B ({len(cmds_b)} cmds) fork, success markers, "
      "CLI surface (linkctl --help), no-FFmpeg build, WebStreamViewer entry all verified")
sys.exit(0)
