"""Browser regressions. Run cargo build, then python3 tests/ui.py with Playwright Chromium."""
import json
import os
from pathlib import Path
import socket
import subprocess
import tempfile
import time
import unittest
from urllib.parse import urlsplit

from playwright.sync_api import expect, sync_playwright


def catalog(size=2):
    return {
        "repos": [{"id": i, "full_name": f"team/project-{i}"} for i in range(1, size + 1)],
        "source": "starred by @amy", "sourceKind": "stars", "username": "amy",
        "personal": {"1": {"note": "original", "tags": ["keep"]}},
        "lastLoad": int(time.time() * 1000), "updated_at": 10,
    }


class BrowserTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        pw = sync_playwright().start()
        cls.addClassCleanup(pw.stop)
        cls.browser = pw.chromium.launch()
        cls.addClassCleanup(cls.browser.close)

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.state = Path(tmp.name, "state.json")
        target = Path(os.environ.get("CARGO_TARGET_DIR", "target"))
        binary = target / "debug" / ("starbox.exe" if os.name == "nt" else "starbox")
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            port = sock.getsockname()[1]
        env = dict(os.environ, STARBOX_DATA_DIR=tmp.name)
        env.pop("GITHUB_TOKEN", None)
        env.pop("STARBOX_GITHUB_CLIENT_ID", None)
        server = subprocess.Popen([binary, "--port", str(port)], env=env,
                                  stdout=subprocess.PIPE, text=True)
        self.addCleanup(server.stdout.close)
        self.addCleanup(server.wait, 5)
        self.addCleanup(server.terminate)
        self.url = next(line.split()[-1] for line in server.stdout if "starbox_token=" in line)
        context = self.browser.new_context(reduced_motion="reduce")
        self.addCleanup(context.close)
        self.requests = []
        self.replies = {}
        self.errors = []
        context.route("**/*", self.route)
        self.page = context.new_page()
        self.page.set_default_timeout(6000)
        self.page.on("pageerror", lambda error: self.errors.append(str(error)))
        self.page.on("dialog", lambda dialog: dialog.accept())

    def tearDown(self):
        self.assertEqual(self.errors, [])

    def route(self, route):
        # Allow only the isolated server's UI and state file. No GitHub traffic.
        req = route.request
        url = urlsplit(req.url)
        if url.netloc != urlsplit(self.url).netloc:
            return route.abort()
        path = url.path
        if path in ("/", "/logo.svg", "/api/state", "/api/state/version"):
            return route.continue_()
        self.requests.append(path)
        if path in ("/api/backups", "/api/backups/restore"):
            return route.continue_()
        response = self.replies.get(path, {})
        if callable(response):
            return response(route)
        route.fulfill(json=response)

    def start(self, data):
        if data:
            self.state.write_text(json.dumps(data))
        self.page.goto(self.url, wait_until="networkidle")

    def disk(self):
        return json.loads(self.state.read_text())

    def import_data(self, data):
        self.page.set_input_files("#importFile", {
            "name": "catalog.json", "mimeType": "application/json",
            "buffer": json.dumps(data).encode(),
        })

    def test_catalog_layout_and_triage_navigation(self):
        self.start(catalog(6))
        p = self.page
        for width in (1440, 1024, 768, 390, 320):
            with self.subTest(width=width):
                p.set_viewport_size({"width": width, "height": 900})
                layout = p.evaluate("""() => {
                    const rect = selector => document.querySelector(selector).getBoundingClientRect();
                    return {
                        overflow: document.documentElement.scrollWidth - innerWidth,
                        insets: ['#viewTitle', '#healthFilter', '.card'].map(s => rect(s).left),
                        toolbar: ['#search', '#fileMenuBtn', '#helpBtn', '#themeBtn'].map(s => rect(s).top),
                        heights: [...document.querySelectorAll('.filterbar select,.filter-actions button,.viewtoggle')]
                            .map(el => el.getBoundingClientRect().height)
                    };
                }""")
                self.assertEqual(layout["overflow"], 0)
                self.assertEqual(len(set(layout["insets"])), 1)
                self.assertEqual(len(set(layout["toolbar"])), 1)
                self.assertEqual(set(layout["heights"]), {40})
        p.click("#triageBtn")
        expect(p.locator("#triageBack")).to_be_disabled()
        first = p.inner_text("#triage h2")
        p.click("#triageSkip")
        expect(p.locator("#triage h2")).not_to_have_text(first)
        p.click("#triageBack")
        expect(p.locator("#triage h2")).to_have_text(first)
        p.click("#triageCloseTop")
        expect(p.locator("#triage")).to_be_hidden()

    def test_desktop_update_and_browser_fallback(self):
        self.replies["/api/update"] = {
            "current": "2.22.0", "latest": "2.23.0", "update_available": True,
            "url": "https://github.com/Rxngo/starbox/releases/tag/v2.23.0",
            "notes": "Improved project search and keyboard navigation.",
        }
        self.start(catalog())
        p = self.page
        p.click("#toast .toast-action")
        expect(p.locator("#updateCheck")).to_be_enabled()
        expect(p.locator("#updateInstall")).to_have_count(0)
        expect(p.locator("#updateBody a")).to_have_attribute("href", self.replies["/api/update"]["url"])
        p.evaluate("""() => {
            window.calls = [];
            window.__TAURI__ = {core: {
                Channel: class {},
                invoke: (name, {version, token, progress}) => new Promise((resolve,reject) => {
                    calls.push([name,version,token === API_TOKEN]);
                    progress.onmessage(42);
                    window.failUpdate = () => reject("Signature verification failed.");
                })
            }};
            conflict = true;
            renderUpdateDialog();
        }""")
        p.click("#updateInstall")
        expect(p.locator("#installStatus")).to_contain_text("save conflict")
        self.assertEqual(p.evaluate("calls"), [])
        p.evaluate("conflict = false")
        p.click("#updateInstall")
        expect(p.locator("#installStatus")).to_contain_text("42%")
        p.keyboard.press("Escape")
        expect(p.locator("#updateClose")).to_be_disabled()
        self.assertEqual(p.evaluate("calls"), [["install_update", "2.23.0", True]])
        p.evaluate("failUpdate()")
        expect(p.locator("#installStatus")).to_contain_text("Signature verification failed.")
        expect(p.locator("#updateInstall")).to_be_enabled()
        expect(p.locator("#updateClose")).to_be_enabled()
        p.click("#updateClose")
        expect(p.locator("#updateDialog")).to_be_hidden()

    def test_update_toast_colors(self):
        self.replies["/api/update"] = {"latest": "3.0.0", "update_available": True}
        self.start(None)
        popup = self.page.locator("#toast")
        expect(popup).to_contain_text("3.0.0")
        expect(popup).to_have_css("background-color", "rgb(31, 122, 77)")
        expect(popup).to_have_css("color", "rgb(255, 255, 255)")
        expect(popup.get_by_text("Details")).to_have_css("color", "rgb(255, 255, 255)")

    def test_token_storage_failure(self):
        self.start(None)
        p = self.page
        p.click("#tokenSummary")
        p.evaluate("""() => {
            const write = Storage.prototype.setItem;
            Storage.prototype.setItem = function(key, value) {
                if (key === 'starbox.token') throw new Error('quota');
                return write.call(this, key, value);
            };
        }""")
        self.replies["/api/token-check"] = lambda route: route.abort()
        p.fill("#token", "fixture")
        expect(p.locator("#tokenMsg")).to_contain_text("Could not save", timeout=1800)
        expect(p.locator("#tokenSave")).to_be_enabled()
        self.assertIsNone(p.evaluate("localStorage.getItem('starbox.token')"))

    def test_token_visibility_toggle(self):
        self.start(None)
        p = self.page
        p.click("#tokenSummary")
        field = p.locator("#token")
        field.fill("fixture")
        expect(field).to_have_attribute("type", "password")
        p.get_by_role("button", name="Show token").click()
        expect(field).to_have_attribute("type", "text")
        expect(field).to_have_value("fixture")
        p.get_by_role("button", name="Hide token").press("Space")
        expect(field).to_have_attribute("type", "password")
        p.click("#tokenShow")
        p.click("#tokenClear")
        expect(field).to_have_attribute("type", "password")
        expect(p.get_by_role("button", name="Show token")).to_be_visible()

    def test_token_save_and_clear(self):
        self.replies["/api/token-check"] = {"login": "amy", "can_lists": True, "can_unstar": True}
        self.start(None)
        p = self.page
        p.click("#tokenSummary")
        p.fill("#token", " fixture ")
        p.click("#tokenSave")
        expect(p.locator("#tokenSave")).to_have_text("Saved")
        expect(p.locator("#tokenMsg")).to_contain_text("@amy")
        p.reload()
        p.click("#tokenSummary")
        expect(p.locator("#token")).to_have_value("fixture")
        expect(p.locator("#tokenSave")).to_have_text("Saved")
        p.fill("#token", "replacement")
        expect(p.locator("#tokenMsg")).not_to_contain_text("@amy")
        p.click("#tokenClear")
        p.wait_for_timeout(800)
        self.assertFalse(p.evaluate("localStorage.getItem('starbox.token')"))
        expect(p.locator("#tokenMsg")).to_be_empty()

    def test_close_before_first_note_reaches_disk(self):
        self.start(None)
        self.replies["/api/starred"] = catalog(200)
        p = self.page
        p.fill("#username", "amy")
        p.click("#loadStars")
        expect(p.locator("#syncNote")).to_contain_text("saved to")
        self.assertGreater(self.state.stat().st_size, 65536)
        self.assertTrue(p.evaluate("[...DATA_KEYS].every(k => localStorage.getItem(k) !== null)"))
        p.evaluate("openDrawer('team/project-1')")
        p.fill("#dNote", "just typed")
        p.goto("about:blank")
        self.assertFalse(self.disk()["personal"])
        p.goto(self.url)
        expect(p.locator("#syncNote")).to_contain_text("saved to")
        self.assertEqual(self.disk()["personal"]["1"]["note"], "just typed")
        self.assertFalse(p.evaluate("Object.keys(localStorage).some(k => k.startsWith('starbox.pending.'))"))

    def test_conflict_blocks_restore_and_preserves_draft(self):
        self.start(catalog())
        self.state.write_text(json.dumps(dict(catalog(), updated_at=11)))
        p = self.page
        p.evaluate("""async () => {
            await openDrawer('team/project-1');
            $('dNote').value = 'keep my draft';
            $('dNote').dispatchEvent(new Event('input'));
            closeDrawer();
            await restoreBackup({name:'state-2026-01-01.json', projects:1});
        }""")
        self.assertNotIn("/api/backups/restore", self.requests)
        self.assertTrue(p.is_visible("#saveConflict"))
        self.assertEqual(p.evaluate("personal[1].note"), "keep my draft")
        p.reload(wait_until="networkidle")
        self.assertTrue(p.is_visible("#saveConflict"))
        self.assertEqual(p.evaluate("personal[1].note"), "keep my draft")
        p.click("#loadDisk")
        expect(p.locator("#saveConflict")).to_be_hidden()
        self.assertEqual(p.evaluate("syncBase"), 11)
        self.assertEqual(p.evaluate("personal[1].note"), "original")

    def test_restore_waits_for_edits_made_during_a_save(self):
        self.start(catalog())
        self.assertTrue(self.page.evaluate("""async () => {
            const setNote = note => {
                personal[1].note = note;
                store("starbox.personal", JSON.stringify(personal));
            };
            setNote("first");
            const saving = syncState();
            setNote("second");
            const ready = flushStateBeforeRestore();
            await saving;
            return await ready;
        }"""))
        self.assertEqual(self.disk()["personal"]["1"]["note"], "second")

    def test_two_tabs_keep_separate_edits_on_conflict(self):
        self.start(catalog())
        other = self.page.context.new_page()
        other.goto(self.url, wait_until="networkidle")
        self.page.evaluate("""() => {
            personal[1].note = 'first tab draft';
            store('starbox.personal', JSON.stringify(personal));
            clearTimeout(syncTimer);
        }""")
        self.assertTrue(other.evaluate("""async () => {
            personal[1].note = 'second tab saved';
            store('starbox.personal', JSON.stringify(personal));
            return await syncState();
        }"""))
        expect(self.page.locator("#saveConflict")).to_be_visible()
        self.assertEqual(self.page.evaluate("personal[1].note"), "first tab draft")
        self.assertEqual(self.disk()["personal"]["1"]["note"], "second tab saved")
        self.page.click("#loadDisk")
        expect(self.page.locator("#saveConflict")).to_be_hidden()
        self.assertEqual(self.page.evaluate("personal[1].note"), "second tab saved")

    def test_restore_rechecks_version_and_rejects_late_refresh(self):
        self.start(catalog())
        snapshots = self.state.parent / "backups"
        snapshots.mkdir()
        name = "state-2025-01-01.json"
        (snapshots / name).write_text(json.dumps(dict(catalog(1), source="restored")))
        self.state.write_text(json.dumps(dict(catalog(), source="concurrent", updated_at=11)))
        p = self.page
        restore = "name => restoreBackup({name,projects:1})"
        p.evaluate(restore, name)
        self.assertEqual(self.disk()["source"], "concurrent")
        self.assertEqual(p.evaluate("syncBase"), 11)
        delayed = []
        self.replies["/api/starred"] = lambda route: delayed.append(route)
        with p.expect_request("**/api/starred?*"):
            p.click("#loadStars")
        p.evaluate(restore, name)
        delayed.pop().fulfill(json=catalog())
        expect(p.locator("#loadStars")).to_be_enabled()
        self.assertEqual(p.evaluate("[repos.length, source]"), [1, "restored"])
        self.assertEqual(self.disk()["source"], "restored")

    def test_unstar_needs_explicit_confirmation_for_the_same_id(self):
        self.start(catalog())
        p = self.page
        p.evaluate("""async () => {
            $('token').value = 'fixture';
            await openDrawer('team/project-1');
            repos = repos.map(r => ({...r}));
            const original = window.confirm;
            window.confirm = () => false;
            await $('dUnstar').onclick();
            window.confirm = original;
        }""")
        self.assertNotIn("/api/unstar", self.requests)
        self.assertEqual(p.evaluate("personal[1].note"), "original")
        self.replies["/api/unstar"] = {"unstarred": 0, "confirmed": []}
        p.evaluate("$('dUnstar').onclick()")
        self.assertEqual(p.evaluate("personal[1].tags"), ["keep"])
        self.replies["/api/unstar"] = {"unstarred": 1, "confirmed": ["team/project-1"]}
        p.evaluate("$('dUnstar').onclick()")
        self.assertEqual(p.evaluate("repos.map(r => r.id)"), [2])
        self.assertIsNone(p.evaluate("personal[1]"))

    def test_partial_refresh_and_failed_user_do_not_change_catalog(self):
        before = catalog(300)
        self.start(before)
        self.replies["/api/starred"] = dict(catalog(100), partial=True,
                                             errors=[{"input": "page 2", "error": "timeout"}])
        p = self.page
        p.fill("#username", "bob")
        p.evaluate("loadStars()")
        self.assertEqual(p.evaluate("repos.length"), 300)
        self.assertFalse(p.inner_text("#diffbar"))
        self.assertEqual(p.evaluate("lastLoad"), before["lastLoad"])
        p.evaluate("""async () => {
            personal[1].note = "after failure";
            store("starbox.personal", JSON.stringify(personal));
            await syncState();
        }""")
        self.assertEqual(self.disk()["username"], "amy")
        self.assertEqual(len(self.disk()["repos"]), 300)

    def test_bad_import_cannot_replace_projects_or_notes(self):
        self.start(catalog())
        for data in [{"repos": [{}], "personal": {}}, dict(catalog(), source=123),
                     dict(catalog(), personal=[]), dict(catalog(), repos=[{}, {"full_name": "a/b"}])]:
            self.import_data(data)
            expect(self.page.locator("#toast")).to_contain_text("export")
            self.page.click("#toast")
            self.assertEqual(self.page.evaluate("[repos.length,personal[1].note,isDirty()]"),
                             [2, "original", False])

    def test_late_refresh_after_import(self):
        self.start(catalog())
        delayed = []
        self.replies["/api/starred"] = lambda route: delayed.append(route)
        with self.page.expect_request("**/api/starred?*"):
            self.page.click("#loadStars")
        self.import_data([{"id": 99, "full_name": "team/new"}])
        expect(self.page.locator('.card[data-repo="team/new"]')).to_be_visible()
        delayed.pop().fulfill(json=catalog())
        expect(self.page.locator("#loadStars")).to_be_enabled()
        self.assertEqual(self.page.evaluate("repos[0].id"), 99)
        self.assertTrue(self.page.is_enabled("#loadStars"))

    def test_list_batches_and_retry_only_unfinished_items(self):
        self.start(catalog(1001))
        batches = []

        def sync(route):
            body = route.request.post_data_json
            names = [row["repo"] for row in body["items"]]
            batches.append(names)
            done = [] if len(batches) == 2 else names
            route.fulfill(json={"synced": len(done), "confirmed": done, "errors": []})

        self.replies["/api/lists-sync"] = sync
        p = self.page
        p.evaluate("async () => { $('token').value='fixture'; await $('listsBtn').onclick(); }")
        self.assertIn("1 unfinished", p.inner_text("#toast"))
        p.click("#toast .toast-action")
        expect(p.locator("#toast")).to_contain_text("Synced 1 of 1")
        self.assertEqual([len(b) for b in batches], [1000, 1, 1])
        self.assertEqual(batches[2], ["team/project-1001"])

    def test_quick_actions_pins_and_palette(self):
        self.start(catalog(4))
        p = self.page
        p.evaluate("""() => Object.defineProperty(navigator, 'clipboard', {
            value: {writeText: async text => { window.copied = text; }}
        })""")
        first = p.locator(".card").first
        first.hover()
        first.locator('[data-tool="link"]').click()
        self.assertEqual(p.evaluate("copied"), "https://github.com/team/project-1")
        first.locator('[data-tool="clone"]').click()
        self.assertEqual(p.evaluate("copied"), "git clone https://github.com/team/project-1.git")
        expect(first.locator(".quick a")).to_have_attribute("href", "https://github.com/team/project-1")
        first.locator("[data-quick-status]").select_option("using")
        expect(first.locator(".status-chip")).to_have_text("Using It")
        for i in range(2):
            card = p.locator(".card").nth(i)
            card.hover()
            card.locator('[data-tool="pin"]').click()
        grips = p.locator('#pins [data-tool="grip"]')
        grips.first.drag_to(grips.last)
        expect(p.locator("#pins .cat").first).to_have_text("team/project-2")
        p.fill("#search", "no-matches")
        expect(p.locator(".card")).to_have_count(0)
        p.locator("#pins .cat").first.click()
        expect(p.locator("#drawerTitle")).to_have_text("project-2")
        p.keyboard.press("Escape")
        p.keyboard.press("Control+k")
        expect(p.locator(".palette-item").first).to_contain_text("project-2")
        p.fill("#paletteInput", "does-not-exist")
        expect(p.locator("#paletteHint")).to_be_visible()
        expect(p.locator("#paletteHint")).to_contain_text("No matches")
        p.fill("#paletteInput", "project-4")
        p.keyboard.press("Enter")
        expect(p.locator("#drawerTitle")).to_have_text("project-4")
        p.keyboard.press("Control+k")
        p.fill("#paletteInput", "All Projects")
        p.keyboard.press("Enter")
        expect(p.locator(".card")).to_have_count(4)
        p.reload(wait_until="networkidle")
        expect(p.locator("#pins .cat").first).to_have_text("team/project-2")
        p.locator('#pins [data-tool="pin"]').first.click()
        expect(p.locator("#pins .cat")).to_have_count(1)
        expect(first.locator(".status-chip")).to_have_text("Using It")

    def test_restore_workspace_and_reset(self):
        data = catalog(60)
        for r in data["repos"]:
            r["language"] = "Rust"
        self.start(data)
        p = self.page
        p.click("#viewList")
        p.click('[data-cat="Other"]')
        p.fill("#search", "team")
        p.select_option("#langFilter", "Rust")
        p.select_option("#statusFilter", "none")
        p.select_option("#sort", "name")
        p.locator(".card .name").nth(15).click()
        project = p.inner_text("#drawerTitle")
        top = p.evaluate("$('scroll').scrollTop")
        self.assertGreater(top, 0)
        p.reload(wait_until="networkidle")
        expect(p.locator("#drawerTitle")).to_have_text(project)
        expect(p.locator("#viewTitle")).to_have_text("Other")
        expect(p.locator("#search")).to_have_value("team")
        expect(p.locator("#langFilter")).to_have_value("Rust")
        expect(p.locator("#statusFilter")).to_have_value("none")
        expect(p.locator("#sort")).to_have_value("name")
        expect(p.locator("#viewList")).to_have_attribute("aria-pressed", "true")
        self.assertAlmostEqual(p.evaluate("$('scroll').scrollTop"), top, delta=2)
        p.click("#drawerClose")
        self.replies["/api/starred"] = data
        p.evaluate("loadStars(true)")
        expect(p.locator("#langFilter")).to_have_value("Rust")
        expect(p.locator("#search")).to_have_value("team")
        p.click('[data-cat=""]')
        expect(p.locator("#search")).to_have_value("")
        expect(p.locator("#langFilter")).to_have_value("")
        expect(p.locator("#sort")).to_have_value("stars")
        self.assertEqual(p.evaluate("$('scroll').scrollTop"), 0)

    def test_pins_follow_renames_and_palette_keyboard_navigation(self):
        data = catalog()
        self.start(data)
        p = self.page
        p.locator(".card").first.hover()
        p.locator('.quick [data-tool="pin"]').first.click()
        data["repos"][0]["full_name"] = "another/renamed"
        self.replies["/api/starred"] = data
        p.evaluate("loadStars(true)")
        expect(p.locator("#pins .cat")).to_have_text("another/renamed")
        p.click("#fileMenuBtn")
        p.click("#quickOpen")
        expect(p.locator("#paletteInput")).to_be_focused()
        p.fill("#paletteInput", "View")
        p.keyboard.press("ArrowDown")
        p.keyboard.press("Enter")
        expect(p.locator("#viewList")).to_have_attribute("aria-pressed", "true")
        p.keyboard.press("Control+k")
        p.fill("#paletteInput", "Other")
        p.keyboard.press("Enter")
        expect(p.locator("#viewTitle")).to_have_text("Other")
        p.keyboard.press("Control+k")
        p.fill("#paletteInput", "Triage")
        p.keyboard.press("Enter")
        expect(p.locator("#triage")).to_be_visible()

    def test_smart_collections(self):
        data = catalog(3)
        data["repos"][0]["archived"] = True
        self.start(data)
        p = self.page
        p.click("#saveCollection")
        p.select_option("#collectionPreset", label="Needs Attention")
        expect(p.locator("#collectionCount")).to_contain_text("1 matching project")
        p.fill("#collectionName", "Review")
        p.fill("#collectionQuery", "")
        p.select_option("#ruleAdd", "health:archived")
        p.select_option("#ruleJoin", label="Or")
        p.select_option("#ruleAdd", "status:using")
        expect(p.locator("#collectionQuery")).to_have_value("health:archived | status:using")
        p.click("#collectionSave")
        expect(p.locator(".card")).to_have_count(1)
        p.click('[data-cat=""]')
        p.locator(".card").nth(1).hover()
        p.locator("[data-quick-status]").nth(1).select_option("using")
        expect(p.locator("#collections .n")).to_have_text("2")
        p.keyboard.press("Control+k")
        p.fill("#paletteInput", "Review")
        p.keyboard.press("Enter")
        expect(p.locator(".card")).to_have_count(2)
        p.click("[data-edit]")
        p.fill("#collectionName", "In Use")
        p.fill("#collectionQuery", "status:using")
        p.click("#collectionSave")
        expect(p.locator("#viewTitle")).to_have_text("In Use")
        expect(p.locator(".card")).to_have_count(1)
        p.click("[data-edit]")
        p.click("#deleteCollection")
        expect(p.locator("[data-collection]")).to_have_count(0)
        expect(p.locator(".card")).to_have_count(3)

    def test_no_status_collection_and_legacy_query(self):
        data = catalog()
        data["personal"]["1"]["status"] = "reference"
        self.start(data)
        p = self.page
        p.select_option("#statusFilter", "none")
        p.click("#saveCollection")
        p.click("#collectionSave")
        self.assertEqual(p.evaluate("collections[0].query"), "no:status")
        self.assertEqual(p.evaluate("countMatches('status:none')"), 1)
        self.assertEqual(p.evaluate("countMatches('no:status')"), 1)

    def test_stale_threshold_and_one_inbox_write_per_refresh(self):
        data = catalog(1)
        data["repos"][0]["pushed_at"] = time.strftime("%Y-%m-%dT%H:%M:%SZ",
                                                       time.gmtime(time.time() - 731 * 86400))
        self.start(data)
        self.replies["/api/starred"] = data
        p = self.page
        p.evaluate("""async () => {
            lastLoad = Date.now() - 2 * 864e5;
            await loadStars();
        }""")
        self.assertEqual(p.evaluate("inbox.entries[0].text"), "project-1 went stale")
        self.replies["/api/starred"] = catalog(4000)
        writes = p.evaluate("""async () => {
            const old = Storage.prototype.setItem;
            let count = 0;
            Storage.prototype.setItem = function(key, value) {
                if(key === "starbox.inbox") count++;
                old.call(this, key, value);
            };
            await loadStars();
            return count;
        }""")
        self.assertEqual(writes, 1)
        self.assertEqual(p.evaluate("inbox.entries.length"), 200)

    def test_first_release_after_successful_empty_check(self):
        self.start(catalog())
        p = self.page
        p.evaluate("personal[1].status = 'want'")
        for tag in ["", "v1", "v1", "v2"]:
            self.replies["/api/releases"] = {"auth": True, "releases": [
                {"repo": "team/project-1", "tag": tag}]}
            p.evaluate("async () => { localStorage.removeItem('starbox.releaseCheck'); await checkReleases(); }")
        self.assertEqual(p.evaluate("inbox.entries.map(e => e.tag)"), ["v2", "v1"])


if __name__ == "__main__":
    unittest.main()
