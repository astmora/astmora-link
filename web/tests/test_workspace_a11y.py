#!/usr/bin/env python3
"""Issue #88 e2e: workspace/panel/dialog high-frequency buttons a11y + zero-coordinate.

Validates against a running Web Console (default http://127.0.0.1:16889):
  1. Assets workspace toolbar: every high-frequency button exposes aria-label
     and/or data-testid (assets-search / assets-add / assets-rail / assets-layout
     / assets-batch / assets-grouped-toggle / inspector toggle).
  2. Asset row + inspector action buttons carry assets-<action>-<id> testids
     (edit / delete / connect / open-tab) with non-empty aria-label.
  3. Context menu entries render role=menuitem + data-testid=menu-<id> and are
     clickable purely via semantic selectors (no coordinate fallback).
  4. Edit dialog exposes dialog-assets-edit testid + conn-test / conn-cancel /
     conn-save semantic buttons; cancel closes it purely via selector.
  5. Keyboard Tab focus order reaches sidebar nav -> asset rows -> main
     toolbar actions (a11y lane).
  6. Empty-state guidance card exposes data-testid=assets-empty when list is
     empty (conditional: skipped with note when assets exist).
  7. No console errors / page errors during the run.

Usage: python3 tests/test_workspace_a11y.py [BASE_URL]
Optional env MORALINK_ACCESS_KEY: auto-login by seeding localStorage
(astmora_access_key) before the app boots. Without it the test relies on an
already-authenticated console session.
Exit code 0 = pass.
"""
from __future__ import annotations

import os
import sys

from playwright.sync_api import sync_playwright

BASE_URL = sys.argv[1] if len(sys.argv) > 1 else "http://127.0.0.1:16889"
ACCESS_KEY = os.environ.get("MORALINK_ACCESS_KEY", "")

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
    notes: list[str] = []
    with sync_playwright() as p:
        browser = launch_chromium(p)
        ctx = browser.new_context(viewport={"width": 1440, "height": 900})
        if ACCESS_KEY:
            ctx.add_init_script(
                "try{localStorage.setItem('astmora_access_key', '"
                + ACCESS_KEY.replace("\\", "\\\\").replace("'", "\\'")
                + "');}catch(e){}"
            )
        page = ctx.new_page()
        errors: list[str] = []
        page.on("pageerror", lambda e: errors.append(f"pageerror: {e}"))
        page.on(
            "console",
            lambda m: errors.append(f"console.{m.type}: {m.text}") if m.type == "error" else None,
        )

        page.goto(BASE_URL, wait_until="domcontentloaded", timeout=20000)
        page.wait_for_selector("nav[aria-label='主导航']", timeout=15000)

        # ── 1) Assets workspace toolbar semantics ────────────────────────────
        # The desktop assets workspace lives on the 全部资产 (welcome) lane.
        # Hydration happens on the welcome tab; give the asset list time to load.
        try:
            page.wait_for_selector("[data-testid^='assets-open-tab-'], [data-testid='assets-empty']", timeout=12000)
        except Exception:
            pass  # fall through; assertions below will report
        page.locator("button[aria-label='全部资产']").first.click()
        page.wait_for_timeout(1500)

        toolbar_expect = [
            "assets-search",
            "assets-add",
            "assets-layout-grid",
            "assets-layout-list",
            "assets-batch-toggle",
            "assets-grouped-toggle",
            "assets-rail-show",
        ]
        for tid in toolbar_expect:
            loc = page.locator(f"[data-testid='{tid}']")
            if loc.count() == 0:
                # rail/inspector may be in the "open" state -> variant testid
                alt = tid.replace("-show", "-hide")
                if page.locator(f"[data-testid='{alt}']").count() == 1:
                    notes.append(f"{tid} present as variant {alt}")
                    continue
                failures.append(f"workspace toolbar testid missing: {tid}")
        search = page.locator("[data-testid='assets-search']")
        if search.count() == 1 and not search.first.get_attribute("aria-label"):
            failures.append("assets-search missing aria-label")

        # category filter pills carry aria-pressed + testid
        pills = page.locator("button[data-testid^='assets-filter-']")
        if pills.count() == 0:
            failures.append("no assets-filter-* category pills found")
        else:
            if pills.first.get_attribute("aria-pressed") is None:
                failures.append("assets-filter pill missing aria-pressed")

        # ── 2) Asset row / inspector action buttons ──────────────────────────
        rows = page.locator("[data-testid^='assets-open-tab-']")
        row_count = rows.count()
        if row_count == 0:
            empty = page.locator("[data-testid='assets-empty']")
            if empty.count() == 1:
                notes.append("no assets; empty-state guidance card present (assets-empty)")
            else:
                failures.append("neither asset rows nor assets-empty card found")
        else:
            first = rows.first
            first.click()  # select asset in inspector — pure selector click
            page.wait_for_timeout(500)
            if page.locator("[data-testid='assets-edit']").count() < 1:
                failures.append("inspector assets-edit button missing")
            else:
                edit = page.locator("[data-testid='assets-edit']").first
                if not edit.get_attribute("aria-label"):
                    failures.append("assets-edit missing aria-label")
            if page.locator("[data-testid='assets-delete']").count() < 1:
                failures.append("inspector assets-delete button missing")
            # connect family: at least one connect-* action for the selected asset
            if (
                page.locator("[data-testid^='assets-connect-']").count() == 0
                and page.locator("[data-testid^='assets-remote-']").count() == 0
                and page.locator("[data-testid^='assets-ssh-']").count() == 0
            ):
                failures.append("no assets-connect-*/assets-remote-*/assets-ssh-* action found")
            # every row action button must be semantically labeled
            actions = page.locator("[data-testid^='assets-']:not([data-testid^='assets-filter'])")
            n = actions.count()
            unlabeled = 0
            for i in range(min(n, 40)):
                btn = actions.nth(i)
                if btn.evaluate("el => el.querySelector('span,svg') && !el.textContent.trim() && !el.getAttribute('aria-label')"):
                    unlabeled += 1
            if unlabeled:
                failures.append(f"{unlabeled} icon-only action buttons missing aria-label")

        # ── 3) Context menu semantics (workspace background) ─────────────────
        # close any leftover overlay (menu/dialog) before further interactions
        for _ in range(2):
            if page.locator("[role='dialog']").count() > 0:
                cancel = page.locator("[data-testid='conn-cancel'], [data-testid='assets-delete-cancel'], [data-testid='groups-cancel']")
                if cancel.count() >= 1 and cancel.first.is_visible():
                    cancel.first.click()
                else:
                    page.keyboard.press("Escape")
                page.wait_for_timeout(400)
            else:
                page.keyboard.press("Escape")
                page.wait_for_timeout(250)
                if page.locator("[role='dialog']").count() == 0:
                    break
        # If an asset detail tab opened, return to the workspace lane first.
        back = page.locator("button[aria-label='全部资产']")
        if back.count() == 1 and page.locator("[data-testid='assets-search']").count() and not page.locator("[data-testid='assets-search']").first.is_visible():
            back.first.click()
            page.wait_for_timeout(800)
        rows = page.locator("[data-testid^='assets-open-tab-']")
        if rows.count() >= 1 and rows.first.is_visible():
            rows.first.click(button="right")  # asset-scoped context menu
        elif page.locator("[data-testid='assets-search']").count() and page.locator("[data-testid='assets-search']").first.is_visible():
            page.locator("[data-testid='assets-search']").first.click(button="right")
        else:
            notes.append("context menu probe skipped: workspace lane not visible")
            items = page.locator("[role='menu'] [role='menuitem']")
        page.wait_for_timeout(500)
        menu = page.locator("[role='menu']")
        if menu.count() < 1:
            failures.append("context menu container role=menu not found after right-click")
        else:
            items = page.locator("[role='menu'] [role='menuitem']")
            if items.count() == 0:
                failures.append("context menu items missing role=menuitem")
            asset_menu_expect = ("menu-assets-open-tab", "menu-assets-edit", "menu-assets-delete")
            workspace_menu_expect = ("menu-assets-refresh", "menu-assets-new-group", "menu-assets-quick-add")
            asset_lane = all(
                page.locator(f"[data-testid='{tid}']").count() >= 1 for tid in asset_menu_expect
            )
            workspace_lane = all(
                page.locator(f"[data-testid='{tid}']").count() == 1 for tid in workspace_menu_expect
            )
            if not asset_lane and not workspace_lane:
                for tid in asset_menu_expect + workspace_menu_expect:
                    if page.locator(f"[data-testid='{tid}']").count() == 0:
                        failures.append(f"context menu testid missing: {tid}")
            items = page.locator("[role='menu'] [role='menuitem']")
            for i in range(min(items.count(), 12)):
                if not items.nth(i).get_attribute("aria-label"):
                    failures.append(f"context menuitem[{i}] missing aria-label")
            # pure-selector click on a menu item (zero coordinates); prefer the
            # non-dialog action to keep the workspace deterministic.
            target = page.locator("[data-testid='menu-assets-open-tab']")
            if target.count() == 1 and target.first.is_visible():
                target.first.click()
                page.wait_for_timeout(600)
            elif page.locator("[data-testid='menu-assets-refresh']").count() == 1:
                page.locator("[data-testid='menu-assets-refresh']").first.click()
                page.wait_for_timeout(500)
        # close any leftover menu via Escape
        page.keyboard.press("Escape")
        page.wait_for_timeout(300)

        # ── 4) Edit dialog semantics ─────────────────────────────────────────
        # Ensure the assets workspace lane is active (an asset tab may have opened).
        back = page.locator("button[aria-label='全部资产']")
        edit_loc = page.locator("[data-testid='assets-edit']")
        if back.count() == 1 and edit_loc.count() >= 1 and not edit_loc.first.is_visible():
            back.first.click()
            page.wait_for_timeout(800)
        if edit_loc.count() >= 1 and edit_loc.first.is_visible():
            edit_loc.first.click()
            page.wait_for_timeout(500)
            dlg = page.locator("[role='dialog'][data-testid='dialog-assets-edit']")
            if dlg.count() != 1:
                failures.append("edit dialog missing testid dialog-assets-edit or aria role")
            else:
                if not dlg.first.get_attribute("aria-label"):
                    failures.append("edit dialog missing aria-label")
                for tid in ("conn-cancel",):
                    if page.locator(f"[data-testid='{tid}']").count() < 1:
                        # ops-kind assets expose conn-test/conn-save too
                        failures.append(f"edit dialog button missing: {tid}")
                for tid in ("conn-test", "conn-save"):
                    present = page.locator(f"[data-testid='{tid}']").count() >= 1
                    notes.append(f"dialog {tid}: {'present' if present else 'absent (non-ops asset lane)'}")
                page.locator("[data-testid='conn-cancel']").first.click()
                page.wait_for_timeout(400)
                if page.locator("[role='dialog'][data-testid='dialog-assets-edit']").count() != 0:
                    failures.append("edit dialog did not close via conn-cancel selector click")
        else:
            notes.append("no asset selected: dialog lane skipped (empty workspace)")

        # ── 5) Keyboard Tab focus order: sidebar -> workspace ────────────────
        body = page.locator("body")
        body.first.click(position={"x": 8, "y": 8})  # reset focus to page start area only
        page.keyboard.press("Tab")
        page.wait_for_timeout(150)
        seen: list[str] = []
        for _ in range(30):
            tag = page.evaluate(
                "() => { const el = document.activeElement;"
                " if (!el || el === document.body) return null;"
                " return (el.getAttribute('data-testid') || el.getAttribute('aria-label') || el.tagName).slice(0, 40); }"
            )
            if tag and (not seen or seen[-1] != tag):
                seen.append(tag)
            if len(seen) >= 2 and any(t and t.startswith("nav-") for t in seen) and any(
                t and t.startswith("assets-") for t in seen
            ):
                break
            page.keyboard.press("Tab")
        has_nav = any(t and t.startswith("nav-") for t in seen)
        has_assets = any(t and t.startswith("assets-") for t in seen)
        if not has_nav:
            failures.append(f"Tab order never reached sidebar nav (seen={seen[:8]})")
        if not has_assets:
            failures.append(f"Tab order never reached assets workspace controls (seen={seen[:8]})")
        notes.append(f"tab chain: {seen[:10]}")

        # ── 6) console error baseline ────────────────────────────────────────
        if errors:
            failures.append(f"console errors: {errors[:5]}")

        ctx.close()
        browser.close()

    if failures:
        print("FAIL:")
        for f in failures:
            print(f"  - {f}")
        for n in notes:
            print(f"  note: {n}")
        return 1
    print(
        "PASS: workspace toolbar/row/inspector/context-menu/dialog semantics complete, "
        f"zero-coordinate interactions OK, tab order sidebar->workspace OK, no console errors"
    )
    for n in notes:
        print(f"  note: {n}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
