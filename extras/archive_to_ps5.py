#!/usr/bin/env python3
"""
archive_to_ps5.py - get a .zip / .7z from a download link onto your PS5
without saving it on your Mac.

It replays the download request your browser made (same URL, cookies and
user agent, from "Copy as cURL"), reads the archive straight from the link,
and writes the files inside it onto the PS5 over FTP as they come out.

Commands
  list   Show what is inside the archive (only reads the index, fast).
  ftp    Extract everything (or chosen files) straight onto the PS5 over FTP.
  speedtest  Measure download speed and FTP speed separately to find the slow part.
  serve  Only for a .zip made with NO compression ("store" mode): serve the
         .pkg inside it as a normal link for ps5upload's link install, so
         ps5upload can stream-install it with full speed.

Examples
  python3 archive_to_ps5.py list request.txt
  python3 archive_to_ps5.py ftp  request.txt --ps5 192.168.1.50 --port 2121 --dest /data/homebrew
  python3 archive_to_ps5.py ftp  request.txt --ps5 192.168.1.50 --only .pkg --dest /data/pkg
  python3 archive_to_ps5.py serve request.txt

Plain direct link (TorBox, CDN, etc.): copy the link, then run
`pbpaste > request.txt` - no cURL needed, tokens are kept exactly.

Getting request.txt: in Chrome, open the download page, Cmd+Option+I ->
Network tab, click Download, right-click the request for the file ->
Copy -> Copy as cURL, cancel the browser download, then in Terminal run
`pbpaste > request.txt`.

.7z needs py7zr:   pip3 install py7zr
.zip needs nothing extra.

Re-running `ftp` skips files that are already on the PS5 with the same size,
so if a transfer drops you can just run it again.
"""

import argparse
import ftplib
import http.server
import io
import os
import shlex
import struct
import sys
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
import zipfile

CHUNK = 1024 * 1024
DROP_REQ = {
    "host", "connection", "range", "accept-encoding", "content-length",
    "if-range", "if-none-match", "if-modified-since", "upgrade-insecure-requests",
    "proxy-connection", "te", "priority",
}


# ---------------------------------------------------------------- request --

def safe_url(url):
    """Escape spaces/non-ASCII without touching existing %-escapes or token chars."""
    return urllib.parse.quote(url, safe=":/?#[]@!$&'()*+,;=%~")


def parse_curl(text):
    """Pull the URL and headers out of a 'Copy as cURL' command,
    or accept a bare link pasted on its own."""
    bare = text.strip()
    if bare.startswith(("http://", "https://")) and not any(c.isspace() for c in bare):
        return safe_url(bare), {}
    text = text.replace("\\\r\n", " ").replace("\\\n", " ").replace("^\n", " ")
    toks = shlex.split(text)
    url, headers = None, {}
    i = 0
    while i < len(toks):
        t = toks[i]
        nxt = toks[i + 1] if i + 1 < len(toks) else None
        if t in ("-H", "--header") and nxt is not None:
            k, _, v = nxt.partition(":")
            headers[k.strip()] = v.strip()
            i += 2
            continue
        if t in ("-b", "--cookie") and nxt is not None:
            headers["Cookie"] = nxt
            i += 2
            continue
        if t in ("-A", "--user-agent") and nxt is not None:
            headers["User-Agent"] = nxt
            i += 2
            continue
        if t in ("-e", "--referer") and nxt is not None:
            headers["Referer"] = nxt
            i += 2
            continue
        if t == "--url" and nxt is not None:
            url = nxt
            i += 2
            continue
        if t.startswith(("http://", "https://")):
            url = t
        i += 1
    if not url:
        sys.exit("Couldn't find a URL in that cURL command.")
    return safe_url(url), {k: v for k, v in headers.items() if k.lower() not in DROP_REQ}


def load_request(path):
    text = sys.stdin.read() if path == "-" else open(path).read()
    return parse_curl(text)


# ------------------------------------------------- seekable remote file --

class LinkExpired(Exception):
    pass


class RemoteFile(io.RawIOBase):
    """A read-only, seekable file backed by HTTP Range requests.

    Sequential reads reuse one open connection; a seek opens a new one.
    Dropped connections are reopened at the current position.
    """

    def __init__(self, url, headers, retries=8, connections=1, request_path=None):
        super().__init__()
        self.url, self.headers, self.retries = url, headers, retries
        self.request_path = request_path
        self._refresh_lock = threading.Lock()
        self.pos = 0
        self._resp = None
        self._resp_pos = None
        self.size = None
        self.size = self._probe_size()
        self.connections = max(1, connections)
        if self.connections > 1:
            from concurrent.futures import ThreadPoolExecutor
            self._pool = ThreadPoolExecutor(max_workers=self.connections)
            self._blocks = {}
            self._lock = threading.Lock()

    def _open(self, start, end=None):
        while True:
            url, headers = self.url, self.headers
            try:
                return self._open_once(url, headers, start, end)
            except LinkExpired as e:
                # Mid-transfer: wait for a fresh link and carry on from here.
                if self.size is None or not self.request_path:
                    raise RuntimeError(str(e)) from None
                self._refresh_link(url, str(e))

    def _open_once(self, url, headers, start, end=None):
        h = dict(headers)
        h["Accept-Encoding"] = "identity"
        h["Range"] = f"bytes={start}-{'' if end is None else end}"
        req = urllib.request.Request(url, headers=h)
        try:
            r = urllib.request.urlopen(req, timeout=60)
        except urllib.error.HTTPError as e:
            if e.code in (401, 403, 404, 410, 498):
                raise LinkExpired(f"Download server answered {e.code}: the link or session "
                                  f"has expired.") from None
            raise ConnectionError(f"HTTP {e.code}") from None
        if (r.headers.get("Content-Type") or "").lower().startswith("text/html"):
            r.close()
            raise LinkExpired("The link returned a web page, not the file (expired, or not "
                              "the actual download link).")
        if r.status != 206 and start > 0:
            r.close()
            raise RuntimeError("This server ignores Range requests, so the archive can't "
                               "be read without downloading it whole.")
        return r

    def _refresh_link(self, failed_url, why):
        with self._refresh_lock:
            if self.url != failed_url:
                return  # another connection already got a fresh link
            self._drop_quiet()
            try:
                mtime = os.path.getmtime(self.request_path)
            except OSError:
                mtime = 0
            print(f"\n\n  {why}\n  PAUSED - nothing is lost. Get a fresh link for the SAME file, "
                  f"copy it, and in another Terminal tab (same folder) run:\n\n"
                  f"      pbpaste > {self.request_path}\n\n"
                  f"  The transfer continues from where it stopped.", flush=True)
            while True:
                time.sleep(2)
                try:
                    m = os.path.getmtime(self.request_path)
                except OSError:
                    continue
                if m == mtime:
                    continue
                mtime = m
                try:
                    url, headers = load_request(self.request_path)
                    r = self._open_once(url, headers, 0, 0)
                    cr = r.headers.get("Content-Range", "")
                    r.close()
                    total = int(cr.rsplit("/", 1)[1]) if "/" in cr else None
                except SystemExit:
                    print("  That file doesn't contain a link yet; waiting...", flush=True)
                    continue
                except Exception as e:
                    print(f"  New link doesn't work yet ({e}); waiting for another...", flush=True)
                    continue
                if total != self.size:
                    print(f"  That link is a different file ({total} bytes, expected {self.size}). "
                          f"Waiting for the right one...", flush=True)
                    continue
                self.url, self.headers = url, headers
                print("  Fresh link accepted, continuing.\n", flush=True)
                return

    def _drop_quiet(self):
        try:
            self._drop()
        except Exception:
            pass

    def _probe_size(self):
        r = self._open(0, 0)
        cr = r.headers.get("Content-Range", "")
        cl = r.headers.get("Content-Length")
        status = r.status
        r.close()
        if "/" in cr and cr.rsplit("/", 1)[1].strip().isdigit():
            return int(cr.rsplit("/", 1)[1])
        if status == 200 and cl:
            raise RuntimeError("This server ignores Range requests, so the archive can't "
                               "be read without downloading it whole.")
        raise RuntimeError("Couldn't tell how big the file is (no Content-Range).")

    def readable(self):
        return True

    def seekable(self):
        return True

    def tell(self):
        return self.pos

    def seek(self, offset, whence=io.SEEK_SET):
        if whence == io.SEEK_SET:
            self.pos = offset
        elif whence == io.SEEK_CUR:
            self.pos += offset
        elif whence == io.SEEK_END:
            self.pos = self.size + offset
        self.pos = max(0, self.pos)
        return self.pos

    def _drop(self):
        if self._resp is not None:
            try:
                self._resp.close()
            except Exception:
                pass
        self._resp = None
        self._resp_pos = None

    # ---- parallel mode: fetch the next few blocks over several connections
    BLOCK = 8 * 1024 * 1024

    def _fetch_block(self, idx):
        start = idx * self.BLOCK
        end = min(start + self.BLOCK, self.size) - 1
        for attempt in range(self.retries + 1):
            try:
                r = self._open(start, end)
                try:
                    data = r.read()
                finally:
                    r.close()
                if len(data) != end - start + 1:
                    raise ConnectionError(f"short read ({len(data)} of {end - start + 1} bytes)")
                return data
            except RuntimeError:
                raise
            except Exception as e:
                if attempt == self.retries:
                    raise RuntimeError(f"Download kept failing: {e}") from None
                time.sleep(min(30, 2 ** attempt))

    def _readinto_parallel(self, b):
        with self._lock:
            idx = self.pos // self.BLOCK
            last = (self.size - 1) // self.BLOCK
            window = range(idx, min(idx + self.connections, last + 1))
            for k in list(self._blocks):
                if k not in window:
                    self._blocks.pop(k).cancel()
            for k in window:
                if k not in self._blocks:
                    self._blocks[k] = self._pool.submit(self._fetch_block, k)
            fut = self._blocks[idx]
        data = fut.result()
        off = self.pos - idx * self.BLOCK
        n = min(len(b), len(data) - off)
        b[:n] = data[off:off + n]
        self.pos += n
        return n

    def readinto(self, b):
        if self.pos >= self.size:
            return 0
        if self.connections > 1:
            return self._readinto_parallel(b)
        for attempt in range(self.retries + 1):
            try:
                if self._resp is None or self._resp_pos != self.pos:
                    self._drop()
                    self._resp = self._open(self.pos)
                    self._resp_pos = self.pos
                n = self._resp.readinto(b)
                if not n:
                    raise ConnectionError("connection closed early")
                self.pos += n
                self._resp_pos += n
                return n
            except RuntimeError:
                raise
            except Exception as e:
                self._drop()
                if attempt == self.retries:
                    raise RuntimeError(f"Download kept failing: {e}") from None
                wait = min(30, 2 ** attempt)
                print(f"\n  connection dropped ({e}); retrying in {wait}s...", flush=True)
                time.sleep(wait)

    def close(self):
        self._drop()
        if self.connections > 1:
            for f in self._blocks.values():
                f.cancel()
            self._pool.shutdown(wait=False, cancel_futures=True)
        super().close()


def open_remote(url, headers, connections=1, request_path=None):
    raw = RemoteFile(url, headers, connections=connections, request_path=request_path)
    return raw, io.BufferedReader(raw, buffer_size=CHUNK)


def archive_kind(buf):
    head = buf.peek(6)[:6]
    if head[:4] == b"PK\x03\x04" or head[:4] == b"PK\x05\x06":
        return "zip"
    if head == b"7z\xbc\xaf\x27\x1c":
        return "7z"
    if head[:4] == b"\x7fCNT":
        return "pkg"
    return None


# ---------------------------------------------------------------- helpers --

def clean_name(name):
    """Archive member name -> safe relative path, or None to skip it."""
    parts = [p for p in name.replace("\\", "/").split("/") if p not in ("", ".")]
    if not parts or ".." in parts:
        return None
    return "/".join(parts)


def human(n):
    for unit in ("B", "KB", "MB", "GB", "TB"):
        if n < 1024 or unit == "TB":
            return f"{n:.1f} {unit}" if unit != "B" else f"{n} B"
        n /= 1024


class Progress:
    def __init__(self, total):
        self.total, self.done, self.start = total, 0, time.time()
        self.last = 0
        self.lock = threading.Lock()

    def add(self, n):
        with self.lock:
            self.done += n
            now = time.time()
            if now - self.last >= 1 or self.done >= self.total:
                self.last = now
                rate = self.done / max(now - self.start, 0.001)
                pct = 100 * self.done / self.total if self.total else 100
                print(f"\r  {human(self.done)} / {human(self.total)}  ({pct:.1f}%)  "
                      f"{human(rate)}/s      ", end="", flush=True)


def wanted(name, only):
    return not only or any(o.lower() in name.lower() for o in only)


# -------------------------------------------------------------------- FTP --

class PS5Ftp:
    """One FTP session per thread (7z can decompress folders in parallel)."""

    def __init__(self, host, port, user, password):
        self.args = (host, port, user, password)
        self.local = threading.local()
        self.made = set()
        self.made_lock = threading.Lock()

    def ftp(self):
        f = getattr(self.local, "ftp", None)
        if f is None:
            host, port, user, password = self.args
            f = ftplib.FTP()
            f.connect(host, port, timeout=60)
            f.login(user, password)
            f.voidcmd("TYPE I")
            self.local.ftp = f
        return f

    def mkdirs(self, path):
        parts = [p for p in path.split("/") if p]
        cur = ""
        for p in parts:
            cur += "/" + p
            with self.made_lock:
                if cur in self.made:
                    continue
                self.made.add(cur)
            try:
                self.ftp().mkd(cur)
            except ftplib.error_perm:
                pass  # already exists

    def size(self, path):
        try:
            return self.ftp().size(path)
        except (ftplib.error_perm, ftplib.error_reply):
            return None

    def open_store(self, path, offset=0):
        """Start writing a file. With offset > 0, try to continue a partial file
        (FTP REST). Returns (connection, offset actually used)."""
        if offset:
            try:
                return self.ftp().transfercmd("STOR " + path, rest=offset), offset
            except ftplib.all_errors as e:
                print(f"\n  (server can't resume files: {e}; rewriting {path} from the start)",
                      flush=True)
                self.local.ftp = None
        return self.ftp().transfercmd("STOR " + path), 0

    def finish_store(self, conn):
        conn.close()
        self.ftp().voidresp()

    def quit(self):
        f = getattr(self.local, "ftp", None)
        if f is not None:
            try:
                f.quit()
            except Exception:
                pass


def remote_path(dest, rel):
    return dest.rstrip("/") + "/" + rel


# --------------------------------------------------------------- commands --

def cmd_list(args):
    url, headers = load_request(args.request)
    raw, buf = open_remote(url, headers)
    kind = archive_kind(buf)
    print(f"Archive: {human(raw.size)}, type: {kind or 'unknown'}\n")
    if kind == "zip":
        with zipfile.ZipFile(buf) as z:
            for i in z.infolist():
                how = "stored" if i.compress_type == zipfile.ZIP_STORED else "compressed"
                print(f"  {human(i.file_size):>10}  {how:<10}  {i.filename}")
    elif kind == "7z":
        py7zr = need_py7zr()
        with py7zr.SevenZipFile(buf) as z:
            for i in z.list():
                if not i.is_directory:
                    print(f"  {human(i.uncompressed or 0):>10}  {i.filename}")
    elif kind == "pkg":
        print("This is a plain package, not an archive. Use link_bridge.py with ps5upload.")
    else:
        print("Not a .zip or .7z (or the link returned something else).")


def need_py7zr():
    try:
        import py7zr  # noqa: F401
        return py7zr
    except ImportError:
        sys.exit("This is a .7z archive. Install the reader first:  pip3 install py7zr")


def cmd_ftp(args):
    url, headers = load_request(args.request)
    raw, buf = open_remote(url, headers, args.connections,
                           None if args.request == "-" else args.request)
    kind = archive_kind(buf)
    ps5 = PS5Ftp(args.ps5, args.port, args.user, args.password)
    try:
        ps5.ftp()
    except Exception as e:
        sys.exit(f"Couldn't connect to FTP on {args.ps5}:{args.port} ({e}). "
                 f"Is the FTP payload running?")
    dest = "/" + args.dest.strip("/")
    print(f"Archive: {human(raw.size)} ({kind}), writing to {args.ps5}:{dest}, "
          f"{args.connections} download connection(s)\n", flush=True)

    if kind == "zip":
        ftp_from_zip(buf, ps5, dest, args.only)
    elif kind == "7z":
        ftp_from_7z(buf, ps5, dest, args.only)
    else:
        sys.exit("Not a .zip or .7z. For a plain .pkg use link_bridge.py with ps5upload.")
    ps5.quit()
    print("\nDone.")


def ftp_from_zip(buf, ps5, dest, only):
    with zipfile.ZipFile(buf) as z:
        items = []
        for info in z.infolist():
            rel = clean_name(info.filename)
            if rel is None or info.is_dir() or not wanted(rel, only):
                continue
            items.append((info, rel))
        total = sum(i.file_size for i, _ in items)
        prog = Progress(total)
        print(f"{len(items)} files, {human(total)} unpacked", flush=True)
        for info, rel in items:
            rp = remote_path(dest, rel)
            have = ps5.size(rp)
            if have is not None and have == info.file_size:
                prog.add(info.file_size)
                continue
            if have is None or have > info.file_size:
                have = 0
            ps5.mkdirs(rp.rsplit("/", 1)[0])
            conn, skip = ps5.open_store(rp, have)
            if skip:
                print(f"\n  resuming {rel} at {human(skip)} (catching up without re-sending)",
                      flush=True)
            try:
                with z.open(info) as src:
                    while True:
                        data = src.read(CHUNK)
                        if not data:
                            break
                        if skip:
                            cut = min(skip, len(data))
                            skip -= cut
                            prog.add(cut)
                            data = data[cut:]
                            if not data:
                                continue
                        conn.sendall(data)
                        prog.add(len(data))
            finally:
                ps5.finish_store(conn)


def ftp_from_7z(buf, ps5, dest, only):
    py7zr = need_py7zr()
    from py7zr.io import NullIO, Py7zIO, WriterFactory

    class FtpWriter(Py7zIO):
        def __init__(self, rp, prog, have=0):
            self.prog, self.written, self.closed = prog, 0, False
            ps5.mkdirs(rp.rsplit("/", 1)[0])
            self.conn, self.skip = ps5.open_store(rp, have)
            if self.skip:
                print(f"\n  resuming {rp} at {human(self.skip)} (catching up without re-sending)",
                      flush=True)

        def write(self, s):
            n = len(s)
            if self.skip:
                cut = min(self.skip, n)
                self.skip -= cut
                self.written += cut
                self.prog.add(cut)
                s = s[cut:]
            if s:
                self.conn.sendall(s)
                self.written += len(s)
                self.prog.add(len(s))
            return n

        def read(self, size=None):
            return b""

        def seek(self, offset, whence=0):
            return self.written

        def flush(self):
            pass

        def size(self):
            return self.written

        def close(self):
            if not self.closed:
                self.closed = True
                ps5.finish_store(self.conn)

    class CountingNull(NullIO):
        """Skipped file: 7z still has to decompress it, we just drop the bytes."""
        def __init__(self, prog):
            super().__init__()
            self.prog = prog

        def write(self, data):
            self.prog.add(len(data))
            return len(data)

    class Factory(WriterFactory):
        def __init__(self, sizes, prog):
            self.sizes, self.prog, self.open = sizes, prog, []

        def create(self, filename):
            rel = clean_name(filename)
            if rel is None:
                return NullIO()
            rp = remote_path(dest, rel)
            size = self.sizes.get(filename)
            have = ps5.size(rp)
            if size is not None and have is not None and have == size:
                return CountingNull(self.prog)
            if size is None or have is None or have > size:
                have = 0
            w = FtpWriter(rp, self.prog, have)
            self.open.append(w)
            return w

    with py7zr.SevenZipFile(buf) as z:
        infos = [i for i in z.list() if not i.is_directory]
        targets = [i.filename for i in infos if clean_name(i.filename) and wanted(i.filename, only)]
        sizes = {i.filename: (i.uncompressed or 0) for i in infos}
        total = sum(sizes[t] for t in targets)
        print(f"{len(targets)} files, {human(total)} unpacked", flush=True)
        if any(i.uncompressed is None for i in infos):
            print("(note: some sizes unknown, progress may be off)", flush=True)
        prog = Progress(total)
        fac = Factory(sizes, prog)
        z.extract(targets=targets if only else None, factory=fac)
        for w in fac.open:  # make sure every file was finished on the PS5
            w.close()


def cmd_serve(args):
    url, headers = load_request(args.request)
    raw, buf = open_remote(url, headers)
    if archive_kind(buf) != "zip":
        sys.exit("serve only works with a .zip. For a .7z use the ftp command.")
    with zipfile.ZipFile(buf) as z:
        pkgs = [i for i in z.infolist() if i.filename.lower().endswith(".pkg")]
        if args.member:
            pkgs = [i for i in z.infolist() if i.filename == args.member]
        if not pkgs:
            sys.exit("No .pkg found in the zip (use --member to name the file).")
        if len(pkgs) > 1:
            print("Several packages in the zip, pick one with --member:")
            for i in pkgs:
                print("  ", i.filename)
            sys.exit(1)
        info = pkgs[0]
        if info.compress_type != zipfile.ZIP_STORED:
            sys.exit("That .pkg is compressed inside the zip, so it can't be served as a "
                     "link. Use the ftp command instead, or re-zip with no compression.")
        if info.flag_bits & 0x1:
            sys.exit("The zip is encrypted; that isn't supported.")
    # find where the file's bytes start: local header is 30 bytes + name + extra
    buf.seek(info.header_offset)
    hdr = buf.read(30)
    if hdr[:4] != b"PK\x03\x04":
        sys.exit("Unexpected zip layout.")
    name_len, extra_len = struct.unpack("<HH", hdr[26:30])
    start = info.header_offset + 30 + name_len + extra_len
    length = info.file_size
    raw.close()

    name = os.path.basename(info.filename)
    local = f"http://127.0.0.1:{args.port}/{urllib.parse.quote(name)}"

    class Handler(http.server.BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def _go(self, body):
            a, b = 0, length - 1
            rng = self.headers.get("Range", "")
            partial = rng.startswith("bytes=")
            if partial:
                s, _, e = rng[6:].split(",")[0].partition("-")
                if s == "":  # suffix range: last N bytes
                    a = max(0, length - int(e))
                else:
                    a = int(s)
                    b = min(int(e), length - 1) if e else length - 1
                if a > b or a >= length:
                    self.send_response(416)
                    self.send_header("Content-Range", f"bytes */{length}")
                    self.send_header("Content-Length", "0")
                    self.end_headers()
                    return
            h = dict(headers)
            h["Accept-Encoding"] = "identity"
            h["Range"] = f"bytes={start + a}-{start + b}"
            try:
                up = urllib.request.urlopen(urllib.request.Request(url, headers=h), timeout=60)
            except Exception as ex:
                self.send_error(502, f"Upstream error: {ex}")
                return
            self.send_response(206 if partial else 200)
            self.send_header("Content-Length", str(b - a + 1))
            self.send_header("Accept-Ranges", "bytes")
            self.send_header("Content-Type", "application/octet-stream")
            if partial:
                self.send_header("Content-Range", f"bytes {a}-{b}/{length}")
            self.end_headers()
            if not body:
                up.close()
                return
            try:
                while True:
                    data = up.read(CHUNK)
                    if not data:
                        break
                    self.wfile.write(data)
            except (BrokenPipeError, ConnectionResetError):
                pass
            finally:
                up.close()

        def do_GET(self):
            self._go(True)

        def do_HEAD(self):
            self._go(False)

        def log_message(self, fmt, *a):
            sys.stderr.write("  " + (fmt % a) + "\n")

    srv = http.server.ThreadingHTTPServer(("127.0.0.1", args.port), Handler)
    srv.daemon_threads = True
    print(f"Serving {info.filename} ({human(length)}) from inside the zip.\n")
    print(f"Paste this into ps5upload -> Install Package -> link field:\n\n  {local}\n")
    print("Leave this window open until the install finishes. Ctrl+C to stop.\n", flush=True)
    try:
        srv.serve_forever()
    except KeyboardInterrupt:
        print("\nStopped.")


def cmd_speedtest(args):
    """Measure download speed and FTP-to-PS5 speed separately (nothing saved)."""
    secs = args.seconds
    url, headers = load_request(args.request)

    print(f"1) Download from the link, {args.connections} connection(s), {secs}s...", flush=True)
    raw = RemoteFile(url, headers, connections=args.connections)
    buf = bytearray(CHUNK)
    t_all = time.time()
    # warm-up: wait until data is flowing on all connections before timing
    while raw.tell() < min(raw.size, raw.BLOCK * (2 if raw.connections > 1 else 0) + CHUNK):
        if not raw.readinto(memoryview(buf)):
            break
    got, t0 = 0, time.time()
    while time.time() - t0 < secs and raw.tell() < raw.size:
        n = raw.readinto(memoryview(buf))
        if not n:
            break
        got += n
    if got == 0:  # tiny file: it all arrived during warm-up
        got, t0 = raw.tell(), t_all
    dl = got / max(time.time() - t0, 0.001)
    raw.close()
    print(f"   download: {human(dl)}/s", flush=True)

    print(f"2) FTP upload to {args.ps5}:{args.port}, {secs}s...", flush=True)
    ps5 = PS5Ftp(args.ps5, args.port, args.user, args.password)
    test = "/data/_speedtest.bin"
    zeros = bytes(CHUNK)
    sent, t0 = 0, time.time()
    conn, _ = ps5.open_store(test)
    try:
        while time.time() - t0 < secs:
            conn.sendall(zeros)
            sent += len(zeros)
    finally:
        ps5.finish_store(conn)
    up = sent / max(time.time() - t0, 0.001)
    try:
        ps5.ftp().delete(test)
    except Exception:
        print(f"   (couldn't delete {test}; remove it by hand)")
    ps5.quit()
    print(f"   FTP to PS5: {human(up)}/s\n")

    slow = min(dl, up)
    if slow == up:
        print("The PS5 FTP connection is the limit. Put the PS5 (and ideally the Mac) on "
              "Ethernet; Wi-Fi to the PS5 is the usual cause.")
    else:
        print("The download is the limit. Try --connections 16, or check the link/service.")
    print("If both numbers are well above what the real transfer gets, unpacking is the limit "
          "(depends on how the 7z was compressed).")


def main():
    ap = argparse.ArgumentParser(description=__doc__,
                                 formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)

    p = sub.add_parser("list", help="show what's inside the archive")
    p.add_argument("request", help="file with the 'Copy as cURL' command (- for stdin)")
    p.set_defaults(func=cmd_list)

    p = sub.add_parser("ftp", help="extract straight onto the PS5 over FTP")
    p.add_argument("request", help="file with the 'Copy as cURL' command (- for stdin)")
    p.add_argument("--ps5", required=True, help="PS5 IP address")
    p.add_argument("--port", type=int, default=2121,
                   help="PS5 FTP port (ftpsrv payload: 2121, etaHEN: 1337)")
    p.add_argument("--dest", default="/data/homebrew",
                   help="folder on the PS5 to extract into (default /data/homebrew)")
    p.add_argument("--only", action="append",
                   help="only extract files whose path contains this text "
                        "(e.g. --only .pkg); can repeat")
    p.add_argument("--connections", type=int, default=8,
                   help="parallel download connections (default 8; 1 = single stream). "
                        "Uses about 8 MB of memory each, nothing on disk.")
    p.add_argument("--user", default="anonymous")
    p.add_argument("--password", default="")
    p.set_defaults(func=cmd_ftp)

    p = sub.add_parser("serve", help="serve a .pkg inside an uncompressed .zip "
                                     "as a link for ps5upload")
    p.add_argument("request", help="file with the 'Copy as cURL' command (- for stdin)")
    p.add_argument("--member", help="exact path of the .pkg inside the zip")
    p.add_argument("--port", type=int, default=8765)
    p.set_defaults(func=cmd_serve)

    p = sub.add_parser("speedtest", help="measure download and FTP speed separately")
    p.add_argument("request", help="file with the link or 'Copy as cURL' command")
    p.add_argument("--ps5", required=True, help="PS5 IP address")
    p.add_argument("--port", type=int, default=2121)
    p.add_argument("--connections", type=int, default=8)
    p.add_argument("--seconds", type=int, default=15)
    p.add_argument("--user", default="anonymous")
    p.add_argument("--password", default="")
    p.set_defaults(func=cmd_speedtest)

    args = ap.parse_args()
    try:
        args.func(args)
    except RuntimeError as e:
        sys.exit(f"\nError: {e}")


if __name__ == "__main__":
    main()
