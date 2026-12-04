# Third-party notices

- **PS5 payload SDK** (https://github.com/ps5-payload-dev/sdk): GPLv3+. `ps5dl.elf` is built
  with and linked against it, which is why this project is GPLv3.
- **Mbed TLS 3.6.4** (https://github.com/Mbed-TLS/mbedtls): Apache-2.0. Downloaded at build time
  and statically linked into `ps5dl.elf`.
- **Mozilla CA certificate bundle**, via certifi (https://github.com/certifi/python-certifi):
  MPL-2.0. Embedded in `src/cacert.h`.
- **GPUI** (https://github.com/zed-industries/zed) and **GPUI Kit / GPUI Component**
  (https://github.com/longbridge/gpui-kit): Apache-2.0. Used by the desktop app.
- **Lucide icons** (https://lucide.dev): ISC (some icons MIT). Bundled in the desktop app.
- Other Rust crates used by the desktop app are under their own licenses (mostly MIT/Apache-2.0);
  run `cargo tree` to list them.
- **Orbitron** font (https://github.com/theleagueof/orbitron): SIL Open Font License 1.1. The
  "ps5dl" wordmark in the app icons (`packaging/icons/*.svg`) and in the desktop app
  (`crates/ps5dl-gui/assets/brand/`) is drawn from its outlines.
- **Inter** font (https://github.com/rsms/inter): SIL Open Font License 1.1. Bundled in the
  desktop app; license in `crates/ps5dl-gui/assets/fonts/Inter-LICENSE.txt`.
- **JetBrains Mono** font (https://github.com/JetBrains/JetBrainsMono): SIL Open Font License
  1.1. Bundled in the desktop app; license in `crates/ps5dl-gui/assets/fonts/JetBrainsMono-OFL.txt`.
