# nas-feed — the mobile feed on a NAS

ComfyView's mobile page (`crates/mobile-core/src/mobile_index.html`) and its shared Axum
server (`crates/mobile-core/src/server.rs`, `auth.rs`) packaged as a standalone Linux server,
so the feed keeps running when the PC is off. Both `apps/comfyview-gpui` and `nas-feed`
depend on `crates/mobile-core`; a change to the page or server reaches both builds.

What differs from the desktop app's server:

| | Desktop app | nas-feed |
|---|---|---|
| Folders | the ones you authorize in Settings | `FEED_ROOTS` |
| SFW prompts | the app's image index | its own cache (`/data/prompts.db`), filled in the background per folder |
| Keep / Trash / Undo | through the app's file operations (index updated) | plain moves into `_Keep` / `_Trash`, same no-overwrite rule |
| Access | LAN / localhost | optional password (`FEED_PASSWORD`) |
| Upload | — | `POST /api/upload` ("Move to NAS" in the desktop app) |

## Prebuilt Linux binary

Prebuilt Linux x86-64 binaries (`nas-feed-linux-x64.tar.gz`) are published automatically on
[GitHub Releases](https://github.com/IDKonly/Comfy-image-browser/releases) for direct deployment
on Linux hosts alongside the Synology Docker workflow below.

## Synology (DS224+, Container Manager)

1. **Image**: load `comfy-feed.tar.gz` under Container Manager → Image → Import, or build it
   from the repository root:
   ```
   docker build -f nas-feed/Dockerfile -t comfy-feed .
   docker save comfy-feed:latest | gzip > comfy-feed.tar.gz
   ```
   The DS224+ is x86-64 (Celeron J4125), so an image built on a normal PC runs as is.
2. **Folders**: create `docker/comfy-feed/{data,cache}` and decide where the images live.
3. **Project**: Container Manager → Project → Create, path `/volume2/docker/comfy-feed`,
   using `compose.yaml`. Before starting it, edit:
   - `FEED_PASSWORD`: the password for the page and the desktop app.
   - the `/images` volume: the NAS folder with your images (one line per extra root, with
     `FEED_ROOTS=/images,/more`).
   - `user`: the NAS user that should own moved/uploaded files (`id <user>` over SSH;
     1026:100 is the usual first account).
4. **Phone**: open `http://<nas>:4882`, enter the password once (a session cookie keeps you signed in; it holds a key derived from the password, not the password).
5. **Desktop app**: Settings → NAS Server, address `http://<nas>:4882` and the same password,
   then **Test connection**. Use **Folder Actions → Move to NAS…** in the header or right-click
   an image → **Move to NAS…** (acts on the checked images when the clicked one is among them).

## Configuration

| Variable | Default | |
|---|---|---|
| `FEED_ROOTS` | `/images` (in the image) | folders to serve, comma-separated |
| `FEED_PORT` | `4882` | |
| `FEED_PASSWORD` | unset | unset = anyone who can reach the port can browse, move and upload. Wrong tries wait 1 s each, 10 a minute at most. `FEED_TOKEN` is the older name, used when this is unset |
| `FEED_DATA` | `/data` | prompt cache |
| `FEED_NSFW_TAGS` | the app's built-in list | comma-separated SFW-mode keywords |
| `TMPDIR` | `/cache` | thumbnail cache |
| `RUST_LOG` | `info` | |

## Upload API

`POST /api/upload?folder=<absolute server folder>&name=<file name>&mtime=<epoch ms>`, body =
the file. The folder must lie under a root (created if missing; not inside `_…`/`.…`
folders). The file is written to a hidden partial file and published under its name — or
`name_1.png` if the name is taken; nothing is ever replaced — with the given mtime. The answer
is `{"path", "name", "size"}`; the desktop app removes its copy only when `size` matches.

## Development

```
cd nas-feed
cargo test
FEED_ROOTS=/some/folder FEED_DATA=./data FEED_PORT=4890 cargo run --release
```
