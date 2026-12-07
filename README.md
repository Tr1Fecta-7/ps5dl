# ps5dl

A download queue that runs **on a jailbroken PS5**. The console downloads files straight from
`http(s)` links by itself, one after another, even with your computer switched off. Add links and watch progress
from your phone's browser, the desktop app (macOS, Windows, Linux) or a small Python script.

Made for getting your own game backups (dumps, fpkgs, archives) onto a disc-less PS5 without an
SSD and without routing everything through a laptop.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/screenshot-dark.jpg">
    <source media="(prefers-color-scheme: light)" srcset="docs/screenshot-light.jpg">
    <img src="docs/screenshot-dark.jpg" width="720" alt="The ps5dl desktop app: a download in progress at 47%, with the add-to-queue form and a queue of four files below it">
  </picture>
</p>

The Python script shows the same progress in a terminal:

```
  [##########------------------]  36.2%  16.7 GB / 46.1 GB  14.8 MB/s  ETA 0h33m  +2 queued
```

## Features

- **Downloads on the console itself**, with its own HTTPS (mbedTLS + Mozilla CA bundle) over normal
  sockets. It doesn't use Sony's downloader, which fails on https links and IP addresses under
  common jailbreak setups.
- **Fast and expiry-proof:** 1–16 parallel connections (default 8). Each connection sends one request
  for its whole share and keeps it open, so a download keeps going after a time-limited link expires.
- **Queue:** add games any time, even while one is downloading. They run in order.
- **Expired links don't block the queue:** if a queued game's link has expired, the PS5 keeps its
  progress and starts the next one. Give it a fresh link (`relink`) and it comes back to it.
- **Resume** after stop, crash or reboot, from the last finished 8 MB piece per connection.
- **Web page on the PS5:** open `http://<ps5-ip>:8095` on a phone, tablet or any browser on your
  network to add links and manage the queue. Nothing to install.
- **Progress:** a live bar in the app or browser, notifications on the PS5 every 10%, and a log on
  the console.
- **Any link works:** tokens with `&`, `$`, `!` are fine. DNS falls back to 1.1.1.1 / 8.8.8.8 if
  the console's DNS (e.g. `127.0.0.2` from the YouTube exploit) can't resolve a host.

## Phone or any browser

1. On the PS5: run the jailbreak, then send `ps5dl.elf` (from the [Releases](../../releases) page)
   to the ELF loader on port 9021, with your jailbreak's payload menu or a payload sender app.
   The desktop app and the Python script do this for you too.
2. The PS5 shows a notification with the address, like `http://192.168.1.50:8095`. Open it on
   your phone.
3. Paste a direct download link and tap **Add to queue**.

The page works without ftpsrv. ps5dl stays loaded until the PS5 restarts;
after that, send `ps5dl.elf` again. Anyone on your network can open the page, the same as with
ftpsrv, so use it on a network you trust.

## Desktop app

Get it from the [Releases](../../releases) page: a `.dmg` for macOS (Apple Silicon and Intel), a
`.zip` for Windows and a `.tar.gz` for Linux (x86_64 and ARM64). The payload is built into the app,
so there's nothing else to download.

1. On the PS5: run the jailbreak and load ftpsrv (see Requirements below).
2. Open **ps5dl**, type the PS5's IP address and press **Connect**. It's remembered for next time.
3. Paste a direct download link and press **Add to queue**. The file name is filled in from the
   link; the folder defaults to `/data/homebrew`. The app starts the downloader on the PS5 by itself.

The app shows live progress, the queue, and the PS5's log. You can pause, resume, skip, remove,
and give a game a fresh link when its link expires.

First launch on macOS: right-click the app → **Open** (or System Settings → Privacy & Security →
**Open Anyway**), because release builds are not notarized unless signing secrets are set up.
On Windows, SmartScreen may ask: **More info → Run anyway**.

## Requirements

On the PS5:
- A jailbreak with an **ELF loader on port 9021**. Tested: PS5 Pro, firmware 13.60, Relapse.
- For the desktop app and the Python script:
  [**ftpsrv**](https://github.com/ps5-payload-dev/ftpsrv) running (FTP on port 2121). The web
  page doesn't need it.

On your computer: the desktop app, or Python 3 for the command line (nothing else to install).
On a phone: just a browser.

## Command line quick start

1. Download/clone this repo. Keep `ps5dl.elf` next to `ps5dl.py`. It's sent to the PS5
   automatically; don't send it by hand.
2. Load the jailbreak and ftpsrv on the PS5. Turn off rest mode while downloading.
3. Copy a direct download link and save it to a file (macOS: `pbpaste > game1.txt`).
4. Add it:

```sh
python3 ps5dl.py add game1.txt --ps5 192.168.1.50 --out /data/homebrew/game1.7z
```

Add more any time (also while one is downloading):

```sh
python3 ps5dl.py add game2.txt --ps5 192.168.1.50 --out /data/homebrew/game2.7z --no-watch
```

## Commands

All commands take `--ps5 <IP>` (and `--ftp-port` if ftpsrv isn't on 2121).

| Command | What it does |
| --- | --- |
| `add FILE --out PATH` | Add a link to the queue; starts the downloader if needed. Options: `--connections N` (1–16), `--no-watch` |
| `watch` | Progress bar for the queue |
| `queue` | List queued, running, finished and expired games |
| `relink FILE [--job N]` | Fresh link for a game whose link expired (or any queued/skipped one) |
| `skip` | Move past the current game (progress kept) |
| `remove N` | Take game N out of the queue |
| `stop` / `resume` | Pause everything / start again (after stop, reboot or crash) |
| `clear` | Forget finished, failed and skipped entries |
| `clear --all` | Stop and empty the whole queue (partial files stay; re-adding resumes) |
| `log` | Show the PS5-side log |

**Link expired?** If other games are queued, the PS5 moves on automatically. Copy a fresh link for
the **same** file, then `python3 ps5dl.py relink fresh.txt --ps5 <IP>`.

## How it works

- `ps5dl.py` talks to the PS5 over FTP (ftpsrv) and sends `ps5dl.elf` to the ELF loader only when
  the downloader isn't already running. It knows that from a heartbeat in the status file.
- The payload works through `/data/ps5dl/queue/NNNN.job` files (`url=`, `out=`, `connections=`).
  Finished jobs are renamed `.done` / `.failed` / `.skipped` / `.expired`.
- Progress is written to `/data/ps5dl/status.txt` every second. Resume state lives next to the
  download as `<out>.ps5dl` and is deleted when the file is complete.
- Control files: `/data/ps5dl/stop` pauses everything until it's deleted, `/data/ps5dl/skip`
  skips the current game.
- The payload stays loaded with an empty queue and serves the web page on port 8095
  (`src/webui.html`, built into the payload). The page uses a small JSON API: `GET /api/state`,
  and `POST /api/add`, `relink`, `remove`, `skip`, `pause`, `resume`, `clear`.

## Building

### Desktop app

Needs Rust (the version is pinned in `rust-toolchain.toml`; rustup installs it automatically).

```sh
cargo run -p ps5dl-gui               # run it
cargo build --release -p ps5dl-gui   # target/release/ps5dl-gui
cargo test --workspace
```

On Linux, install the build dependencies first (Debian/Ubuntu):
`sudo apt install libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev libx11-xcb-dev libxcb1-dev libfontconfig1-dev libfreetype-dev libvulkan-dev`.
macOS app bundle: `packaging/macos/bundle.sh target/release/ps5dl-gui dist`.

The app embeds `ps5dl.elf` at build time, so rebuild it after rebuilding the payload.

- `crates/ps5dl-core`: talks to the payload over FTP (queue, status, control), the same way
  `ps5dl.py` does.
- `crates/ps5dl-gui`: the app, built with [GPUI](https://gpui.rs) and
  [GPUI Kit](https://gpui-kit.com).

### Releases

Push a tag such as `v1.0.0`. GitHub Actions (`.github/workflows/release.yml`) builds the macOS,
Windows and Linux apps plus the CLI zip and creates a **draft** release. Review it and publish.
To sign and notarize the macOS app, add the repository secrets listed at the top of that workflow.

### PS5 payload

```sh
# PS5 payload (needs https://github.com/ps5-payload-dev/sdk)
make PS5_PAYLOAD_SDK=/opt/ps5-payload-sdk

# Same program for Linux, for testing: uses <dir> instead of /data/ps5dl
make native
./ps5dl-native /tmp/ps5dl-test
```

mbedTLS (3.6.4) is downloaded and configured automatically into `third_party/`. To refresh the
built-in CA certificates: `pip3 install certifi && python3 tools/gen_cacert.py`.

## Extras

Earlier tools that route data through your computer instead. Useful when the console can't
download a link itself.

- `extras/archive_to_ps5.py` downloads a `.zip`/`.7z` over parallel connections, unpacks it in
  memory and writes the files to the PS5 over FTP, using no disk space on the computer. Modes:
  `list`, `ftp`, `serve` (stored zip → link for ps5upload), `speedtest`. Needs `pip3 install py7zr`
  for 7z.
- `extras/link_bridge.py` replays a browser download request (cookies included) as a local link,
  for tools like ps5upload.

## Notes

- Unpack archives afterwards on the console with an unpacking payload, and install fpkgs with your
  usual setup. You need room for the archive and its unpacked contents until you delete the archive.
- Tested with a simulated PS5 (real ftpsrv, the same code built for Linux) and on a real PS5 Pro on
  13.60. Speed is usually limited by the PS5's Wi-Fi; Ethernet helps a lot.
- Use it for content you're entitled to, such as backups of games you own.

## License

GPLv3. See [LICENSE](LICENSE) and [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
