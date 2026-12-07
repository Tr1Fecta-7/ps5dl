#!/usr/bin/env python3
"""Turn src/webui.html (the page the payload serves on port 8095) into
src/webui.h. The Makefile runs this whenever the page changes."""
import os

here = os.path.dirname(os.path.abspath(__file__))
src = os.path.join(here, "..", "src", "webui.html")
out = os.path.join(here, "..", "src", "webui.h")
data = open(src, "rb").read()
with open(out, "w") as f:
    f.write("/* Generated from webui.html by tools/gen_webui.py - edit that instead. */\n")
    f.write("static const unsigned char ps5dl_webui[] = {\n")
    for i in range(0, len(data), 16):
        f.write("  " + ",".join(f"0x{b:02x}" for b in data[i:i + 16]) + ",\n")
    f.write("};\n")
    f.write(f"static const unsigned int ps5dl_webui_len = {len(data)};\n")
print(f"wrote {os.path.relpath(out)} ({len(data)} bytes)")
