# Mobile Guide (Comfy Reels)

[← Back to README](../../../README.en.md) · [한국어 버전](../ko/mobile-reels.md)

Browse and curate large AI image folders from your phone in a vertical Reels-style feed—and watch new ComfyUI outputs arrive in **real time (`LIVE`)**. For always-on Linux/Docker hosting, see [nas-feed/README.md](../../../nas-feed/README.md).

---

## 1. Enable & Connect

1. Open ⚙️ **Settings → Mobile & NSFW** in the desktop app and turn on **Enable Server**.
2. Turn **off** **Restrict to this PC** so phones on your LAN can reach it.
3. Open the displayed **Access URL** (`http://192.168.x.x:4882`) in your mobile browser.

## 2. Authorized Folders

Click `+` next to **Authorized Folders** in Settings to pin permanent root folders. Your phone can browse those folders and their subdirectories anytime—even when the desktop app is showing a different folder.

## 3. Feed Controls

- **Vertical Snap Scroll**: Swipe up/down to flip cleanly through images one at a time.
- **Curate**: Swipe left (🗑️ Trash) / right (⭐ Keep) or tap the side action rail (**Keep / Prompt / Skip / Save / Trash**), with brief post-action **Undo**.
- **Double-Tap & Pinch Zoom**: Inspect fine details up close.
- **Scroll Up for Earlier Images**: Resuming mid-folder still lets you scroll upward seamlessly to review earlier images.
- **Sort Order**: Choose **Oldest / Newest / A–Z / Z–A** in the folder browser.
- **Path-Anchored Resume & Jump**: Last position is saved by **file path** rather than index, so curating earlier images never shifts your resume point. Tap the center index counter to jump by number or hop straight to **Latest**.
- **Left/Right Handed (`SIDE`)**: Toggle the action rail side from the header.
- **Large-Folder Streaming**: Cursor-based pagination anchored to the last received file prevents skipped items while curating, and keeps only a small sliding window of full-res images in memory.

## 4. End-of-Feed Refresh

- Pull up on the end-of-feed card or tap `↻ Check for new images` to check for newly generated files (also triggered automatically upon reaching the end).
- Newly discovered images append and advance to the first new item.

## 5. LIVE (Real-Time Generation Feed)

The header **LIVE** button acts as both a real-time follow toggle and a **jump-to-latest** shortcut:

| State | Badge | On Tap |
|---|---|---|
| Off / Browse view | `LIVE` | Start following + jump to the latest image |
| On, viewing older items | `LIVE ↓12` (amber) | Jump to latest (shows how many new images arrived ahead) |
| On, viewing latest | `● LIVE` (red) | Stop following |

- While viewing the latest image, focus follows each new generation automatically. If you scroll back to inspect earlier images, LIVE never steals focus—it simply increments the `LIVE ↓N` indicator.
- Each folder watcher is independent, so **multiple devices can watch different folders simultaneously**.

## 6. SFW Mode

- Toggle **SFW** in the header to hide images matching your NSFW Content Filter keywords—**including newly arriving `LIVE` images** (unindexed files are parsed directly on disk).
- Images whose prompts cannot be read are safely hidden, with a `"N hidden as unjudged"` count shown in the folder browser. Index the folder via **Settings → Database Management** to minimize unjudged counts.

## 7. Navigation & Standalone PWA Mode

- Hash URLs (`#/browse?p=…`, `#/feed?p=…`) preserve full history so browser **Back** steps cleanly from Feed → Folder → Parent → Root, and closes zoom/jump overlays without exiting the feed.
- Use **Add to Home Screen** (Android / iOS) to run Comfy Reels full-screen without a browser address bar.
