"""Tier 1 E2E tests for FA8: Mobile Feed & Standalone NAS Feed Server."""

from __future__ import annotations

import json
import os
import re
import subprocess
import time
import unittest
from pathlib import Path

from tests.e2e.fixtures.generator import (
    make_a1111_png,
    make_comfy_png,
    make_corrupt,
    make_jpeg,
    make_png,
    make_webp,
)
from tests.e2e.lib.oracles import ImageOracle, MobileFeedClient
from tests.e2e.lib.targets import TargetRegistry
from tests.e2e.lib.workspace import TempWorkspace, alloc_port, e2e_test


def _start_nas_feed(
    ws: TempWorkspace,
    exe_path: Path,
    *,
    roots: list[Path],
    port: int,
    password: str | None = None,
    nsfw_tags: str | None = None,
) -> tuple[subprocess.Popen[bytes], Path, Path]:
    feed_data = ws.app_data_dir / "nas_feed_data"
    feed_data.mkdir(parents=True, exist_ok=True)
    extra_env: dict[str, str] = {
        "FEED_ROOTS": ",".join(str(r) for r in roots),
        "FEED_PORT": str(port),
        "FEED_DATA": str(feed_data),
        "RUST_LOG": "info",
    }
    if password is not None:
        extra_env["FEED_PASSWORD"] = password
    if nsfw_tags is not None:
        extra_env["FEED_NSFW_TAGS"] = nsfw_tags

    stdout_log = ws.temp_dir / f"nas_feed_out_{port}.log"
    stderr_log = ws.temp_dir / f"nas_feed_err_{port}.log"
    out_f = stdout_log.open("wb")
    err_f = stderr_log.open("wb")
    try:
        proc = ws.spawn(
            [str(exe_path)],
            cwd=ws.repo_root,
            env=ws.env(extra_env),
            stdout=out_f,
            stderr=err_f,
        )
    finally:
        out_f.close()
        err_f.close()

    client = MobileFeedClient("127.0.0.1", port, timeout=2.0)
    deadline = time.monotonic() + 15.0
    while time.monotonic() < deadline:
        rc = proc.poll()
        if rc is not None:
            err_txt = stderr_log.read_text(encoding="utf-8", errors="replace")
            raise AssertionError(f"nas-feed exited prematurely with code {rc}: {err_txt}")
        try:
            resp = client.get_state()
            if resp.status in (200, 401):
                return proc, stdout_log, stderr_log
        except OSError:
            pass
        time.sleep(0.05)

    err_txt = stderr_log.read_text(encoding="utf-8", errors="replace")
    raise AssertionError(f"Timed out waiting for nas-feed on port {port}: {err_txt}")


@e2e_test(tier=1, area="FA8")
class TestFa8MobileNasFeed(unittest.TestCase):
    """Happy-path E2E tests for nas-feed / mobile-core HTTP, Auth, Actions, SSE & Assist APIs."""

    def test_t1_fa8_01_startup_state_subfolders_and_clean_shutdown(self) -> None:
        nas_info = TargetRegistry().require("nas-feed")
        assert nas_info.path is not None

        with TempWorkspace() as ws:
            root = ws.nas_root_dir
            (root / "sub_b").mkdir()
            (root / "sub_a").mkdir()
            (root / "_Keep").mkdir()
            (root / "_Trash").mkdir()
            (root / ".hidden_cache").mkdir()
            (root / "sample.png").write_bytes(make_png(32, 32))

            port = alloc_port()
            proc, _, _ = _start_nas_feed(ws, nas_info.path, roots=[root], port=port)
            client = MobileFeedClient("127.0.0.1", port)

            st_resp = client.get_state()
            self.assertEqual(st_resp.status, 200, st_resp.text())
            MobileFeedClient.assert_no_cors(st_resp)
            state = st_resp.json()
            self.assertIn("authorizedFolders", state)
            self.assertEqual(len(state["authorizedFolders"]), 1)
            auth_root = state["authorizedFolders"][0]

            sf_resp = client.get_subfolders(auth_root)
            self.assertEqual(sf_resp.status, 200, sf_resp.text())
            names = [item["name"] for item in sf_resp.json()]
            self.assertNotIn(".hidden_cache", names)
            self.assertEqual(names[:2], ["sub_a", "sub_b"])
            self.assertEqual(set(names[2:]), {"_Keep", "_Trash"})

            ws.tracker.terminate(proc, timeout=5.0)
            ws.tracker.assert_no_zombies(timeout=3.0)

    def test_t1_fa8_02_browse_sorts_pagination_search_info_thumb_and_korean_dl(self) -> None:
        nas_info = TargetRegistry().require("nas-feed")
        assert nas_info.path is not None

        with TempWorkspace() as ws:
            root = ws.nas_root_dir
            f_alpha = root / "alpha_comfy.png"
            f_beta = root / "beta_a1111.png"
            f_gamma = root / "gamma_webp.webp"
            f_delta = root / "delta_jpeg.jpg"
            f_kor = root / "한글_테스트_01.png"

            f_alpha.write_bytes(
                make_comfy_png(
                    positive="1girl, starry sky, lantern",
                    negative="lowres",
                    width=48,
                    height=64,
                )
            )
            f_beta.write_bytes(
                make_a1111_png(
                    positive="1girl, monochrome, silver hair",
                    negative="bad anatomy",
                    steps=24,
                    sampler="Euler a",
                    cfg=7.0,
                    seed=777,
                    model="animagineXL_v31",
                    width=64,
                    height=48,
                )
            )
            f_gamma.write_bytes(make_webp(40, 50, prompt="landscape, aurora"))
            f_delta.write_bytes(make_jpeg(36, 44, parameters="1boy, knight"))
            f_kor.write_bytes(make_a1111_png(positive="1girl, 한글 프롬프트", width=52, height=52))

            base_t = time.time() - 500.0
            for idx, fp in enumerate((f_delta, f_gamma, f_beta, f_alpha, f_kor)):
                os.utime(fp, (base_t + idx * 10.0, base_t + idx * 10.0))

            port = alloc_port()
            _start_nas_feed(ws, nas_info.path, roots=[root], port=port)
            client = MobileFeedClient("127.0.0.1", port)
            auth_root = client.get_state().json()["authorizedFolders"][0]

            # 1) Sort orders
            p_name = client.get_images(auth_root, sort="name").json()
            names_asc = [e["name"] for e in p_name["images"]]
            self.assertEqual(names_asc, sorted(names_asc))

            p_name_desc = client.get_images(auth_root, sort="name_desc").json()
            self.assertEqual([e["name"] for e in p_name_desc["images"]], list(reversed(names_asc)))

            p_mtime = client.get_images(auth_root, sort="mtime").json()
            self.assertEqual(
                [e["name"] for e in p_mtime["images"]],
                ["delta_jpeg.jpg", "gamma_webp.webp", "beta_a1111.png", "alpha_comfy.png", "한글_테스트_01.png"],
            )
            p_mtime_desc = client.get_images(auth_root, sort="mtime_desc").json()
            self.assertEqual(
                [e["name"] for e in p_mtime_desc["images"]],
                list(reversed([e["name"] for e in p_mtime["images"]])),
            )
            self.assertEqual((p_name["images"][0]["w"], p_name["images"][0]["h"]), (48, 64))

            # 2) Pagination: offset/limit, after, before, tail, locate
            pg1 = client.get_images(auth_root, sort="name", offset=0, limit=2).json()
            self.assertEqual(len(pg1["images"]), 2)
            self.assertTrue(pg1["hasMore"])

            pg2 = client.get_images(auth_root, sort="name", after=pg1["images"][-1]["path"], limit=2).json()
            self.assertTrue(pg2["anchorFound"])
            self.assertEqual(pg2["images"][0]["name"], names_asc[2])

            pg_tail = client.get_images(auth_root, sort="name", tail=True, limit=2).json()
            self.assertEqual([e["name"] for e in pg_tail["images"]], names_asc[-2:])

            pg_loc = client.get_images(auth_root, sort="name", locate=pg2["images"][0]["path"], limit=3).json()
            self.assertEqual(pg_loc["locateIndex"], 2)

            # 3) Search query q=1girl,-monochrome
            pg_q = client.get_images(auth_root, q="1girl,-monochrome").json()
            q_names = {e["name"] for e in pg_q["images"]}
            self.assertIn("alpha_comfy.png", q_names)
            self.assertIn("한글_테스트_01.png", q_names)
            self.assertNotIn("beta_a1111.png", q_names)

            # 4) /api/info
            beta_path = next(e["path"] for e in p_name["images"] if e["name"] == "beta_a1111.png")
            info = client.get_info(beta_path).json()
            self.assertIn("silver hair", info["prompt"])
            self.assertEqual(info["steps"], 24)
            self.assertEqual(info["seed"], 777)
            self.assertEqual((info["w"], info["h"]), (64, 48))

            # 5) /api/thumb
            th_resp = client.get_thumb(beta_path, size=256)
            self.assertEqual(th_resp.status, 200)
            self.assertIn("immutable", th_resp.headers.get("cache-control", ""))
            jpeg_insp = ImageOracle.parse_jpeg(th_resp.body)
            self.assertGreater(jpeg_insp.width, 0)

            # 6) /api/image?dl=1 with Korean filename
            kor_path = next(e["path"] for e in p_name["images"] if e["name"] == "한글_테스트_01.png")
            dl_resp = client.get_image(kor_path, dl=True)
            self.assertEqual(dl_resp.status, 200)
            self.assertEqual(dl_resp.body, f_kor.read_bytes())
            cd = dl_resp.headers.get("content-disposition", "")
            self.assertIn("attachment;", cd)
            self.assertIn("filename*=UTF-8''", cd)

    def test_t1_fa8_03_login_cookie_bearer_and_no_cors(self) -> None:
        nas_info = TargetRegistry().require("nas-feed")
        assert nas_info.path is not None

        password = "correct-horse-battery-staple"
        with TempWorkspace() as ws:
            root = ws.nas_root_dir
            (root / "img.png").write_bytes(make_png(24, 24))

            port = alloc_port()
            _start_nas_feed(ws, nas_info.path, roots=[root], port=port, password=password)

            unauth = MobileFeedClient("127.0.0.1", port)
            r_root = unauth.get_root()
            self.assertEqual(r_root.status, 401)
            self.assertIn('action="/login"', r_root.text())
            self.assertIn('name="password"', r_root.text())
            self.assertEqual(unauth.get_state().status, 401)

            r_login = unauth.login(password)
            self.assertEqual(r_login.status, 303)
            self.assertEqual(r_login.headers.get("location"), "/")
            set_cookie = r_login.headers.get("set-cookie", "")
            self.assertIn("HttpOnly", set_cookie)
            self.assertIn("SameSite=Lax", set_cookie)
            self.assertRegex(set_cookie, r"cv_session=[0-9a-f]{64}")
            self.assertNotIn(password, set_cookie)

            r_cookie_state = unauth.get_state()
            self.assertEqual(r_cookie_state.status, 200)
            MobileFeedClient.assert_no_cors(r_cookie_state)

            bearer_client = MobileFeedClient("127.0.0.1", port, bearer_token=password)
            r_bearer_state = bearer_client.get_state()
            self.assertEqual(r_bearer_state.status, 200)
            MobileFeedClient.assert_no_cors(r_bearer_state)

            preflight = bearer_client.request(
                "OPTIONS",
                "/api/state",
                origin="https://evil.example.com",
                headers={"Access-Control-Request-Method": "GET"},
            )
            MobileFeedClient.assert_no_cors(preflight)

    def test_t1_fa8_04_keep_trash_bucket_review_batch_and_collision_undo(self) -> None:
        nas_info = TargetRegistry().require("nas-feed")
        assert nas_info.path is not None

        with TempWorkspace() as ws:
            root = ws.nas_root_dir
            a = root / "a.png"
            b = root / "b.png"
            c = root / "c.png"
            a.write_bytes(make_png(20, 20, color=(10, 20, 30, 255)))
            b.write_bytes(make_png(20, 20, color=(40, 50, 60, 255)))
            c.write_bytes(make_png(20, 20, color=(70, 80, 90, 255)))

            port = alloc_port()
            _start_nas_feed(ws, nas_info.path, roots=[root], port=port)
            client = MobileFeedClient("127.0.0.1", port)
            auth_root = client.get_state().json()["authorizedFolders"][0]
            listed = {e["name"]: e["path"] for e in client.get_images(auth_root).json()["images"]}

            # Keep a.png -> _Keep/a.png; Trash b.png -> _Trash/b.png
            self.assertEqual(client.post_action("keep", path=listed["a.png"]).status, 200)
            self.assertTrue((root / "_Keep" / "a.png").is_file())
            self.assertFalse(a.exists())

            self.assertEqual(client.post_action("trash", path=listed["b.png"]).status, 200)
            self.assertTrue((root / "_Trash" / "b.png").is_file())
            self.assertFalse(b.exists())

            # Create colliding b.png on disk, then undo trashed b.png -> restores as b_1.png
            new_b_bytes = make_png(22, 22, color=(200, 200, 200, 255))
            b.write_bytes(new_b_bytes)
            self.assertEqual(
                client.post_action("undo", path=listed["b.png"], prev_action="trash").status,
                200,
            )
            self.assertEqual(b.read_bytes(), new_b_bytes, "Existing b.png must not be overwritten")
            self.assertTrue((root / "b_1.png").is_file(), "Undo collision must land at b_1.png")

            # Bucket review: _Keep -> trash moves to <folder>/_Trash (not _Keep/_Trash)
            keep_items = client.get_images(str(Path(auth_root) / "_Keep")).json()["images"]
            keep_a_path = keep_items[0]["path"]
            self.assertEqual(client.post_action("trash", path=keep_a_path).status, 200)
            self.assertTrue((root / "_Trash" / "a.png").is_file())
            self.assertFalse((root / "_Keep" / "_Trash").exists())

            # _Trash -> keep restores to folder
            trash_items = client.get_images(str(Path(auth_root) / "_Trash")).json()["images"]
            trash_a_path = next(e["path"] for e in trash_items if e["name"] == "a.png")
            self.assertEqual(client.post_action("keep", path=trash_a_path).status, 200)
            self.assertTrue(a.is_file())
            self.assertFalse((root / "_Trash" / "a.png").exists())

            # Batch paths returns {done, failed} partial result
            outside = ws.library_dir / "outside.png"
            outside.write_bytes(make_png(16, 16))
            batch_resp = client.post_action("keep", paths=[listed["c.png"], str(outside)])
            self.assertEqual(batch_resp.status, 200)
            batch_json = batch_resp.json()
            self.assertEqual(batch_json["done"], [listed["c.png"]])
            self.assertEqual(len(batch_json["failed"]), 1)
            self.assertTrue((root / "_Keep" / "c.png").is_file())

    def test_t1_fa8_05_live_sse_new_image_and_trash_exclusion(self) -> None:
        nas_info = TargetRegistry().require("nas-feed")
        assert nas_info.path is not None

        with TempWorkspace() as ws:
            root = ws.nas_root_dir
            (root / "_Trash").mkdir(exist_ok=True)
            port = alloc_port()
            _start_nas_feed(ws, nas_info.path, roots=[root], port=port)
            client = MobileFeedClient("127.0.0.1", port)
            auth_root = client.get_state().json()["authorizedFolders"][0]

            with client.open_sse("/api/feed", query={"folder": auth_root}, timeout=10.0) as sse:
                time.sleep(0.2)
                # Write to _Trash first (must be ignored)
                (root / "_Trash" / "ignored_trash.png").write_bytes(
                    make_a1111_png(positive="1girl, ignored", width=32, height=32)
                )
                time.sleep(0.25)
                # Write complete PNG to watched root
                (root / "live_arrival.png").write_bytes(
                    make_a1111_png(positive="1girl, starry sky", width=44, height=60)
                )

                deadline = time.monotonic() + 8.0
                received = None
                while time.monotonic() < deadline:
                    ev = sse.next_event(timeout=max(0.5, deadline - time.monotonic()))
                    if ev.event == "new-image":
                        data = ev.json()
                        self.assertNotEqual(data["name"], "ignored_trash.png")
                        if data["name"] == "live_arrival.png":
                            received = data
                            break
                self.assertIsNotNone(received, "Did not receive SSE new-image for live_arrival.png")
                assert received is not None
                self.assertEqual((received["w"], received["h"]), (44, 60))
                self.assertGreater(received["mtime"], 0)

    def test_t1_fa8_06_nas_upload_list_meta_dims_tree_and_changes_sse(self) -> None:
        nas_info = TargetRegistry().require("nas-feed")
        assert nas_info.path is not None

        with TempWorkspace() as ws:
            root = ws.nas_root_dir
            sub = root / "album_2026"
            sub.mkdir(parents=True)
            (sub / "nested").mkdir()
            port = alloc_port()
            _start_nas_feed(ws, nas_info.path, roots=[root], port=port)
            client = MobileFeedClient("127.0.0.1", port)
            auth_root = client.get_state().json()["authorizedFolders"][0]
            sub_auth = str(Path(auth_root) / "album_2026")

            png1 = make_a1111_png(positive="1girl, lantern, night", width=60, height=80)
            png2 = make_comfy_png(positive="1boy, castle", width=72, height=48)
            mtime_ms = 1_700_000_000_000

            with client.open_sse("/api/changes", query={"folder": sub_auth, "recursive": "1"}, timeout=10.0) as ch_sse:
                time.sleep(0.2)
                u1 = client.post_upload(sub_auth, "up.png", png1, mtime_ms=mtime_ms)
                self.assertEqual(u1.status, 200, u1.text())
                j1 = u1.json()
                self.assertEqual(j1["name"], "up.png")
                self.assertEqual(j1["size"], len(png1))
                ImageOracle.assert_mtime_preserved(sub / "up.png", mtime_ms / 1000.0, tol_s=2.0)

                # Duplicate upload -> up_1.png
                u2 = client.post_upload(sub_auth, "up.png", png2, mtime_ms=mtime_ms + 5000)
                self.assertEqual(u2.status, 200, u2.text())
                j2 = u2.json()
                self.assertEqual(j2["name"], "up_1.png")
                self.assertEqual((sub / "up.png").read_bytes(), png1)
                self.assertEqual((sub / "up_1.png").read_bytes(), png2)

                # Verify SSE event: change fires
                ev = ch_sse.next_event(timeout=6.0)
                self.assertEqual(ev.event, "change")
                self.assertEqual(ev.data, "1")

            # Put a nested image and verify list recursive=0 vs 1
            (sub / "nested" / "deep.png").write_bytes(make_png(30, 30))
            flat = client.get_list(sub_auth, recursive=False).json()
            deep = client.get_list(sub_auth, recursive=True).json()
            self.assertEqual({x["name"] for x in flat}, {"up.png", "up_1.png"})
            self.assertEqual({x["name"] for x in deep}, {"up.png", "up_1.png", "deep.png"})

            # /api/meta & /api/dims
            paths = [j1["path"], j2["path"]]
            metas = client.post_meta(paths).json()
            self.assertEqual(len(metas), 2)
            self.assertIn("lantern", metas[0]["prompt"])
            self.assertIn("castle", metas[1]["prompt"])

            dims = client.post_dims(paths).json()
            self.assertEqual(dims, [[60, 80], [72, 48]])

            # /api/tree
            tree = client.get_tree(auth_root).json()
            album_node = next(n for n in tree if n["name"] == "album_2026")
            self.assertEqual(album_node["images"], 2)
            self.assertTrue(album_node["hasChildren"])

    def test_t1_fa8_07_sfw_filtering_positive_only_and_live_sse(self) -> None:
        nas_info = TargetRegistry().require("nas-feed")
        assert nas_info.path is not None

        with TempWorkspace() as ws:
            root = ws.nas_root_dir
            (root / "sfw_clean.png").write_bytes(
                make_a1111_png(positive="1girl, cozy cafe, latte", negative="lowres")
            )
            (root / "nsfw_pos.png").write_bytes(
                make_a1111_png(positive="1girl, nsfw, bedroom", negative="lowres")
            )
            (root / "neg_only_blocked.png").write_bytes(
                make_a1111_png(positive="1girl, starry sky, lantern", negative="nsfw, nude, explicit")
            )
            (root / "corrupt_unreadable.png").write_bytes(make_corrupt("bad_crc_png"))

            port = alloc_port()
            _start_nas_feed(ws, nas_info.path, roots=[root], port=port, nsfw_tags="nsfw,nude,explicit")
            client = MobileFeedClient("127.0.0.1", port)
            auth_root = client.get_state().json()["authorizedFolders"][0]

            page = client.get_images(auth_root, sfw=True).json()
            visible_names = {e["name"] for e in page["images"]}
            self.assertEqual(visible_names, {"sfw_clean.png", "neg_only_blocked.png"})
            self.assertGreaterEqual(page["hiddenNsfw"], 1)
            self.assertGreaterEqual(page["hiddenUnknown"], 1)

            with client.open_sse("/api/feed", query={"folder": auth_root, "sfw": "1"}, timeout=10.0) as sse:
                time.sleep(0.2)
                (root / "live_nsfw.png").write_bytes(
                    make_a1111_png(positive="1girl, nsfw, explicit", width=32, height=32)
                )
                time.sleep(0.25)
                (root / "live_sfw.png").write_bytes(
                    make_a1111_png(positive="1girl, cherry blossom, sunlight", width=32, height=32)
                )
                ev = sse.next_event(timeout=8.0)
                self.assertEqual(ev.event, "new-image")
                payload = ev.json()
                self.assertEqual(payload["name"], "live_sfw.png")
                with self.assertRaises(TimeoutError):
                    extra = sse.next_event(timeout=0.5)
                    self.fail(f"Unexpected live NSFW SSE event leaked: {extra}")
