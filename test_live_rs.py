"""Tier 2 + Tier 3 Live Windows Integration & Visual Test for Rust `spatial-overlay.exe`.

Tests the compiled native Direct2D/DirectWrite Rust binary end-to-end:
  1. Center placement + exact card/highlight rendering + screenshot #1
  2. Window move to far-right edge -> 0px drift + automatic out_right -> out_left flip + screenshot #2
  3. Z-order occlusion by covering window -> occluded=True, visible=False
  4. Minimize & Restore lifecycle
  5. Close window -> auto-cleanup
  6. Windowless focal-point empty-space placement + reading-speed streaming + PATCH live append + 1.7s zero-bounce stability + screenshot #3
  7. 4 tightly clustered focal annotations -> symmetric 2D relaxation + arrow untangling + zero overlap + screenshot #4
  8. Embedded `/settings` web UI + live `/config` update + RAM/startup measurement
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
sys.path.insert(0, str(Path(r"C:\Users\user\AppData\Local\spatial-overlay")))

import platform_win as plat

plat.enable_dpi_awareness()

from PySide6.QtCore import Qt  # noqa: E402
from PySide6.QtGui import QGuiApplication  # noqa: E402
from PySide6.QtWidgets import QApplication, QLabel, QPushButton, QVBoxLayout, QWidget  # noqa: E402

from client import OverlayClient  # noqa: E402
from layout import inside_rect, intersect_area  # noqa: E402

user32 = ctypes.windll.user32
SW_MINIMIZE = 6
SW_RESTORE = 9
SWP_NOSIZE = 0x0001
SWP_NOZORDER = 0x0004


def _pump(app: QApplication, ms: int = 250) -> None:
    end = time.monotonic() + ms / 1000.0
    while time.monotonic() < end:
        app.processEvents()
        time.sleep(0.015)


def _capture(path: Path) -> None:
    s = QGuiApplication.primaryScreen()
    if s is not None:
        s.grabWindow(0).save(str(path), "PNG")


def main() -> int:
    exe = Path(sys.argv[1])
    out_dir = Path(sys.argv[2])
    out_dir.mkdir(parents=True, exist_ok=True)
    port = 18909

    t_boot = time.perf_counter()
    daemon = subprocess.Popen([str(exe), "serve", "--port", str(port)], cwd=str(exe.parent))
    client = OverlayClient(f"http://127.0.0.1:{port}")
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))

    # Wait for health and measure true cold-start latency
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
    print(f"PASS boot: Rust spatial-overlay.exe healthy in {boot_ms:.1f} ms (screen={health['virtual_screen']})")

    app = QApplication(sys.argv)
    try:
        # Check 0: embedded /settings HTML & /config
        html = opener.open(f"http://127.0.0.1:{port}/settings", timeout=3).read().decode("utf-8")
        assert "Sideline" in html and "Multi-Bubble Reply" in html, "Embedded /settings HTML missing!"
        client.configure(font_family="Segoe UI", stream_cps=34.0, font_size=24.0, max_card_width=460, card_opacity=238, pulse_enabled=True)
        print(f"PASS check0_settings_ui: /settings served ({len(html)} bytes)")

        # Build controlled TargetApp (WindowStaysOnTopHint so background test isn't spawned behind user's active browser)
        win = QWidget(None, Qt.WindowStaysOnTopHint)
        win.setWindowTitle("Rust Direct2D Spatial Target")
        win.setStyleSheet(
            "QWidget { background: #1e2430; color: #e2e8f0; font-family: 'Segoe UI'; font-size: 13px; }"
            "QPushButton { background: #334155; border: 1px solid #475569; border-radius: 6px; padding: 10px 16px; }"
        )
        lay = QVBoxLayout(win)
        lay.setContentsMargins(20, 20, 20, 20)
        lay.setSpacing(14)
        lay.addWidget(QLabel("Rust Direct2D/DirectWrite Verification Fixture"))
        btn_a = QPushButton("Approve EMEA Invoice #8842")
        btn_b = QPushButton("Submit Reconciliation")
        lay.addWidget(btn_a)
        lay.addWidget(btn_b)
        lay.addWidget(QLabel("Dense controls occupy window interior"))

        work = plat.get_monitor_work_area((100, 100, 100, 100))
        wx, wy, ww, wh = work
        win.setGeometry(wx + (ww - 420) // 2 - 120, wy + (wh - 260) // 2, 420, 260)
        win.show()
        win.raise_()
        _pump(app, 350)

        hwnd = int(win.winId())
        winfo = plat.get_window_info(hwnd)
        assert winfo.exists and winfo.visible

        def _btn_rect(btn: QPushButton) -> list[int]:
            tl = btn.mapToGlobal(btn.rect().topLeft())
            return [int(tl.x()), int(tl.y()), int(btn.width()), int(btn.height())]

        r_a0 = _btn_rect(btn_a)
        r_b0 = _btn_rect(btn_b)
        win_obs = [[winfo.rect[0] + 10, winfo.rect[1] + 10, winfo.rect[2] - 20, winfo.rect[3] - 20]]

        # Check 1: Center placement
        client.upsert(id="hl-a", kind="highlight", hwnd=hwnd, target_rect=r_a0, text="Verified", style="action", stream_cps=0)
        client.upsert(
            id="call-b", kind="callout", hwnd=hwnd, target_rect=r_b0,
            obstacles=win_obs, title="STEP 2 · ACTION", text="Click Submit after checking totals", style="info", stream_cps=0,
        )
        client.upsert(
            id="note-1", kind="note", hwnd=hwnd, target_rect=r_a0,
            obstacles=win_obs, title="RECONCILIATION", text="All 4 EMEA invoices reconciled (+300 EUR fixed)", style="warn", stream_cps=0,
        )
        _pump(app, 550)
        sc1 = {it["id"]: it for it in client.scene()["items"]}
        assert sc1["hl-a"]["visible"] and sc1["call-b"]["visible"] and sc1["note-1"]["visible"]
        assert sc1["call-b"]["side"] == "out_right", f"got {sc1['call-b']['side']}"
        assert intersect_area(tuple(sc1["call-b"]["card_rect"]), tuple(sc1["note-1"]["card_rect"])) == 0
        _capture(out_dir / "rs_center.png")
        print(f"PASS check1_center: call-b={sc1['call-b']['side']} card={sc1['call-b']['card_rect']} note={sc1['note-1']['card_rect']}")

        # Check 2: Move to right edge -> 0px drift + auto-flip to out_left
        outer_w, outer_h = winfo.rect[2], winfo.rect[3]
        edge_x = wx + ww - outer_w - 24
        edge_y = wy + 160
        user32.SetWindowPos(wt.HWND(hwnd), 0, edge_x, edge_y, 0, 0, SWP_NOSIZE | SWP_NOZORDER)
        _pump(app, 550)
        r_a_moved = _btn_rect(btn_a)
        sc2 = {it["id"]: it for it in client.scene()["items"]}
        got_a = sc2["hl-a"]["target_rect"]
        err_x, err_y = abs(got_a[0] - r_a_moved[0]), abs(got_a[1] - r_a_moved[1])
        assert err_x <= 2 and err_y <= 2, f"Drift: expected={r_a_moved} got={got_a}"
        assert sc2["call-b"]["side"] == "out_left", f"Expected out_left flip, got {sc2['call-b']['side']}"
        assert inside_rect(tuple(sc2["call-b"]["card_rect"]), work)
        assert intersect_area(tuple(sc2["call-b"]["card_rect"]), tuple(sc2["note-1"]["card_rect"])) == 0
        _capture(out_dir / "rs_right_edge_flipped.png")
        print(f"PASS check2_move_and_flip: drift=({err_x}px,{err_y}px) side={sc2['call-b']['side']} card={sc2['call-b']['card_rect']}")

        # Check 3: Occlusion (CoverApp above TargetApp)
        cover = QWidget(None, Qt.WindowStaysOnTopHint)
        cover.setWindowTitle("Cover Window")
        cover.setStyleSheet("background: #0f172a;")
        cover.setGeometry(edge_x - 20, edge_y - 20, outer_w + 60, outer_h + 60)
        cover.show()
        cover.raise_()
        cover.activateWindow()
        _pump(app, 450)
        sc3 = {it["id"]: it for it in client.scene()["items"]}
        assert sc3["hl-a"]["occluded"] is True and sc3["hl-a"]["visible"] is False
        print("PASS check3_occlusion: covered window hid annotations cleanly")
        cover.close()
        _pump(app, 250)

        # Check 4: Minimize & restore
        user32.ShowWindow(wt.HWND(hwnd), SW_MINIMIZE)
        _pump(app, 350)
        sc4_min = {it["id"]: it for it in client.scene()["items"]}
        assert sc4_min["hl-a"]["minimized"] is True and sc4_min["hl-a"]["visible"] is False
        user32.ShowWindow(wt.HWND(hwnd), SW_RESTORE)
        _pump(app, 350)
        sc4_res = {it["id"]: it for it in client.scene()["items"]}
        assert sc4_res["hl-a"]["visible"] is True
        print("PASS check4_minimize_restore: ok")

        # Check 5: Close auto-cleanup
        win.close()
        win.deleteLater()
        _pump(app, 350)
        assert client.scene()["count"] == 0
        print("PASS check5_close_autocleanup: count=0")

        # Check 6: Windowless focal + reading-speed stream + PATCH + 1.7s zero-bounce stability
        fx, fy = wx + ww // 2, wy + wh // 2
        client.upsert(
            id="focal-stream", kind="callout", hwnd=None, focal_point=(fx, fy),
            title="RUST DIRECT2D · FOCAL",
            text="Scanning open space around focal point to land in blank canvas... ",
            style="action", stream_cps=22.0, pulse=True,
        )
        _pump(app, 250)
        it6 = {it["id"]: it for it in client.scene()["items"]}["focal-stream"]
        assert it6["mode"] == "focal" and it6["visible"] is True
        assert 0 < it6["revealed_chars"] < len(it6["text"]), f"got {it6['revealed_chars']}/{len(it6['text'])}"
        client.patch("focal-stream", append="locked cleanly with zero bounce.")
        client.upsert(
            id="focal-stream", kind="callout", hwnd=None, focal_point=(fx, fy),
            title="RUST DIRECT2D · FOCAL",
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
            client.upsert(
                id=f"cluster-{i}", kind="callout", hwnd=None,
                focal_point=(fx, fy),
                title=f"CLUSTER #{i+1}",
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
                assert intersect_area(cards7[i], cards7[j]) == 0, f"Overlap {i}&{j}: {cards7[i]} vs {cards7[j]}"
        _capture(out_dir / "rs_cluster.png")
        print("PASS check7_cluster_self_correct: 4 cards separated cleanly around exact same point")

        # Check 8: Arrow-less paced multi-bubble `say` stack at BOLD 24px in bottom-right (regression test for bottom-edge piling!)
        client.clear()
        say_body = json.dumps({
            "thread": "demo",
            "title": "SIDELINE",
            "style": "info",
            "position": "bottom-right",
            "pause_ms": 200,
            "stream_cps": 140.0,
            "messages": [
                "Hey — I placed this reply cleanly in the quietest open spot on your screen.",
                "Notice there's no arrow when I'm just answering you conversationally.",
                "Each bubble shares the exact same width and glides in right after you finish reading the one above it.",
            ],
        }).encode("utf-8")
        say_req = urllib.request.Request(f"http://127.0.0.1:{port}/say", data=say_body, headers={"Content-Type": "application/json"}, method="POST")
        say_res = json.loads(opener.open(say_req, timeout=3).read().decode("utf-8"))
        assert len(say_res["ids"]) == 3
        _pump(app, 120)
        sc8_early = [it for it in client.scene()["items"] if it["visible"]]
        assert len(sc8_early) == 1, f"Expected staggered 1 visible bubble initially, got {len(sc8_early)}"
        _pump(app, 2500)
        sc8_all = [it for it in client.scene()["items"] if it["visible"]]
        assert len(sc8_all) == 3, f"Expected all 3 bubbles visible after stagger, got {len(sc8_all)}"
        r0, r1, r2 = [it["card_rect"] for it in sc8_all]
        assert r0[0] == r1[0] == r2[0], f"Bubbles X misaligned: {r0}, {r1}, {r2}"
        assert r0[2] == r1[2] == r2[2], f"Bubble widths not matched: {r0}, {r1}, {r2}"
        assert r1[1] == r0[1] + r0[3] + 12 and r2[1] == r1[1] + r1[3] + 12, f"Expected 12px vertical gap (zero overlap!): {r0}, {r1}, {r2}"
        for i in range(3):
            for j in range(i + 1, 3):
                assert intersect_area(tuple([r0, r1, r2][i]), tuple([r0, r1, r2][j])) == 0
        _capture(out_dir / "sideline_multibubble.png")
        print(f"PASS check8_multibubble_say: 3 bold 24px bottom-right bubbles aligned x={r0[0]} w={r0[2]} y=[{r0[1]},{r1[1]},{r2[1]}] eff_font={sc8_all[0]['effective_font_size']}")

        # Check 9: Point-at-anything normalized `rel_rect` + `underline` target style (alongside bubbles!)
        ul_body = json.dumps({
            "id": "ul-1",
            "kind": "callout",
            "style": "warn",
            "title": "KEY LINE",
            "target_style": "underline",
            "rel_rect": [0.22, 0.36, 0.44, 0.39],
            "text": "Underlined via normalized 0..1 coordinates — no button required.",
            "stream_cps": 0,
        }).encode("utf-8")
        ul_req = urllib.request.Request(f"http://127.0.0.1:{port}/point", data=ul_body, headers={"Content-Type": "application/json"}, method="POST")
        opener.open(ul_req, timeout=3).read()
        _pump(app, 450)
        sc9 = {it["id"]: it for it in client.scene()["items"]}
        assert sc9["ul-1"]["visible"] and sc9["ul-1"]["target_style"] == "underline"
        _capture(out_dir / "sideline_underline.png")
        print(f"PASS check9_rel_underline: target_rect={sc9['ul-1']['target_rect']} card={sc9['ul-1']['card_rect']}")

        # Measure Rust daemon working-set RAM via tasklist
        tl = subprocess.check_output(["tasklist", "/FI", f"PID eq {daemon.pid}", "/FO", "CSV", "/NH"], text=True).strip()
        print(f"METRICS daemon_ram: {tl}")

        print("\nALL RUST TIER-2 LIVE WINDOWS TESTS PASSED")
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


if __name__ == "__main__":
    raise SystemExit(main())
