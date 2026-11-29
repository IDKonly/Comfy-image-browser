"""Tier 2 E2E boundary, security & SPA DOM tests for FA8: Mobile Feed & NAS Feed."""

from __future__ import annotations

import base64
import concurrent.futures
import hashlib
import http.client
import json
import os
import re
import socket
import struct
import subprocess
import time
import unittest
import urllib.parse
from pathlib import Path
from typing import Any

from tests.e2e.fixtures.generator import make_a1111_png, make_corrupt, make_png
from tests.e2e.lib.oracles import MobileFeedClient
from tests.e2e.lib.targets import TargetRegistry
from tests.e2e.lib.workspace import TempWorkspace, alloc_port, e2e_test
from tests.e2e.tier1.test_fa8_mobile_nas_feed import _start_nas_feed


class _CdpClient:
    """Minimal zero-dependency Chrome DevTools Protocol client over RFC 6455 WebSocket."""

    def __init__(self, ws_url: str, timeout: float = 15.0) -> None:
        parsed = urllib.parse.urlparse(ws_url)
        host = parsed.hostname or "127.0.0.1"
        port = parsed.port or 80
        path = parsed.path or "/"
        if parsed.query:
            path = f"{path}?{parsed.query}"

        self.sock = socket.create_connection((host, port), timeout=timeout)
        self.sock.settimeout(timeout)
        key = base64.b64encode(os.urandom(16)).decode("ascii")
        handshake = (
            f"GET {path} HTTP/1.1\r\n"
            f"Host: {host}:{port}\r\n"
            "Upgrade: websocket\r\n"
            "Connection: Upgrade\r\n"
            f"Sec-WebSocket-Key: {key}\r\n"
            "Sec-WebSocket-Version: 13\r\n"
            "\r\n"
        ).encode("ascii")
        self.sock.sendall(handshake)

        buf = b""
        while b"\r\n\r\n" not in buf:
            chunk = self.sock.recv(4096)
            if not chunk:
                raise EOFError("CDP WebSocket handshake closed")
            buf += chunk
        hdr_end = buf.index(b"\r\n\r\n")
        hdr = buf[:hdr_end].decode("latin-1")
        if "101" not in hdr.splitlines()[0]:
            raise RuntimeError(f"Unexpected CDP handshake response: {hdr!r}")
        expected_accept = base64.b64encode(
            hashlib.sha1((key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").encode("ascii")).digest()
        ).decode("ascii")
        if expected_accept not in hdr:
            raise RuntimeError(f"Invalid Sec-WebSocket-Accept in CDP handshake: {hdr!r}")
        self._rx_buf = bytearray(buf[hdr_end + 4 :])
        self._next_id = 1
        self.events: list[dict[str, Any]] = []

    def _recv_exact(self, n: int) -> bytes:
        while len(self._rx_buf) < n:
            chunk = self.sock.recv(65536)
            if not chunk:
                raise EOFError("CDP socket closed")
            self._rx_buf.extend(chunk)
        out = bytes(self._rx_buf[:n])
        del self._rx_buf[:n]
        return out

    def _send_frame(self, opcode: int, data: bytes) -> None:
        mask = os.urandom(4)
        length = len(data)
        header = bytearray([0x80 | opcode])
        if length < 126:
            header.append(0x80 | length)
        elif length < 65536:
            header.append(0x80 | 126)
            header.extend(struct.pack("!H", length))
        else:
            header.append(0x80 | 127)
            header.extend(struct.pack("!Q", length))
        header.extend(mask)
        masked = bytes(b ^ mask[i % 4] for i, b in enumerate(data))
        self.sock.sendall(bytes(header) + masked)

    def _recv_message(self) -> str:
        fragments: list[bytes] = []
        while True:
            b1, b2 = self._recv_exact(2)
            fin = (b1 & 0x80) != 0
            opcode = b1 & 0x0F
            masked = (b2 & 0x80) != 0
            length = b2 & 0x7F
            if length == 126:
                length = struct.unpack("!H", self._recv_exact(2))[0]
            elif length == 127:
                length = struct.unpack("!Q", self._recv_exact(8))[0]
            mask_key = self._recv_exact(4) if masked else b""
            payload = self._recv_exact(length)
            if masked:
                payload = bytes(b ^ mask_key[i % 4] for i, b in enumerate(payload))
            if opcode == 0x8:
                raise EOFError("CDP WebSocket closed by browser")
            if opcode == 0x9:
                self._send_frame(0xA, payload)
                continue
            if opcode == 0xA:
                continue
            fragments.append(payload)
            if fin:
                return b"".join(fragments).decode("utf-8", errors="replace")

    def call(self, method: str, params: dict[str, Any] | None = None) -> Any:
        msg_id = self._next_id
        self._next_id += 1
        req = {"id": msg_id, "method": method, "params": params or {}}
        self._send_frame(0x1, json.dumps(req).encode("utf-8"))
        while True:
            raw = self._recv_message()
            msg = json.loads(raw)
            if "id" in msg and msg["id"] == msg_id:
                if "error" in msg:
                    raise RuntimeError(f"CDP error for {method}: {msg['error']}")
                return msg.get("result", {})
            self.events.append(msg)

    def eval_js(self, expr: str, *, await_promise: bool = True) -> Any:
        res = self.call(
            "Runtime.evaluate",
            {
                "expression": expr,
                "returnByValue": True,
                "awaitPromise": await_promise,
            },
        )
        if "exceptionDetails" in res:
            raise AssertionError(f"JS exception in CDP Runtime.evaluate: {res['exceptionDetails']}")
        return res.get("result", {}).get("value")

    def close(self) -> None:
        try:
            self._send_frame(0x8, b"")
        except OSError:
            pass
        try:
            self.sock.close()
        except OSError:
            pass

    def __enter__(self) -> _CdpClient:
        return self

    def __exit__(self, *_: Any) -> None:
        self.close()


def _raw_http_post(
    host: str,
    port: int,
    target: str,
    headers: dict[str, str],
    body: bytes,
    *,
    close_write_immediately: bool = False,
) -> tuple[int, str]:
    sock = socket.create_connection((host, port), timeout=10.0)
    sock.settimeout(10.0)
    try:
        req_lines = [f"POST {target} HTTP/1.1", f"Host: {host}:{port}", "Connection: close"]
        for k, v in headers.items():
            req_lines.append(f"{k}: {v}")
        req_bytes = ("\r\n".join(req_lines) + "\r\n\r\n").encode("latin-1")
        sock.sendall(req_bytes)
        if body:
            sock.sendall(body)
        if close_write_immediately:
            try:
                sock.shutdown(socket.SHUT_WR)
            except OSError:
                pass
        chunks: list[bytes] = []
        while True:
            try:
                data = sock.recv(4096)
            except socket.timeout:
                break
            if not data:
                break
            chunks.append(data)
        raw = b"".join(chunks).decode("latin-1", errors="replace")
        first_line = raw.splitlines()[0] if raw else ""
        parts = first_line.split(" ", 2)
        status = int(parts[1]) if len(parts) >= 2 and parts[1].isdigit() else 0
        return status, raw
    finally:
        sock.close()


def _extract_js_function_body(html_text: str, fn_name: str) -> str | None:
    """Extract the brace-balanced body of `function <fn_name>(...) { ... }` from HTML/JS."""
    m = re.search(rf"function\s+{re.escape(fn_name)}\s*\([^)]*\)\s*\{{", html_text)
    if not m:
        return None
    start = m.end()
    depth = 1
    i = start
    n = len(html_text)
    quote: str | None = None
    while i < n and depth > 0:
        ch = html_text[i]
        if quote is not None:
            if ch == "\\" and i + 1 < n:
                i += 2
                continue
            if ch == quote:
                quote = None
            i += 1
            continue
        if ch in ("'", '"', "`"):
            quote = ch
            i += 1
            continue
        if ch == "/" and i + 1 < n and html_text[i + 1] == "/":
            nl = html_text.find("\n", i + 2)
            i = n if nl == -1 else nl + 1
            continue
        if ch == "/" and i + 1 < n and html_text[i + 1] == "*":
            end_c = html_text.find("*/", i + 2)
            i = n if end_c == -1 else end_c + 2
            continue
        if ch == "{":
            depth += 1
        elif ch == "}":
            depth -= 1
            if depth == 0:
                return html_text[start:i]
        i += 1
    return None


@e2e_test(tier=2, area="FA8")
class TestFa8MobileNasFeedEdge(unittest.TestCase):
    """Boundary, security, negative, and live DOM SPA tests for FA8."""

    def test_t2_fa8_01_behind_host_guard_rejects_spoofed_hosts_no_cors(self) -> None:
        nas_info = TargetRegistry().require("nas-feed")
        assert nas_info.path is not None

        with TempWorkspace() as ws:
            root = ws.nas_root_dir
            (root / "img.png").write_bytes(make_png(16, 16))
            port = alloc_port()
            _start_nas_feed(ws, nas_info.path, roots=[root], port=port, password="secret")
            client = MobileFeedClient("127.0.0.1", port, bearer_token="secret")

            for bad_host in (
                f"evil.example.com:{port}",
                f"127.0.0.1.nip.io:{port}",
                "localhost.evil.com",
                "a:b:c",
            ):
                with self.subTest(bad_host=bad_host):
                    resp = client.get_state(host_header=bad_host)
                    self.assertEqual(resp.status, 403, f"Host {bad_host!r} was not blocked: {resp.text()}")
                    MobileFeedClient.assert_no_cors(resp)

            for ok_host in (
                f"localhost:{port}",
                f"127.0.0.1:{port}",
                f"mybox.local:{port}",
                "node.tail1234.ts.net",
            ):
                with self.subTest(ok_host=ok_host):
                    resp = client.get_state(host_header=ok_host)
                    self.assertEqual(resp.status, 200, f"Valid host {ok_host!r} rejected: {resp.text()}")
                    MobileFeedClient.assert_no_cors(resp)

    def test_t2_fa8_02_auth_rate_limit_429_and_concurrent_burst_lockout(self) -> None:
        nas_info = TargetRegistry().require("nas-feed")
        assert nas_info.path is not None

        password = "super-secret-password"
        with TempWorkspace() as ws:
            root = ws.nas_root_dir
            (root / "img.png").write_bytes(make_png(16, 16))

            # 1) Sequential 10 failures -> 11th attempt with CORRECT password returns 429
            port1 = alloc_port()
            _start_nas_feed(ws, nas_info.path, roots=[root], port=port1, password=password)
            c1 = MobileFeedClient("127.0.0.1", port1, timeout=15.0)
            for i in range(10):
                r = c1.login(f"wrong_{i}")
                self.assertEqual(r.status, 401, f"Attempt {i + 1} expected 401, got {r.status}")
            locked = c1.login(password)
            self.assertEqual(locked.status, 429, "11th attempt must be rate-limited even for correct password")

            # 2) Concurrent Bearer burst must not bypass MAX_FAILURES=10
            port2 = alloc_port()
            _start_nas_feed(ws, nas_info.path, roots=[root], port=port2, password=password)

            def try_wrong(idx: int) -> int:
                cl = MobileFeedClient("127.0.0.1", port2, bearer_token=f"bad_{idx}", timeout=15.0)
                return cl.get_state().status

            with concurrent.futures.ThreadPoolExecutor(max_workers=12) as pool:
                statuses = list(pool.map(try_wrong, range(14)))
            self.assertTrue(
                any(s == 429 for s in statuses),
                f"Expected 429 under concurrent failure burst, got {statuses}",
            )
            valid_after = MobileFeedClient("127.0.0.1", port2, bearer_token=password).get_state()
            self.assertEqual(valid_after.status, 429)

    def test_t2_fa8_03_upload_prevalidation_413_400_403_no_dir_creation(self) -> None:
        nas_info = TargetRegistry().require("nas-feed")
        assert nas_info.path is not None

        with TempWorkspace() as ws:
            root = ws.nas_root_dir
            (root / "_Trash").mkdir(exist_ok=True)
            existing_sub = root / "existing_sub"
            existing_sub.mkdir()
            port = alloc_port()
            _start_nas_feed(ws, nas_info.path, roots=[root], port=port)
            client = MobileFeedClient("127.0.0.1", port)
            auth_root = client.get_state().json()["authorizedFolders"][0]

            # 1) Bad filename / disallowed ext / traversal must fail 400 WITHOUT creating subfolder
            for bad_name in ("../escape.png", "sub/a.png", ".hidden.png", "notes.txt"):
                target_dir = Path(auth_root) / "should_not_exist_name"
                r = client.post_upload(str(target_dir), bad_name, make_png(16, 16))
                self.assertEqual(r.status, 400, f"{bad_name!r} -> {r.status} {r.text()}")
                self.assertFalse((root / "should_not_exist_name").exists())

            # 2) Oversized Content-Length (> 512 MiB) must return 413 BEFORE creating directory
            oversize_dir = str(Path(auth_root) / "should_not_exist_413")
            qs_413 = urllib.parse.urlencode({"folder": oversize_dir, "name": "huge.png"})
            st_413, raw_413 = _raw_http_post(
                "127.0.0.1",
                port,
                f"/api/upload?{qs_413}",
                {"Content-Type": "application/octet-stream", "Content-Length": str(512 * 1024 * 1024 + 1)},
                b"",
                close_write_immediately=True,
            )
            self.assertEqual(st_413, 413, f"Expected 413 for oversize upload, got {st_413}: {raw_413!r}")
            self.assertFalse(
                (root / "should_not_exist_413").exists(),
                "Pre-validation must reject 413 before creating target directory",
            )

            # 3) Byte mismatch (declared 200 bytes, sent 16 bytes) -> 400 and zero .part/files left
            ex_auth = str(Path(auth_root) / "existing_sub")
            qs_400 = urllib.parse.urlencode({"folder": ex_auth, "name": "partial.png"})
            st_400, raw_400 = _raw_http_post(
                "127.0.0.1",
                port,
                f"/api/upload?{qs_400}",
                {"Content-Type": "application/octet-stream", "Content-Length": "200"},
                b"\x89PNG\r\n\x1a\n12345678",
                close_write_immediately=True,
            )
            self.assertEqual(st_400, 400, f"Expected 400 for incomplete upload, got {st_400}: {raw_400!r}")
            self.assertEqual(list(existing_sub.iterdir()), [], "Incomplete upload left .part or target files")

            # 4) _Trash and outside-root upload -> 403
            r_trash = client.post_upload(str(Path(auth_root) / "_Trash"), "a.png", make_png(16, 16))
            self.assertEqual(r_trash.status, 403)
            r_out = client.post_upload(str(ws.library_dir / "outside_up"), "a.png", make_png(16, 16))
            self.assertEqual(r_out.status, 403)

    def test_t2_fa8_04_sfw_give_up_over_600_and_live_sse_truncated_png(self) -> None:
        nas_info = TargetRegistry().require("nas-feed")
        assert nas_info.path is not None

        with TempWorkspace() as ws:
            root = ws.nas_root_dir
            bulk_dir = root / "bulk_unindexed"
            live_dir = root / "live_trunc"
            bulk_dir.mkdir(parents=True)
            live_dir.mkdir(parents=True)

            tiny_png = make_png(4, 4)
            for idx in range(605):
                (bulk_dir / f"img_{idx:04d}.png").write_bytes(tiny_png)

            port = alloc_port()
            _start_nas_feed(ws, nas_info.path, roots=[root], port=port, nsfw_tags="nsfw,nude")
            client = MobileFeedClient("127.0.0.1", port)
            auth_root = client.get_state().json()["authorizedFolders"][0]
            bulk_auth = str(Path(auth_root) / "bulk_unindexed")
            live_auth = str(Path(auth_root) / "live_trunc")

            # > SFW_PARSE_GIVE_UP (600) unindexed images -> budget=0 -> hides all unjudged
            page = client.get_images(bulk_auth, sfw=True).json()
            self.assertEqual(page["total"], 0)
            self.assertEqual(page["images"], [])
            self.assertGreaterEqual(page["hiddenUnknown"], 605)

            # Truncated PNG without IEND must NOT emit SSE new-image
            with client.open_sse("/api/feed", query={"folder": live_auth, "sfw": "1"}, timeout=10.0) as sse:
                time.sleep(0.2)
                trunc_path = live_dir / "truncated.png"
                trunc_path.write_bytes(make_corrupt("truncated_png_no_iend"))
                with self.assertRaises(TimeoutError):
                    ev = sse.next_event(timeout=0.8)
                    self.fail(f"Truncated PNG without IEND emitted SSE event: {ev}")

                (live_dir / "complete.png").write_bytes(make_a1111_png(positive="1girl, lantern", width=24, height=24))
                ev_ok = sse.next_event(timeout=8.0)
                self.assertEqual(ev_ok.event, "new-image")
                self.assertEqual(ev_ok.json()["name"], "complete.png")

    def test_t2_fa8_05_permanent_delete_undo_fails_traversal_and_header_sanitization(self) -> None:
        nas_info = TargetRegistry().require("nas-feed")
        assert nas_info.path is not None

        with TempWorkspace() as ws:
            root = ws.nas_root_dir
            trash_dir = root / "_Trash"
            trash_dir.mkdir(exist_ok=True)
            perm = trash_dir / "perm.png"
            perm.write_bytes(make_png(16, 16))
            ok_img = root / "ok_img.png"
            ok_img.write_bytes(make_png(16, 16))
            outside = ws.library_dir / "secret.png"
            outside.write_bytes(make_png(16, 16))

            port = alloc_port()
            _start_nas_feed(ws, nas_info.path, roots=[root], port=port)
            client = MobileFeedClient("127.0.0.1", port)
            auth_root = client.get_state().json()["authorizedFolders"][0]

            # 1) Permanent delete in _Trash -> subsequent undo must fail cleanly
            trash_list = client.get_images(str(Path(auth_root) / "_Trash")).json()["images"]
            perm_api_path = trash_list[0]["path"]
            self.assertEqual(client.post_action("trash", path=perm_api_path).status, 200)
            self.assertFalse(perm.exists())
            undo_perm = client.post_action("undo", path=perm_api_path, prev_action="trash")
            self.assertIn(undo_perm.status, (400, 500))

            # 2) Outside-root / traversal probes -> 403 across endpoints
            trav_path = str(root / ".." / "library" / "secret.png")
            for probe_resp in (
                client.get_subfolders(str(ws.library_dir)),
                client.get_images(str(ws.library_dir)),
                client.get_images(trav_path),
                client.get_info(str(outside)),
                client.get_image(str(outside)),
                client.get_thumb(str(outside)),
                client.post_action("keep", path=str(outside)),
                client.get_list(str(ws.library_dir)),
                client.get_tree(str(ws.library_dir)),
                client.request("GET", f"/api/changes?{urllib.parse.urlencode({'folder': str(ws.library_dir)})}"),
            ):
                self.assertEqual(probe_resp.status, 403, f"Expected 403, got {probe_resp.status}: {probe_resp.text()}")

            # 3) /api/meta & /api/dims outside-root return null / [0, 0]; > 2000 paths -> 413
            self.assertEqual(client.post_meta([str(outside)]).json(), [None])
            self.assertEqual(client.post_dims([str(outside)]).json(), [[0, 0]])
            too_many = [str(ok_img)] * 2001
            self.assertEqual(client.post_meta(too_many).status, 413)
            self.assertEqual(client.post_dims(too_many).status, 413)

            # 4) Disappeared anchor & limit clamping <= 500
            pg_clamp = client.get_images(auth_root, limit=9999, after=str(Path(auth_root) / "gone.png")).json()
            self.assertFalse(pg_clamp["anchorFound"])
            self.assertLessEqual(len(pg_clamp["images"]), 500)

            # 5) Content-Disposition sanitization (no CR/LF control characters)
            ok_api_path = client.get_images(auth_root).json()["images"][0]["path"]
            dl = client.get_image(ok_api_path, dl=True)
            self.assertEqual(dl.status, 200)
            cd = dl.headers.get("content-disposition", "")
            self.assertFalse(any(ord(ch) < 32 for ch in cd), f"Control chars in Content-Disposition: {cd!r}")

    def test_t2_fa8_06_mobile_spa_dom_bg_card_clean_tag_sort_name_and_refill(self) -> None:
        reg = TargetRegistry()
        nas_info = reg.require("nas-feed")
        browser_info = reg.require("browser")
        assert nas_info.path is not None and browser_info.path is not None

        with TempWorkspace() as ws:
            root = ws.nas_root_dir
            (root / "a_first.png").write_bytes(
                make_a1111_png(
                    positive="1girl, marsha (reverse:1999), silver hair, lantern",
                    width=64,
                    height=64,
                )
            )
            (root / "z_last.png").write_bytes(
                make_a1111_png(positive="1boy, knight, sunset", width=64, height=64)
            )
            time.sleep(0.05)

            feed_port = alloc_port()
            nas_proc, _, _ = _start_nas_feed(ws, nas_info.path, roots=[root], port=feed_port)
            client = MobileFeedClient("127.0.0.1", feed_port)
            auth_root = client.get_state().json()["authorizedFolders"][0]

            cdp_port = alloc_port()
            profile_dir = ws.temp_dir / "chrome_profile"
            profile_dir.mkdir(parents=True, exist_ok=True)
            chrome_proc = ws.spawn(
                [
                    str(browser_info.path),
                    "--headless=new",
                    "--disable-gpu",
                    "--no-sandbox",
                    "--disable-crash-reporter",
                    "--no-first-run",
                    "--no-default-browser-check",
                    f"--user-data-dir={profile_dir}",
                    f"--remote-debugging-port={cdp_port}",
                    "--remote-allow-origins=*",
                    f"http://127.0.0.1:{feed_port}/",
                ],
                cwd=ws.repo_root,
                env=os.environ.copy(),
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )

            try:
                ws_debugger_url: str | None = None
                deadline = time.monotonic() + 15.0
                while time.monotonic() < deadline:
                    try:
                        conn = http.client.HTTPConnection("127.0.0.1", cdp_port, timeout=2.0)
                        conn.request("GET", "/json/list")
                        resp = conn.getresponse()
                        targets = json.loads(resp.read().decode("utf-8"))
                        conn.close()
                        page_tgt = next((t for t in targets if t.get("type") == "page"), None)
                        if page_tgt and "webSocketDebuggerUrl" in page_tgt:
                            ws_debugger_url = str(page_tgt["webSocketDebuggerUrl"])
                            break
                    except OSError:
                        pass
                    time.sleep(0.1)
                self.assertIsNotNone(ws_debugger_url, "Headless browser CDP endpoint did not start")
                assert ws_debugger_url is not None

                with _CdpClient(ws_debugger_url, timeout=15.0) as cdp:
                    try:
                        cdp.call("Runtime.enable")
                        cdp.call("Page.enable")
                        # Wait for #authList folder button to render
                        ready = False
                        end_t = time.monotonic() + 10.0
                        while time.monotonic() < end_t:
                            cnt = cdp.eval_js("document.querySelectorAll('#authList button, #authList .folder-row, #authList > *').length")
                            if cnt and int(cnt) > 0:
                                ready = True
                                break
                            time.sleep(0.1)
                        self.assertTrue(ready, "Root folder list did not render in mobile SPA")

                        # 1) Verify --bg-card CSS custom property is defined (not empty)
                        bg_card = cdp.eval_js(
                            "getComputedStyle(document.documentElement).getPropertyValue('--bg-card').trim()"
                        )
                        self.assertTrue(
                            bool(bg_card),
                            f"Undefined CSS token --bg-card in mobile_index.html (got {bg_card!r})",
                        )

                        # 2) Navigate to #gridView with sort=name and live grid SSE enabled (full reload so bootstrap() reads cv_order & cv_live)
                        cdp.eval_js(
                            f"""(() => {{
                                localStorage.setItem('cv_order', 'name');
                                localStorage.setItem('cv_live', '1');
                                history.replaceState(null, '', '#/grid?p=' + encodeURIComponent({json.dumps(auth_root)}));
                                return true;
                            }})()"""
                        )
                        cdp.call("Page.reload", {"ignoreCache": True})
                        # Wait for #gridView visible, sort=name, live-on, and 2 tiles rendered
                        tiles_ok = False
                        end_t = time.monotonic() + 10.0
                        while time.monotonic() < end_t:
                            info = cdp.eval_js(
                                """(() => ({
                                    hidden: document.getElementById('gridView')?.classList.contains('hidden') ?? true,
                                    sortVal: document.getElementById('gridSort')?.value || '',
                                    liveOn: document.getElementById('liveBtn')?.classList.contains('live-on') ?? false,
                                    liveHidden: document.getElementById('liveView')?.classList.contains('hidden') ?? true,
                                    tiles: document.querySelectorAll('#grid .tile').length
                                }))()"""
                            )
                            if (
                                info
                                and not info["hidden"]
                                and info["liveHidden"]
                                and info["sortVal"] == "name"
                                and info["liveOn"]
                                and info["tiles"] >= 2
                            ):
                                tiles_ok = True
                                break
                            time.sleep(0.1)
                        self.assertTrue(tiles_ok, "Grid view with sort=name and live SSE did not render seeded tiles")

                        # 3) Trigger LIVE arrival m_middle.png while grid is active with sort=name
                        time.sleep(0.25)
                        (root / "m_middle.png").write_bytes(
                            make_a1111_png(positive="1girl, live middle", width=64, height=64)
                        )
                        live_ok = False
                        end_t = time.monotonic() + 10.0
                        while time.monotonic() < end_t:
                            srcs = cdp.eval_js(
                                """(() => Array.from(document.querySelectorAll('#grid .tile')).map(tile => {
                                    const r = tile.getBoundingClientRect();
                                    const img = tile.querySelector('img');
                                    return {
                                        top: r.top,
                                        left: r.left,
                                        path: tile.dataset.path || '',
                                        src: img ? (img.getAttribute('src') || img.dataset.src || '') : ''
                                    };
                                }))()"""
                            )
                            if srcs and any("m_middle.png" in (s["path"] + s["src"]) for s in srcs):
                                live_ok = True
                                ordered = sorted(srcs, key=lambda x: (round(x["top"] / 10), x["left"]))
                                names_order = []
                                for item in ordered:
                                    raw_ref = item["path"] or urllib.parse.unquote(item["src"])
                                    m = re.search(r"([a-z_]+\.png)", raw_ref)
                                    if m:
                                        names_order.append(m.group(1))
                                self.assertEqual(
                                    names_order,
                                    ["a_first.png", "m_middle.png", "z_last.png"],
                                    f"sort=name live insertion broke alphabetical order: {names_order}",
                                )
                                break
                            time.sleep(0.15)
                        self.assertTrue(live_ok, "Live arrival m_middle.png did not appear in grid")

                        # 4) Verify cleanTag preserves colon in 'marsha (reverse:1999)' via .tile pointer tap + viewer info sheet
                        tapped = cdp.eval_js(
                            """(() => {
                                const tiles = Array.from(document.querySelectorAll('#grid .tile'));
                                const target = tiles.find(t => (t.dataset.path || '').includes('a_first.png')
                                    || ((t.querySelector('img')?.getAttribute('src') || '').includes('a_first.png')));
                                if (!target) return false;
                                const r = target.getBoundingClientRect();
                                const cx = r.left + r.width / 2;
                                const cy = r.top + r.height / 2;
                                const opts = { bubbles: true, cancelable: true, pointerId: 1, pointerType: 'mouse', button: 0, clientX: cx, clientY: cy };
                                target.dispatchEvent(new PointerEvent('pointerdown', opts));
                                target.dispatchEvent(new PointerEvent('pointerup', opts));
                                return true;
                            })()"""
                        )
                        self.assertTrue(tapped, "Could not locate or tap a_first.png tile")

                        info_opened = False
                        end_t = time.monotonic() + 8.0
                        while time.monotonic() < end_t:
                            clicked_info = cdp.eval_js(
                                """(() => {
                                    const vw = document.getElementById('viewerView');
                                    if (!vw || vw.classList.contains('hidden')) return false;
                                    const info = document.querySelector('#feedContainer .post-info');
                                    if (!info) return false;
                                    info.click();
                                    return true;
                                })()"""
                            )
                            if clicked_info:
                                info_opened = True
                                break
                            time.sleep(0.1)
                        self.assertTrue(info_opened, "Viewer post info element (#feedContainer .post-info) did not appear")

                        chip_found = False
                        end_t = time.monotonic() + 8.0
                        while time.monotonic() < end_t:
                            clicked = cdp.eval_js(
                                """(() => {
                                    const chips = Array.from(document.querySelectorAll('.prompt-chip'));
                                    const c = chips.find(el => el.textContent.includes('reverse:1999'));
                                    if (!c) return false;
                                    c.click();
                                    return true;
                                })()"""
                            )
                            if clicked:
                                chip_found = True
                                break
                            time.sleep(0.1)
                        self.assertTrue(chip_found, "Prompt chip for 'marsha (reverse:1999)' not rendered")

                        toast_clicked = False
                        end_t = time.monotonic() + 5.0
                        while time.monotonic() < end_t:
                            if cdp.eval_js(
                                """(() => {
                                    const btn = document.querySelector('#toastLayer button');
                                    if (!btn) return false;
                                    btn.click();
                                    return true;
                                })()"""
                            ):
                                toast_clicked = True
                                break
                            time.sleep(0.1)
                        self.assertTrue(toast_clicked, "Filter action button in #toastLayer did not appear")

                        search_val = ""
                        end_t = time.monotonic() + 5.0
                        while time.monotonic() < end_t:
                            search_val = cdp.eval_js(
                                "document.getElementById('gridSearchInput')?.value || ''"
                            ) or ""
                            if search_val:
                                break
                            time.sleep(0.1)
                        self.assertEqual(
                            search_val,
                            "marsha (reverse:1999)",
                            f"cleanTag corrupted colon tag: got {search_val!r}",
                        )

                        # 5) Check refillAbove source in served HTML avoids per-iteration getBoundingClientRect thrashing
                        served_html = client.get_root().text()
                        refill_body = _extract_js_function_body(served_html, "refillAbove")
                        self.assertIsNotNone(refill_body, "refillAbove() not found in served mobile_index.html")
                        assert refill_body is not None
                        self.assertNotRegex(
                            refill_body,
                            r"while\s*\([^)]*getBoundingClientRect",
                            "refillAbove() still reads getBoundingClientRect() in loop condition (layout thrashing)",
                        )

                        # Assert zero uncaught Runtime.exceptionThrown events
                        exceptions = [e for e in cdp.events if e.get("method") == "Runtime.exceptionThrown"]
                        self.assertEqual(exceptions, [], f"Uncaught JS exceptions in mobile SPA: {exceptions}")
                    finally:
                        try:
                            cdp.call("Browser.close")
                        except Exception:
                            pass
            finally:
                try:
                    chrome_proc.wait(timeout=5.0)
                except subprocess.TimeoutExpired:
                    ws.tracker.terminate_all(timeout=5.0)
                # Ensure all Chrome child processes exit and release chrome_profile locks
                # before TempWorkspace.__exit__ runs rmtree_with_retry.
                lock_deadline = time.monotonic() + 5.0
                while time.monotonic() < lock_deadline:
                    remaining = [
                        pid for pid in ws.tracker.active_pids() if pid != nas_proc.pid
                    ]
                    if not remaining:
                        break
                    time.sleep(0.05)
                if any(pid != nas_proc.pid for pid in ws.tracker.active_pids()):
                    ws.tracker.terminate_all(timeout=5.0)

    def test_t2_fa8_07_nas_feed_and_mobile_core_cargo_tests(self) -> None:
        reg = TargetRegistry()
        cargo_info = reg.require("cargo")
        reg.require("mobile-core")
        assert cargo_info.path is not None

        with TempWorkspace() as ws:
            cargo_target = os.environ.get("COMFYVIEW_E2E_CARGO_TARGET_DIR", "").strip() or str(
                reg.repo_root / "target_test_e2e"
            )
            env = ws.cargo_env({"CARGO_TARGET_DIR": cargo_target})

            p_core = subprocess.run(
                [str(cargo_info.path), "test", "-p", "mobile-core", "--lib"],
                cwd=str(ws.repo_root),
                env=env,
                capture_output=True,
                text=True,
                encoding="utf-8",
                timeout=300,
                check=False,
            )
            self.assertEqual(
                p_core.returncode,
                0,
                f"cargo test -p mobile-core --lib failed:\n{p_core.stdout}\n{p_core.stderr}",
            )
            self.assertIn("test result: ok", p_core.stdout)

            p_nas = subprocess.run(
                [str(cargo_info.path), "test", "--manifest-path", "nas-feed/Cargo.toml"],
                cwd=str(ws.repo_root),
                env=env,
                capture_output=True,
                text=True,
                encoding="utf-8",
                timeout=300,
                check=False,
            )
            self.assertEqual(
                p_nas.returncode,
                0,
                f"cargo test --manifest-path nas-feed/Cargo.toml failed:\n{p_nas.stdout}\n{p_nas.stderr}",
            )
            self.assertIn("test result: ok", p_nas.stdout)
