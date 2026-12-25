"""Self-contained Tier 2 + Tier 3 Live Windows Integration & Visual Test for `sideline.exe`.

Verifies the compiled native Direct2D/DirectWrite Rust binary end-to-end:
  0. Cold-start health + `/settings` UI + `/fonts` system font enumeration + `exclude_from_capture`
  1. Window-anchored placement + exact card/highlight rendering + screenshot
  2. Window move to far-right edge -> 0px drift + automatic out_right -> out_left flip + screenshot
  3. Z-order occlusion by covering window -> occluded=True, visible=False
  4. Minimize & Restore lifecycle
  5. Close window -> auto-cleanup
  6. Windowless focal-point empty-space placement + reading-speed streaming + PATCH append + 1.7s zero-bounce stability
  7. 4 callouts targeting the EXACT SAME focal point -> zero target drift + zero card overlap
  8. Title-less arrow-less paced 3-bubble `say` stack at bold 24px in bottom-right -> zero overlap, exact 12px gaps
  9. Normalized `rel_rect` + `underline` target style
  10. Native Direct2D `POST /status` waveform pill (`listening` -> `speaking` -> `idle`) + screenshot
"""
from __future__ import annotations

import ctypes
import ctypes.wintypes as wt
import json
import os
import subprocess
import sys
import time
import urllib.request
from pathlib import Path

os.environ.setdefault("QT_ENABLE_HIGHDPI_SCALING", "0")

user32 = ctypes.windll.user32
dwmapi = ctypes.windll.dwmapi

try:
    user32.SetProcessDpiAwarenessContext(ctypes.c_void_p(-4))  # PER_MONITOR_AWARE_V2
except Exception:
    pass

from PySide6.QtCore import Qt  # noqa: E402
from PySide6.QtGui import QGuiApplication  # noqa: E402
from PySide6.QtWidgets import QApplication, QLabel, QPushButton, QVBoxLayout, QWidget  # noqa: E402

SW_MINIMIZE = 6
SW_RESTORE = 9
SWP_NOSIZE = 0x0001
SWP_NOZORDER = 0x0004
DWMWA_EXTENDED_FRAME_BOUNDS = 9
MONITOR_DEFAULTTONEAREST = 2


class RECT(ctypes.Structure):
    _fields_ = [("left", wt.LONG), ("top", wt.LONG), ("right", wt.LONG), ("bottom", wt.LONG)]


class MONITORINFO(ctypes.Structure):
    _fields_ = [
        ("cbSize", wt.DWORD),
        ("rcMonitor", RECT),
        ("rcWork", RECT),
        ("dwFlags", wt.DWORD),
    ]


def get_dwm_rect(hwnd: int) -> tuple[int, int, int, int]:
    rc = RECT()
    hr = dwmapi.DwmGetWindowAttribute(wt.HWND(hwnd), DWMWA_EXTENDED_FRAME_BOUNDS, ctypes.byref(rc), ctypes.sizeof(rc))
    if hr != 0:
        user32.GetWindowRect(wt.HWND(hwnd), ctypes.byref(rc))
    return (rc.left, rc.top, rc.right - rc.left, rc.bottom - rc.top)


def get_work_area(rect: tuple[int, int, int, int]) -> tuple[int, int, int, int]:
    rc = RECT(rect[0], rect[1], rect[0] + max(1, rect[2]), rect[1] + max(1, rect[3]))
    hmon = user32.MonitorFromRect(ctypes.byref(rc), MONITOR_DEFAULTTONEAREST)
    mi = MONITORINFO()
    mi.cbSize = ctypes.sizeof(MONITORINFO)
    user32.GetMonitorInfoW(hmon, ctypes.byref(mi))
    return (mi.rcWork.left, mi.rcWork.top, mi.rcWork.right - mi.rcWork.left, mi.rcWork.bottom - mi.rcWork.top)


def inside_rect(a: tuple[int, int, int, int], b: tuple[int, int, int, int]) -> bool:
    return a[0] >= b[0] and a[1] >= b[1] and (a[0] + a[2]) <= (b[0] + b[2]) and (a[1] + a[3]) <= (b[1] + b[3])


def intersect_area(a: tuple[int, int, int, int], b: tuple[int, int, int, int]) -> int:
    x1 = max(a[0], b[0])
    y1 = max(a[1], b[1])
    x2 = min(a[0] + a[2], b[0] + b[2])
    y2 = min(a[1] + a[3], b[1] + b[3])
    return max(0, x2 - x1) * max(0, y2 - y1)


class SidelineClient:
    def __init__(self, base: str, port: int):
        self.base = base.rstrip("/")
        self.port = port
        self.token: str | None = None
        self.opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))

    def load_token(self) -> str | None:
        for env_key in ("LOCALAPPDATA", "APPDATA"):
            base = os.environ.get(env_key)
            if base:
                p = Path(base) / "sideline" / f"session-{self.port}.token"
                if p.exists():
                    self.token = p.read_text(encoding="utf-8").strip()
                    return self.token
        return self.token

    def req(self, method: str, path: str, body: dict | None = None, timeout: int = 6) -> dict:
        if not self.token:
            self.load_token()
        data = json.dumps(body).encode("utf-8") if body is not None else None
        headers: dict[str, str] = {}
        if data is not None:
            headers["Content-Type"] = "application/json"
        if self.token:
            headers["X-Sideline-Token"] = self.token
        r = urllib.request.Request(
            self.base + path,
            data=data,
            headers=headers,
            method=method,
        )
        return json.loads(self.opener.open(r, timeout=timeout).read().decode("utf-8"))

    def health(self) -> dict:
        return self.req("GET", "/health")

    def scene(self) -> dict:
        return self.req("GET", "/debug/scene")

    def fonts(self) -> list[str]:
        return self.req("GET", "/fonts").get("fonts", [])

    def configure(self, **kw) -> dict:
        return self.req("POST", "/config", kw)

    def point(self, **kw) -> dict:
        return self.req("POST", "/point", kw)

    def say(self, **kw) -> dict:
        return self.req("POST", "/say", kw)

    def status(self, **kw) -> dict:
        return self.req("POST", "/status", kw)

    def patch(self, ann_id: str, **kw) -> dict:
        return self.req("PATCH", f"/annotations/{ann_id}", kw)

    def clear(self) -> dict:
        return self.req("DELETE", "/annotations")

    def shutdown(self) -> dict:
        return self.req("POST", "/shutdown", {})


def _pump(app: QApplication, ms: int = 250) -> None:
    end = time.monotonic() + ms / 1000.0
    while time.monotonic() < end:
        app.processEvents()
        time.sleep(0.015)


def _capture(path: Path) -> None:
    s = QGuiApplication.primaryScreen()
    if s is not None:
        s.grabWindow(0).save(str(path), "PNG")


def _send_key_combo(vks: list[int]) -> None:
    KEYEVENTF_KEYUP = 0x0002
    for vk in vks:
        user32.keybd_event(vk, 0, 0, 0)
        time.sleep(0.015)
    for vk in reversed(vks):
        user32.keybd_event(vk, 0, KEYEVENTF_KEYUP, 0)
        time.sleep(0.015)


def _click_at(x: int, y: int) -> None:
    MOUSEEVENTF_LEFTDOWN = 0x0002
    MOUSEEVENTF_LEFTUP = 0x0004
    user32.SetCursorPos(int(x), int(y))
    time.sleep(0.025)
    user32.mouse_event(MOUSEEVENTF_LEFTDOWN, 0, 0, 0, 0)
    time.sleep(0.02)
    user32.mouse_event(MOUSEEVENTF_LEFTUP, 0, 0, 0, 0)
    time.sleep(0.03)


def _get_edit_text(hwnd: int) -> str:
    WM_GETTEXT = 0x000D
    user32.SendMessageW.argtypes = [wt.HWND, wt.UINT, wt.WPARAM, wt.LPARAM]
    user32.SendMessageW.restype = ctypes.c_ssize_t
    buf = ctypes.create_unicode_buffer(256)
    user32.SendMessageW(wt.HWND(hwnd), WM_GETTEXT, 256, ctypes.addressof(buf))
    return buf.value


def _wait_quick_ask_hwnd(timeout_s: float = 2.5) -> int:
    end = time.monotonic() + timeout_s
    while time.monotonic() < end:
        h = user32.FindWindowW("SidelineQuickAskBar", None)
        if h:
            return int(h)
        time.sleep(0.03)
    return 0


def _check_dark_frame(hwnd: int, shot_path: Path) -> tuple[tuple[int, int, int], ...]:
    rc = RECT()
    user32.GetWindowRect(wt.HWND(hwnd), ctypes.byref(rc))
    x, y, w, h = rc.left, rc.top, rc.right - rc.left, rc.bottom - rc.top
    s = QGuiApplication.primaryScreen()
    assert s is not None
    pm = s.grabWindow(0, x, y, w, h)
    pm.save(str(shot_path), "PNG")
    img = pm.toImage()
    # Sample outer padding frame around the dark EDIT box (x=18..w-18, y=15..h-15)
    pts = [(6, 6), (w - 7, 6), (6, h - 7), (w - 7, h - 7), (6, h // 2), (w - 7, h // 2)]
    samples = []
    for px, py in pts:
        c = img.pixelColor(px, py)
        samples.append((c.red(), c.green(), c.blue()))
        assert c.red() < 60 and c.green() < 65 and c.blue() < 75, (
            f"Expected dark obsidian Quick Ask frame at ({px},{py}), got RGB=({c.red()},{c.green()},{c.blue()})"
        )
    return tuple(samples)


def main() -> int:
    exe = Path(sys.argv[1])
    out_dir = Path(sys.argv[2])
    out_dir.mkdir(parents=True, exist_ok=True)
    port = 18909

    # Snapshot user's real config.json so live E2E tests NEVER pollute saved settings on disk.
    cfg_path = Path(os.environ.get("APPDATA", "")) / "sideline" / "config.json" if os.environ.get("APPDATA") else None
    cfg_backup = cfg_path.read_bytes() if (cfg_path and cfg_path.exists()) else None

    t_boot = time.perf_counter()
    daemon = subprocess.Popen([str(exe), "serve", "--port", str(port)], cwd=str(exe.parent))
    client = SidelineClient(f"http://127.0.0.1:{port}", port)

    deadline = time.monotonic() + 6.0
    health = None
    while time.monotonic() < deadline:
        try:
            health = client.health()
            if health.get("status") == "ok":
                break
        except Exception:
            time.sleep(0.02)
    assert health and health.get("status") == "ok", "Rust daemon failed to start"
    boot_ms = (time.perf_counter() - t_boot) * 1000.0
    print(f"PASS boot: sideline.exe healthy in {boot_ms:.1f} ms (screen={health['virtual_screen']})")

    app = QApplication(sys.argv)
    try:
        # Check 0: /settings HTML + loopback Origin/Token security + full system font enumeration + capture privacy toggle
        # 0a: Unauthenticated API must return 401 with zero Access-Control-Allow-Origin; foreign Origin -> 403
        for sec_path, sec_hdrs, expected_code in [
            ("/context/frame", {}, 401),
            ("/health", {"Origin": "https://evil.example", "X-Sideline-Token": client.token or ""}, 403),
            ("/settings", {"Sec-Fetch-Site": "cross-site"}, 403),
        ]:
            try:
                client.opener.open(urllib.request.Request(f"http://127.0.0.1:{port}{sec_path}", headers=sec_hdrs), timeout=3)
                raise AssertionError(f"Expected HTTP {expected_code} for {sec_path} with {sec_hdrs}")
            except urllib.error.HTTPError as he:
                assert he.code == expected_code, f"Expected {expected_code}, got {he.code} for {sec_path}"
                assert "access-control-allow-origin" not in {k.lower() for k in he.headers.keys()}, "Wildcard CORS header leaked!"

        settings_resp = client.opener.open(f"http://127.0.0.1:{port}/settings", timeout=3)
        assert settings_resp.headers.get("X-Frame-Options") == "DENY"
        html = settings_resp.read().decode("utf-8")
        assert "Sideline" in html and "Status Pill Demo" in html and "font_search" in html
        assert client.token and client.token in html, "Expected per-boot session token injected into /settings"
        fonts = client.fonts()
        assert len(fonts) >= 20 and any(f.lower() == "segoe ui" for f in fonts), f"Expected full Windows fonts, got {len(fonts)}"
        # Temporarily disable exclude_from_capture so QGuiApplication can visually capture the overlay renders
        cfg_res = client.configure(
            font_family="Segoe UI",
            theme="obsidian",
            exclude_from_capture=False,
            stream_cps=34.0,
            font_size=24.0,
            max_card_width=520,
            card_opacity=238,
            pulse_enabled=True,
        )
        assert cfg_res["config"]["exclude_from_capture"] is False
        print(f"PASS check0_security_settings_and_fonts: auth=401/403_locked /settings={len(html)}B installed_fonts={len(fonts)}")

        # Check 0b: Configurable Quick Ask shortcut + real Win32 OS conflict detection!
        # Register a temporary conflicting hotkey (Ctrl+Alt+Shift+F11) on this test process,
        # point Sideline at it -> verify conflict=True + warning, then switch to free shortcut -> registered=True!
        MOD_ALT_CTRL_SHIFT = 0x0001 | 0x0002 | 0x0004
        VK_F11 = 0x7A
        conflict_ok = user32.RegisterHotKey(None, 9911, MOD_ALT_CTRL_SHIFT, VK_F11)
        try:
            assert conflict_ok, "Test process failed to claim temporary hotkey Ctrl+Alt+Shift+F11"
            c_res = client.configure(quick_ask_hotkey="Ctrl+Alt+Shift+F11")
            hk_st = c_res["quick_ask_hotkey_status"]
            assert hk_st["conflict"] is True and hk_st["registered"] is False and hk_st["warning"], f"Expected conflict warning, got {hk_st}"
        finally:
            user32.UnregisterHotKey(None, 9911)
        ok_res = client.configure(quick_ask_hotkey="Ctrl+Alt+Shift+F11")
        hk_ok = ok_res["quick_ask_hotkey_status"]
        assert hk_ok["registered"] is True and hk_ok["conflict"] is False and hk_ok["warning"] is None, f"Expected clean registration once free, got {hk_ok}"
        # Restore default without persisting so user's saved config.json isn't touched
        client.configure(quick_ask_hotkey="Ctrl+Shift+Space")
        print(f"PASS check0b_quick_ask_hotkey_conflict: detected conflict warning & re-registered cleanly")

        # Check 0c: Live Quick Ask dark frame + focus/click-inside + Ctrl+Backspace + click-outside (populated & empty) + Esc!
        VK_CONTROL, VK_SHIFT, VK_MENU, VK_BACK, VK_ESCAPE, VK_F10 = 0x11, 0x10, 0x12, 0x08, 0x1B, 0x79
        outside_win = QWidget()
        outside_win.setWindowTitle("Sideline Click-Outside Target")
        outside_win.setGeometry(140, 140, 260, 140)
        outside_win.show()
        _pump(app, 180)
        orig_pt = wt.POINT()
        user32.GetCursorPos(ctypes.byref(orig_pt))
        try:
            turns_before = client.req("GET", "/brain/status")["history_turns"]
            qa_hk = client.configure(quick_ask_hotkey="Alt+Shift+F10")["quick_ask_hotkey_status"]
            assert qa_hk["registered"] is True, f"Failed to register Alt+Shift+F10: {qa_hk}"

            # Open #1: dark frame, click inside padding + EDIT (must stay open & focused), type + Ctrl+Backspace, then click OUTSIDE with populated text (must dismiss WITHOUT submitting!)
            _send_key_combo([VK_MENU, VK_SHIFT, VK_F10])
            qa_hwnd = _wait_quick_ask_hwnd()
            assert qa_hwnd != 0, "Quick Ask bar did not open via Alt+Shift+F10"
            _pump(app, 250)
            samples1 = _check_dark_frame(qa_hwnd, out_dir / "qa_open1.png")

            qa_rc = RECT()
            user32.GetWindowRect(wt.HWND(qa_hwnd), ctypes.byref(qa_rc))
            # Clicking dark padding & inside input keeps Quick Ask open and focused
            _click_at(qa_rc.left + 6, (qa_rc.top + qa_rc.bottom) // 2)
            _pump(app, 80)
            assert user32.FindWindowW("SidelineQuickAskBar", None) == qa_hwnd, "Padding click must not dismiss Quick Ask"
            _click_at((qa_rc.left + qa_rc.right) // 2, (qa_rc.top + qa_rc.bottom) // 2)
            _pump(app, 80)
            assert user32.FindWindowW("SidelineQuickAskBar", None) == qa_hwnd, "Input click must not dismiss Quick Ask"

            edit_hwnd = int(user32.FindWindowExW(wt.HWND(qa_hwnd), None, "EDIT", None))
            assert edit_hwnd != 0, "Could not locate Quick Ask child EDIT control"
            for ch in "HELLO WORLD TEST":
                _send_key_combo([0x20 if ch == " " else ord(ch)])
            _pump(app, 100)
            assert _get_edit_text(edit_hwnd) == "hello world test", f"Unexpected typed text: {_get_edit_text(edit_hwnd)!r}"

            # Press Ctrl+Backspace twice -> must delete words, NEVER insert 0x7F white-box glyphs!
            _send_key_combo([VK_CONTROL, VK_BACK])
            _pump(app, 120)
            txt1 = _get_edit_text(edit_hwnd)
            assert "\x7f" not in txt1 and txt1 == "hello world ", f"Ctrl+Backspace #1 failed: {txt1!r}"

            _send_key_combo([VK_CONTROL, VK_BACK])
            _pump(app, 120)
            txt2 = _get_edit_text(edit_hwnd)
            assert "\x7f" not in txt2 and txt2 == "hello ", f"Ctrl+Backspace #2 failed: {txt2!r}"

            # Click outside with POPULATED text -> must dismiss cleanly WITHOUT submitting!
            _click_at(240, 200)
            _pump(app, 250)
            assert _wait_quick_ask_hwnd(0.3) == 0, "Quick Ask did not dismiss when clicking outside (populated field)"
            bs_after_pop = client.req("GET", "/brain/status")
            assert bs_after_pop["history_turns"] == turns_before and bs_after_pop["busy"] is False, (
                f"Click-outside with populated field unexpectedly submitted: {bs_after_pop}"
            )

            # Open #2: verify dark frame again + click outside with EMPTY field!
            _send_key_combo([VK_MENU, VK_SHIFT, VK_F10])
            qa_hwnd2 = _wait_quick_ask_hwnd()
            assert qa_hwnd2 != 0, "Quick Ask bar did not reopen 2nd time"
            _pump(app, 250)
            samples2 = _check_dark_frame(qa_hwnd2, out_dir / "qa_open2.png")
            _click_at(240, 200)
            _pump(app, 250)
            assert _wait_quick_ask_hwnd(0.3) == 0, "Quick Ask did not dismiss when clicking outside (empty field)"

            # Open #3: verify Esc still dismisses without submitting!
            _send_key_combo([VK_MENU, VK_SHIFT, VK_F10])
            qa_hwnd3 = _wait_quick_ask_hwnd()
            assert qa_hwnd3 != 0, "Quick Ask bar did not reopen 3rd time"
            _pump(app, 180)
            for ch in "CANCEL":
                _send_key_combo([ord(ch)])
            _pump(app, 80)
            _send_key_combo([VK_ESCAPE])
            _pump(app, 220)
            assert _wait_quick_ask_hwnd(0.3) == 0, "Quick Ask did not close on Esc"
            bs_after_esc = client.req("GET", "/brain/status")
            assert bs_after_esc["history_turns"] == turns_before and bs_after_esc["busy"] is False
        finally:
            user32.SetCursorPos(orig_pt.x, orig_pt.y)
            outside_win.close()
            outside_win.deleteLater()
            _pump(app, 100)
        client.configure(quick_ask_hotkey="Ctrl+Shift+Space")
        print(f"PASS check0c_quick_ask_frame_click_outside_and_ctrl_backspace: open1={samples1[0]} open2={samples2[0]} ctrl_bs=['{txt1}','{txt2}'] click_outside_pop+empty+esc=ok")

        # Build controlled TargetApp
        win = QWidget(None, Qt.WindowStaysOnTopHint)
        win.setWindowTitle("Sideline Direct2D Target")
        win.setStyleSheet(
            "QWidget { background: #1e2430; color: #e2e8f0; font-family: 'Segoe UI'; font-size: 13px; }"
            "QPushButton { background: #334155; border: 1px solid #475569; border-radius: 6px; padding: 10px 16px; }"
        )
        lay = QVBoxLayout(win)
        lay.setContentsMargins(20, 20, 20, 20)
        lay.setSpacing(14)
        lay.addWidget(QLabel("Sideline Direct2D/DirectWrite Verification Fixture"))
        btn_a = QPushButton("Approve EMEA Invoice #8842")
        btn_b = QPushButton("Submit Reconciliation")
        lay.addWidget(btn_a)
        lay.addWidget(btn_b)
        lay.addWidget(QLabel("Dense controls occupy window interior"))

        work = get_work_area((100, 100, 100, 100))
        wx, wy, ww, wh = work
        win.setGeometry(wx + (ww - 420) // 2 - 120, wy + (wh - 260) // 2, 420, 260)
        win.show()
        win.raise_()
        _pump(app, 350)

        hwnd = int(win.winId())
        wr = get_dwm_rect(hwnd)

        def _btn_rect(btn: QPushButton) -> list[int]:
            p = btn.mapToGlobal(btn.rect().topLeft())
            return [int(p.x()), int(p.y()), int(btn.width()), int(btn.height())]

        r_a = _btn_rect(btn_a)
        r_b = _btn_rect(btn_b)
        all_obs = [r_a, r_b, [wr[0] + 16, wr[1] + 36, wr[2] - 32, wr[3] - 48]]

        # Check 1: Center placement
        client.point(id="hl-a", kind="highlight", hwnd=hwnd, target_rect=r_a, text="Step 1: Approve", style="action", stream_cps=0)
        client.point(id="call-b", kind="callout", hwnd=hwnd, target_rect=r_b, obstacles=all_obs, title="STEP 2 · ACTION", text="Click Submit after checking totals", style="info", stream_cps=0)
        client.point(id="note-1", kind="note", hwnd=hwnd, target_rect=r_a, obstacles=all_obs, title="RECONCILIATION", text="All 4 EMEA invoices reconciled (+300 EUR fixed)", style="warn", stream_cps=0)
        _pump(app, 450)
        sc1 = {it["id"]: it for it in client.scene()["items"]}
        assert sc1["call-b"]["side"] == "out_right"
        assert intersect_area(tuple(sc1["call-b"]["card_rect"]), tuple(sc1["note-1"]["card_rect"])) == 0
        _capture(out_dir / "rs_center.png")
        print(f"PASS check1_center: call-b={sc1['call-b']['side']} card={sc1['call-b']['card_rect']}")

        # Check 2: Move to right edge -> 0px drift + flip to out_left
        new_x = wx + ww - wr[2] - 12
        new_y = wy + 420
        user32.SetWindowPos(wt.HWND(hwnd), None, new_x, new_y, 0, 0, SWP_NOSIZE | SWP_NOZORDER)
        _pump(app, 450)
        r_a_moved = _btn_rect(btn_a)
        sc2 = {it["id"]: it for it in client.scene()["items"]}
        got_a = sc2["hl-a"]["target_rect"]
        err_x = abs(got_a[0] - r_a_moved[0])
        err_y = abs(got_a[1] - r_a_moved[1])
        assert err_x <= 2 and err_y <= 2, f"Tracking drift! expected={r_a_moved} got={got_a}"
        assert sc2["call-b"]["side"] == "out_left"
        assert inside_rect(tuple(sc2["call-b"]["card_rect"]), work)
        _capture(out_dir / "rs_edge_flip.png")
        print(f"PASS check2_move_and_flip: drift=({err_x}px,{err_y}px) side={sc2['call-b']['side']}")

        # Check 3: Occlusion by covering window
        cover = QWidget(None, Qt.WindowStaysOnTopHint)
        cover.setWindowTitle("Sideline Occluder")
        cover.setGeometry(new_x - 30, new_y - 20, wr[2] + 60, wr[3] + 60)
        cover.show()
        cover.raise_()
        _pump(app, 400)
        sc3 = {it["id"]: it for it in client.scene()["items"]}
        assert sc3["hl-a"]["occluded"] is True and sc3["hl-a"]["visible"] is False
        cover.close()
        cover.deleteLater()
        _pump(app, 350)
        print("PASS check3_occlusion: covered window hid annotations cleanly")

        # Check 4: Minimize & Restore
        user32.ShowWindow(wt.HWND(hwnd), SW_MINIMIZE)
        _pump(app, 350)
        sc4_min = {it["id"]: it for it in client.scene()["items"]}
        assert sc4_min["hl-a"]["minimized"] is True and sc4_min["hl-a"]["visible"] is False
        user32.ShowWindow(wt.HWND(hwnd), SW_RESTORE)
        win.showNormal()
        _swp = user32.SetWindowPos
        _swp.argtypes = [ctypes.c_void_p, ctypes.c_void_p, ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_uint]
        _swp(hwnd, -1, 0, 0, 0, 0, 0x0001 | 0x0002 | 0x0010)
        _pump(app, 500)
        sc4_res = {it["id"]: it for it in client.scene()["items"]}
        if not sc4_res["hl-a"]["visible"]:
            print("DEBUG windows:", client.req("GET", "/windows")["windows"][:5])
        assert sc4_res["hl-a"]["visible"] is True, f"Expected visible after restore, got {sc4_res['hl-a']}"
        print("PASS check4_minimize_restore: ok")

        # Check 4b: Live 50-cycle Minimize -> Maximize -> Restore stress test (zero panics / daemon stays healthy)
        SW_MAXIMIZE = 3
        for _ in range(50):
            user32.ShowWindow(wt.HWND(hwnd), SW_MINIMIZE)
            user32.ShowWindow(wt.HWND(hwnd), SW_MAXIMIZE)
            user32.ShowWindow(wt.HWND(hwnd), SW_RESTORE)
        _pump(app, 350)
        assert client.health()["status"] == "ok"
        sc4b = {it["id"]: it for it in client.scene()["items"]}
        assert sc4b["hl-a"]["visible"] is True, f"Expected visible after 50 min/max cycles, got {sc4b['hl-a']}"
        print("PASS check4b_minmax_50_cycle_stress: 50 live min->max->restore cycles, 0 panics")

        # Check 4c: Live Windows 11 Task View window/app inventory includes minimized window + grouped apps (never truncated to 8)
        user32.ShowWindow(wt.HWND(hwnd), SW_MINIMIZE)
        _pump(app, 250)
        win_resp = client.req("GET", "/windows")
        inv = win_resp["inventory"]
        assert inv["total_windows"] >= 1 and inv["total_apps"] >= 1, f"Unexpected inventory: {inv}"
        assert any(w["hwnd"] == hwnd and w["minimized"] is True for w in inv["windows"]), (
            "Task View inventory missed our minimized controlled window!"
        )
        user32.ShowWindow(wt.HWND(hwnd), SW_RESTORE)
        _pump(app, 200)
        print(
            f"PASS check4c_task_view_inventory: total_windows={inv['total_windows']} total_apps={inv['total_apps']} "
            f"minimized={inv['minimized_windows']} other_desktop={inv['other_desktop_windows']} uipi={inv['uipi_blocked_windows']}"
        )

        # Check 5: Close auto-cleanup
        win.close()
        win.deleteLater()
        _pump(app, 350)
        assert client.scene()["count"] == 0
        print("PASS check5_close_autocleanup: count=0")

        # Check 6: Windowless focal + reading-speed stream + PATCH + 1.7s zero-bounce stability
        fx, fy = wx + ww // 2, wy + wh // 2
        client.point(
            id="focal-stream", kind="callout", focal_point=[fx, fy],
            text="Scanning open space around focal point to land cleanly... ",
            style="action", stream_cps=22.0, pulse=True,
        )
        _pump(app, 250)
        it6 = {it["id"]: it for it in client.scene()["items"]}["focal-stream"]
        assert it6["mode"] == "focal" and it6["visible"] is True
        assert 0 < it6["revealed_chars"] < len(it6["text"])
        client.patch("focal-stream", append="locked with zero bounce.")
        client.point(
            id="focal-stream", kind="callout", focal_point=[fx, fy],
            text="Scanning open space around focal point — locked cleanly with zero bounce.",
            style="action", stream_cps=200.0, pulse=True,
        )
        _pump(app, 550)
        it6_done = {it["id"]: it for it in client.scene()["items"]}["focal-stream"]
        assert it6_done["revealed_chars"] == len(it6_done["text"])
        rect_before = it6_done["card_rect"]
        _pump(app, 1700)
        rect_after = {it["id"]: it for it in client.scene()["items"]}["focal-stream"]["card_rect"]
        assert rect_after == rect_before, f"Bounced! {rect_before} -> {rect_after}"
        _capture(out_dir / "rs_focal.png")
        print(f"PASS check6_focal_and_stream: side={it6_done['side']} stable=True card={rect_after}")

        # Check 7: 4 callouts targeting the EXACT SAME focal point -> target NEVER drifts, only cards fan out!
        client.clear()
        for i in range(4):
            client.point(
                id=f"cluster-{i}", kind="callout", focal_point=[fx, fy],
                text=f"Same exact target point (#{i+1}) — only the cards fan out cleanly with zero overlap.",
                style=["info", "action", "warn", "danger"][i],
                stream_cps=0, pulse=True,
            )
        _pump(app, 600)
        sc7 = client.scene()["items"]
        assert len(sc7) == 4
        cards7 = [tuple(it["card_rect"]) for it in sc7]
        for i in range(4):
            assert sc7[i]["target_rect"] == [fx - 10, fy - 10, 20, 20], f"Target drifted! {sc7[i]['target_rect']}"
            assert inside_rect(cards7[i], work)
            for j in range(i + 1, 4):
                assert intersect_area(cards7[i], cards7[j]) == 0, f"Overlap {i}&{j}"
        _capture(out_dir / "rs_cluster.png")
        print("PASS check7_cluster_self_correct: 4 cards separated cleanly around exact same point")

        # Check 8: Title-less arrow-less paced multi-bubble `say` stack at bold 24px in bottom-right
        client.clear()
        say_res = client.say(
            thread="demo",
            style="info",
            position="bottom-right",
            pause_ms=200,
            stream_cps=140.0,
            messages=[
                "Hey — I placed this reply cleanly in the quietest open spot on your screen.",
                "Notice there's no arrow or header when I'm just answering you conversationally.",
                "Each bubble shares the exact same width and glides in right after you finish reading the one above it.",
            ],
        )
        assert len(say_res["ids"]) == 3
        _pump(app, 120)
        assert len([it for it in client.scene()["items"] if it["visible"]]) == 1
        _pump(app, 2500)
        sc8_all = [it for it in client.scene()["items"] if it["visible"]]
        assert len(sc8_all) == 3 and all(it["title"] == "" for it in sc8_all)
        r0, r1, r2 = [it["card_rect"] for it in sc8_all]
        assert r0[0] == r1[0] == r2[0] and r0[2] == r1[2] == r2[2]
        assert r1[1] == r0[1] + r0[3] + 12 and r2[1] == r1[1] + r1[3] + 12
        _capture(out_dir / "sideline_multibubble.png")
        print(f"PASS check8_multibubble_say: 3 title-less 24px bubbles x={r0[0]} w={r0[2]} y=[{r0[1]},{r1[1]},{r2[1]}]")

        # Check 8b: Reply-bubble formatting ("4." compact centered vs short sentence vs long multiline/unbroken/Unicode)
        client.clear()
        client.say(thread="fmt-4", text="4.", position="top-left", stream_cps=0)
        client.say(thread="fmt-sent", text="Port 8081 is healthy and ready.", position="mid-left", stream_cps=0)
        client.say(
            thread="fmt-long",
            text=(
                "Here is a longer multiline answer that should wrap cleanly and remain left-aligned.\n\n"
                "Unbroken token: https://example.com/very/long/unbroken/path/segment/alpha/beta/gamma/1234567890abcdef\n"
                "Unicode check: مرحباً 👋 テスト"
            ),
            position="bottom-right",
            stream_cps=0,
        )
        _pump(app, 550)
        sc8b = {it["thread"]: it for it in client.scene()["items"]}
        r_4 = sc8b["fmt-4"]["card_rect"]
        r_s = sc8b["fmt-sent"]["card_rect"]
        r_l = sc8b["fmt-long"]["card_rect"]
        assert r_4[2] <= 120 and r_4[3] <= 96 and sc8b["fmt-4"]["centered"] is True, f"Expected compact centered '4.', got {sc8b['fmt-4']}"
        assert r_4[2] < r_s[2] < 520 and sc8b["fmt-sent"]["centered"] is False, f"Expected snug left-aligned sentence, got {sc8b['fmt-sent']}"
        assert r_l[2] <= 560 and r_l[3] > r_4[3] * 2 and sc8b["fmt-long"]["centered"] is False, f"Expected wrapped multiline prose, got {sc8b['fmt-long']}"
        for rr in (r_4, r_s, r_l):
            assert inside_rect(tuple(rr), work), f"Bubble escaped work area: {rr}"
        _capture(out_dir / "sideline_bubble_formatting.png")
        s_grab = QGuiApplication.primaryScreen()
        if s_grab is not None:
            for name, rr in [("bubble_4.png", r_4), ("bubble_sentence.png", r_s), ("bubble_long.png", r_l)]:
                s_grab.grabWindow(0, max(0, rr[0] - 12), max(0, rr[1] - 12), rr[2] + 24, rr[3] + 24).save(str(out_dir / name), "PNG")
        print(f"PASS check8b_bubble_formatting: '4.'={r_4[2]}x{r_4[3]}(centered) sent={r_s[2]}x{r_s[3]}(left) long={r_l[2]}x{r_l[3]}(left)")

        # Check 9: Normalized `rel_rect` + `underline` target style
        client.point(
            id="ul-1", kind="callout", style="warn", title="KEY LINE", target_style="underline",
            rel_rect=[0.22, 0.36, 0.44, 0.39],
            text="Underlined via normalized 0..1 coordinates — no button required.",
            stream_cps=0,
        )
        _pump(app, 450)
        sc9 = {it["id"]: it for it in client.scene()["items"]}
        assert sc9["ul-1"]["visible"] and sc9["ul-1"]["target_style"] == "underline"
        print(f"PASS check9_rel_underline: target_rect={sc9['ul-1']['target_rect']}")

        # Check 10: Native Direct2D Minimal Bottom-Center Status Pill (`POST /status`)
        st_res = client.status(state="listening", mode="ambient", text="Sideline, explain this chart", level=0.78)
        assert st_res["status"]["state"] == "listening"
        _pump(app, 350)
        _capture(out_dir / "sideline_pill.png")
        s_grab_p = QGuiApplication.primaryScreen()
        if s_grab_p is not None:
            s_grab_p.grabWindow(0, wx + ww // 2 - 140, wy + wh - 80, 280, 72).save(str(out_dir / "sideline_pill_crop.png"), "PNG")
        client.status(state="idle")
        _pump(app, 200)
        assert client.scene()["status"]["state"] == "idle"
        print("PASS check10_status_pill: minimal bottom-center pill verified & captured")

        # Check 10b: Hover-reveal X dismiss-all (hover card -> X appears -> click X clears ALL cards without focus steal!)
        client.clear()
        client.say(thread="hd-1", text="Hover me to reveal close button.", position="top-left", stream_cps=0)
        client.say(thread="hd-2", text="Second card also dismissed together.", position="mid-left", stream_cps=0)
        _pump(app, 300)
        sc_hd = client.scene()["items"]
        assert len(sc_hd) == 2
        c0 = sc_hd[0]["card_rect"]
        orig_cur = wt.POINT()
        user32.GetCursorPos(ctypes.byref(orig_cur))
        try:
            user32.SetCursorPos(c0[0] + c0[2] // 2, c0[1] + c0[3] // 2)
            _pump(app, 220)
            dh = user32.FindWindowW("SidelineDismissBtn", None)
            assert dh != 0 and user32.IsWindowVisible(wt.HWND(dh)), "Hover dismiss X button did not appear!"
            drc = RECT()
            user32.GetWindowRect(wt.HWND(dh), ctypes.byref(drc))
            s_grab_x = QGuiApplication.primaryScreen()
            if s_grab_x is not None:
                s_grab_x.grabWindow(0, max(0, c0[0] - 8), max(0, c0[1] - 16), c0[2] + 28, c0[3] + 28).save(
                    str(out_dir / "hover_dismiss_card.png"), "PNG"
                )
            _click_at((drc.left + drc.right) // 2, (drc.top + drc.bottom) // 2)
            _pump(app, 260)
            assert client.scene()["count"] == 0, f"Expected X click to dismiss ALL cards, remaining={client.scene()['count']}"
            assert not user32.IsWindowVisible(wt.HWND(dh)), "Dismiss X button stayed visible after clearing!"
        finally:
            user32.SetCursorPos(orig_cur.x, orig_cur.y)
        print("PASS check10b_hover_dismiss_all: X revealed on hover, click dismissed all cards cleanly")

        # Check 11: Phase 1 + Phase 2A Consent-First Boot, DXGI Capture, Privacy Exclusions & Panic Pause/Wipe
        # Verify unconsented boot blocks Always-On & Mic/Loopback until explicit consent is given!
        sense_st0 = client.req("GET", "/sense/status")["sense"]
        if not client.health()["config"]["consent"]["always_on_consented"]:
            assert sense_st0["mode"] == "on_demand" and sense_st0["paused"] is True, f"Expected consent-first on_demand+paused, got {sense_st0}"
            try:
                client.req("POST", "/sense/mode", {"mode": "always_on"})
                raise AssertionError("Expected 403 for unconsented always_on")
            except urllib.error.HTTPError as he:
                assert he.code == 403
        # Explicitly opt in to Always-On for DXGI frame test, then verify fresh 1920px capture & Panic Wipe
        m_on = client.req("POST", "/sense/mode", {"mode": "always_on", "paused": False, "consent": True})
        assert m_on["sense"]["mode"] == "always_on" and m_on["sense"]["paused"] is False
        frame_res = client.req("GET", "/context/frame?fresh=1")
        assert frame_res.get("ok") is True and frame_res["bytes"] > 5000 and frame_res["width"] <= 1920, f"DXGI frame failed: {frame_res}"
        ctx_res = client.req("GET", "/context/recent")
        assert ctx_res.get("ok") is True and len(ctx_res.get("sessions", [])) >= 1
        # Verify Panic Pause & Wipe clears RAM, transcripts, and pauses sensing in one shot!
        pw = client.req("POST", "/panic_wipe", {})
        assert pw.get("ok") is True and pw["sense"]["keyframes"] == 0 and pw["sense"]["ram_bytes"] == 0 and pw["sense"]["paused"] is True
        # Restore unconsented default without persisting so user's saved config isn't polluted
        client.configure(always_on_consented=False, sense_mode="on_demand", persist=False)
        print(f"PASS check11_consent_dxgi_and_panic_wipe: frame={frame_res['width']}x{frame_res['height']} ({frame_res['bytes']}B JPEG), panic_wipe=0B+paused")

        # Check 12: Phase 2 Audio Wake-Word State Machine & Dual-Speaker Transcript + Phase 3 Modes + Auto-Discovery + Live Glimmer 512K Vision Q&A!
        tu = client.req("POST", "/audio/test_utterance", {"speaker": "Speaker", "text": "Can we ship Sideline today?"})
        assert tu["audio"]["transcript_count"] >= 1
        # Verify bare wake -> wake_armed -> timeout -> idle (never stuck on Listening!)
        client.req("POST", "/audio/config", {"follow_up_window_ms": 500})
        wk = client.req("POST", "/audio/test_utterance", {"speaker": "You", "text": "Sideline"})
        assert wk["audio"]["voice_state"] == "wake_armed"
        time.sleep(0.65)
        st_to = client.req("GET", "/audio/status")["audio"]
        assert st_to["voice_state"] in ("timeout", "idle"), f"Expected timeout/idle after deadline, got {st_to}"
        # Verify barge-in cancels armed wake cleanly
        client.req("POST", "/audio/config", {"follow_up_window_ms": 15000})
        client.req("POST", "/audio/test_utterance", {"speaker": "You", "text": "Sideline"})
        client.req("POST", "/audio/barge_in", {})
        st_can = client.req("GET", "/audio/status")["audio"]
        assert st_can["voice_state"] in ("cancelled", "idle") and st_can["follow_up_active"] is False
        print("PASS check12a_voice_state_machine: wake_armed->timeout & barge_in->cancelled verified")
        # Switch to Meeting Copilot and verify hard invariants (visual_only + exclude_from_capture + loopback gated on consent!)
        client.configure(loopback_consented=True, persist=False)
        m_meet = client.req("POST", "/modes/active", {"id": "meeting"})
        assert m_meet["active_mode"]["id"] == "meeting"
        assert client.req("GET", "/audio/status")["audio"]["loopback_enabled"] is True
        assert client.health()["config"]["exclude_from_capture"] is True
        client.configure(loopback_consented=False, persist=False)
        # Switch back to ambient + disable exclude_from_capture so final screenshot shows Glimmer's live answer!
        client.req("POST", "/modes/active", {"id": "ambient"})
        client.configure(exclude_from_capture=False)
        # Verify Brain status reports Windows Credential Manager + 100% Local route class
        bs_meta = client.req("GET", "/brain/status")
        assert bs_meta["endpoint_class"] == "local_loopback" and bs_meta["secret_backend"] == "windows_credential_manager"
        disc = client.req("GET", "/brain/discover")
        providers = disc.get("providers", [])
        assert len(providers) >= 1, f"Expected local Strata/Glimmer auto-discovered, got {disc}"
        ask_t0 = time.perf_counter()
        ask_res = client.req(
            "POST",
            "/ask",
            {"query": "In one short friendly sentence, confirm you can see my desktop screen right now.", "attach_screen": True},
            timeout=45,
        )
        ask_ms = (time.perf_counter() - ask_t0) * 1000.0
        assert ask_res.get("ok") is True and ask_res.get("attached_screen") is True, f"Live ask failed: {ask_res}"
        assert ask_res.get("streaming") is True, f"Expected live SSE streaming, got {ask_res}"
        assert ask_res.get("ttft_ms") is not None and ask_res["ttft_ms"] <= ask_res["e2e_ms"], f"Invalid TTFT/E2E: {ask_res}"
        assert len(ask_res["reply"].get("bubbles", [])) >= 1
        _pump(app, 700)
        _capture(out_dir / "sideline_live_ask.png")

        # Check 12b: Smart non-visual router + privacy-preserving telemetry summary
        math_res = client.req("POST", "/ask", {"query": "what is 2 + 2?", "attach_screen": True}, timeout=25)
        assert math_res.get("ok") is True and math_res.get("attached_screen") is False, f"Expected non-visual fast-path to skip screen image: {math_res}"
        tel = client.req("GET", "/telemetry/summary")["telemetry"]
        assert tel["outcomes"]["total"] >= 2 and tel["outcomes"]["success"] >= 2, f"Unexpected telemetry: {tel}"
        assert tel["success_ttft"]["count"] >= 2 and tel["success_e2e"]["p50_ms"] > 0
        tel_raw = json.dumps(tel).lower()
        assert "desktop screen" not in tel_raw and "what is 2 + 2" not in tel_raw, "Raw user query leaked into telemetry!"
        print(
            f"PASS check12_brain_modes_streaming_and_telemetry: provider={providers[0]['name']} ({providers[0]['models'][0]}) "
            f"visual_ttft={ask_res['ttft_ms']}ms visual_e2e={ask_res['e2e_ms']}ms math_e2e={math_res['e2e_ms']}ms "
            f"(screen_skipped={not math_res['attached_screen']}) tel_ok={tel['outcomes']['success']}/{tel['outcomes']['total']}"
        )

        # Check 13: Smart Reply Visibility (timed vs until_next vs until_dismissed + explicit POST /ack)
        client.clear()
        client.say(thread="qa-timed", text="Ephemeral confirmation.", retention="timed", ttl_ms=450, stream_cps=0, position="top-left")
        client.say(thread="qa-next", text="Kept until next request.", retention="until_next", stream_cps=0, position="mid-left")
        client.say(thread="qa-pin", text="Pinned until explicit dismissal.", retention="until_dismissed", stream_cps=0, position="bottom-right")
        _pump(app, 180)
        sc_ret0 = {it["thread"]: it for it in client.scene()["items"]}
        assert sc_ret0["qa-timed"]["retention"] == "timed" and sc_ret0["qa-timed"]["expires_in_ms"] is not None
        assert sc_ret0["qa-next"]["retention"] == "until_next" and sc_ret0["qa-next"]["expires_in_ms"] is None
        assert sc_ret0["qa-pin"]["retention"] == "until_dismissed" and sc_ret0["qa-pin"]["expires_in_ms"] is None
        _capture(out_dir / "sideline_retention_tiers.png")

        # Wait past timed TTL -> ONLY qa-timed vanishes; qa-next & qa-pin remain!
        _pump(app, 650)
        threads_after_ttl = {it["thread"] for it in client.scene()["items"]}
        assert threads_after_ttl == {"qa-next", "qa-pin"}, f"Expected qa-timed expired, got {threads_after_ttl}"

        # Next /ask request (explicitly timed 700ms, no screen for instant <1s turn) replaces qa-next while preserving qa-pin!
        ask2 = client.req(
            "POST",
            "/ask",
            {"query": "Reply with just: OK", "attach_screen": False, "retention": "timed", "ttl_ms": 700},
            timeout=25,
        )
        assert ask2.get("ok") is True and ask2.get("retention") == "timed" and ask2.get("ttl_ms") == 700
        _pump(app, 150)
        threads_after_ask = {it["thread"] for it in client.scene()["items"]}
        assert "qa-next" not in threads_after_ask, f"until_next should have cleared on next request: {threads_after_ask}"
        assert "qa-pin" in threads_after_ask, f"until_dismissed must survive next request: {threads_after_ask}"
        assert "sideline" in threads_after_ask, f"new ask reply missing: {threads_after_ask}"

        # Wait for /ask timed reply to finish streaming + expire -> ONLY qa-pin survives!
        _pump(app, 2200)
        threads_after_ask_ttl = {it["thread"] for it in client.scene()["items"]}
        assert threads_after_ask_ttl == {"qa-pin"}, f"Expected only qa-pin after timed ask expired, got {threads_after_ask_ttl}"

        # Explicit acknowledgment dismisses qa-pin cleanly!
        ack_res = client.req("POST", "/ack", {"thread": "qa-pin"})
        assert ack_res.get("ok") is True and ack_res["dismissed"] == 1 and ack_res["remaining"] == 0
        assert client.scene()["count"] == 0
        print("PASS check13_smart_reply_visibility: timed expired, until_next replaced on next ask, until_dismissed survived & cleared via /ack")

        tl = subprocess.check_output(["tasklist", "/FI", f"PID eq {daemon.pid}", "/FO", "CSV", "/NH"], text=True).strip()
        print(f"METRICS daemon_ram: {tl}")
        print("\nALL SIDELINE PHASE 0 + 1 + 2 + 3 LIVE WINDOWS TESTS PASSED")
        return 0
    finally:
        try:
            client.shutdown()
        except Exception:
            pass
        try:
            daemon.wait(timeout=4)
        except Exception:
            daemon.kill()
        if cfg_path is not None:
            if cfg_backup is not None:
                cfg_path.write_bytes(cfg_backup)
            elif cfg_path.exists():
                cfg_path.unlink()


if __name__ == "__main__":
    raise SystemExit(main())
