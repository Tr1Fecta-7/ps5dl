#!/usr/bin/env python3
"""Regenerate src/cacert.h from the Mozilla CA bundle shipped with certifi.

    pip3 install certifi
    python3 tools/gen_cacert.py
"""
import os
import certifi

here = os.path.dirname(os.path.abspath(__file__))
out = os.path.join(here, "..", "src", "cacert.h")
data = open(certifi.where(), "rb").read() + b"\0"
with open(out, "w") as f:
    f.write(f"/* Mozilla CA bundle (certifi {certifi.__version__}), NUL-terminated for mbedTLS */\n")
    f.write("static const unsigned char ps5dl_cacert[] = {\n")
    for i in range(0, len(data), 16):
        f.write("  " + ",".join(f"0x{b:02x}" for b in data[i:i + 16]) + ",\n")
    f.write("};\n")
    f.write(f"static const unsigned int ps5dl_cacert_len = {len(data)};\n")
print(f"wrote {out} ({len(data)} bytes, certifi {certifi.__version__})")
