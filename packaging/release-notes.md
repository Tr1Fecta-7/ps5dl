## Downloads

| You have | Download | How to start |
| --- | --- | --- |
| **macOS** (Apple Silicon or Intel) | `ps5dl-…-macos-universal.dmg` | Open the DMG and drag **ps5dl** to Applications. First launch: right-click the app → **Open** (or System Settings → Privacy & Security → **Open Anyway**). |
| **Windows** 10/11 | `ps5dl-…-windows-x86_64.zip` | Unzip and run `ps5dl.exe`. If SmartScreen appears: **More info → Run anyway**. Allow it on private networks if Windows Firewall asks. |
| **Linux** x86_64 / ARM64 | `ps5dl-…-linux-<arch>.tar.gz` | Unpack, then run `./ps5dl-gui`, or `./install.sh` to add it to your app menu. Needs a Vulkan-capable graphics driver (Mesa is fine). |
| Command line (any OS with Python 3) | `ps5dl-…-cli.zip` | `python3 ps5dl.py add …` — see the README. |

The app has the PS5 payload built in, so you don't need `ps5dl.elf` separately. It's attached on its own for people who send payloads by hand.

**On the PS5:** run your jailbreak (ELF loader on port 9021) and load ftpsrv (port 2121). Then type the PS5's IP into the app and press **Connect**.

Checksums are in `SHA256SUMS.txt`.
