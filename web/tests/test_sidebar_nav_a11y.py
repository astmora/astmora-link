#!/usr/bin/env python3
"""Issue #82 e2e: sidebar nav a11y + zero-coordinate navigation regression.

Validates against a running Web Console (default http://127.0.0.1:16889):
  1. Every sidebar nav button exposes a stable aria-label + data-testid="nav-{id}".
  2. Core navigation flows (Network Center / AI Center / Security / Settings) can be
     driven purely via accessible selectors — NO coordinate fallback clicks.
  3. Navigation elements are present at snapshot time (no lazy-render gap).
  4. No console errors / page errors during the run (project TC baseline).

Usage: python3 tests/test_sidebar_nav_a11y.py [BASE_URL]
Exit code 0 = pass. Requires playwright (system chromium via -- executable fallback).
"""
from __future__ import annotations

import sys

from playwright.sync_api import sync_playwright

BASE_URL = sys.argv[1] if len(sys.argv) > 1 else "http://127.0.0.1:16889"

EXPECTED_NAV = ["nav-welcome", "nav-cluster", "nav-network", "nav-ai", "nav-security", "nav-settings"]
CHROME_CANDIDATES = ["/usr/bin/chromium", "/usr/bin/chromium-browser", "/usr/bin/google-chrome-stable"]

sys.dont_write_bytecode = True


def launch_chromium(p):
    last_err = None
    for exe in CHROME_CANDIDATES:
        try:
            return p.chromium.launch(headless=True, executable_path=exe)
        except Exception as e:  # noqa: BLE001 - try next candidate
            last_err = e
    try:
        return p.chromium.launch(headless=True)
    except Exception:
        raise last_err


def main() -> int:
    failures: list[str] = []
    with sync_playwright() as p:
        browser = launch_chromium(p)
        page = browser.new_page(viewport={"width": 1440, "height": 900})
        errors: list[str] = []
        page.on("pageerror", lambda e: errors.append(f"pageerror: {e}"))
        page.on(
            "console",
            lambda m: errors.append(f"console.{m.type}: {m.text}") if m.type == "error" else None,
        )

        page.goto(BASE_URL, wait_until="domcontentloaded", timeout=20000)
        page.wait_for_selector("nav[aria-label='主导航']", timeout=15000)

        # 1) snapshot-time completeness + a11y attributes on every nav button
        nav = page.locator("nav[aria-label='主导航'] button")
        count = nav.count()
        if count < len(EXPECTED_NAV):
            failures.append(f"snapshot incomplete: only {count} nav buttons visible, expect >= {len(EXPECTED_NAV)}")
        for i in range(count):
            btn = nav.nth(i)
            label = btn.get_attribute("aria-label")
            testid = btn.get_attribute("data-testid")
            text = (btn.inner_text() or "").strip().replace("\n", " ")
            if not label:
                failures.append(f"nav[{i}] '{text}' missing aria-label")
            if not testid or not testid.startswith("nav-"):
                failures.append(f"nav[{i}] '{text}' missing data-testid (got {testid!r})")
        for tid in EXPECTED_NAV:
            if page.locator(f"nav button[data-testid='{tid}']").count() != 1:
                failures.append(f"expected nav testid missing or duplicated: {tid}")

        # 2) zero-coordinate core navigation via accessible selectors
        core_flow = [
            ("button[aria-label='网络中心']", "nav-network"),
            ("button[aria-label='AI 中心']", "nav-ai"),
            ("button[aria-label='安全与凭据']", "nav-security"),
            ("button[aria-label='设置']", "nav-settings"),
        ]
        for selector, tid in core_flow:
            btn = page.locator(selector)
            if btn.count() != 1:
                failures.append(f"selector {selector} matched {btn.count()} elements")
                continue
            if not btn.first.is_visible():
                failures.append(f"{selector} not visible at snapshot stage")
                continue
            btn.first.click()  # pure selector click — no coordinate fallback
            page.wait_for_timeout(400)
            if page.locator(f"nav button[data-testid='{tid}']").first.get_attribute("aria-current") != "page":
                failures.append(f"{tid} did not become aria-current='page' after click")

        # 3) console error baseline
        if errors:
            failures.append(f"console errors: {errors[:5]}")

        browser.close()

    if failures:
        print("FAIL:")
        for f in failures:
            print(f"  - {f}")
        return 1
    print(f"PASS: {count} nav buttons, a11y attrs complete, zero-coordinate core nav OK, no console errors")
    return 0


if __name__ == "__main__":
    sys.exit(main())
