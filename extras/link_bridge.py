#!/usr/bin/env python3
"""
link_bridge.py - replay a browser download request so ps5upload can stream it.

Use it for files you can already download in your own browser (e.g. your own
upload on a file host). It sends the exact request your browser sent - same
URL, cookies and user agent - and serves it on http://127.0.0.1, so you can
paste that local link into ps5upload's "Install Package" link field.
Nothing is written to disk; bytes stream straight through.

Plain direct link (TorBox, CDN, etc.): copy the link, then run
`pbpaste > request.txt` - no cURL needed, tokens are kept exactly.

How to get the request from your browser (Chrome / Edge / Brave on Mac):
  1. Open the download page, press Cmd+Option+I, go to the Network tab.
  2. Click the site's Download button.
  3. In the Network list, right-click the request for the file itself
     (the big one, usually type "document" or "other")
     -> Copy -> Copy as cURL.  Then cancel the download in the browser.
  4. In Terminal:   pbpaste > request.txt
                    python3 link_bridge.py request.txt
  5. Paste the printed http://127.0.0.1:... link into ps5upload.

Safari: Develop menu -> Show Web Inspector -> Network, right-click the
request -> Copy as cURL (enable the Develop menu in Safari settings first).

Keep this script running until the install finishes. Press Ctrl+C to stop.
"""

import argparse
import http.server
import shlex
import sys
import urllib.error
import urllib.parse
import urllib.request

# Request headers we never forward (the bridge sets these itself, or they
# would make the upstream answer in a way ps5upload can't use).
DROP_REQ = {
    "host", "connection", "range", "accept-encoding", "content-length",
    "if-range", "if-none-match", "if-modified-since", "upgrade-insecure-requests",
    "proxy-connection", "te", "priority",
}
# Response headers we pass back to ps5upload.
PASS_RESP = {
    "content-length", "content-range", "accept-ranges", "content-type",
    "content-disposition", "etag", "last-modified",
}
CHUNK = 1024 * 1024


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
    clean = {k: v for k, v in headers.items() if k.lower() not in DROP_REQ}
    return safe_url(url), clean


def make_handler(upstream_url, upstream_headers):
    class Handler(http.server.BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def _forward(self, method):
            hdrs = dict(upstream_headers)
            hdrs["Accept-Encoding"] = "identity"
            rng = self.headers.get("Range")
            if rng:
                hdrs["Range"] = rng
            req = urllib.request.Request(upstream_url, headers=hdrs, method=method)
            try:
                resp = urllib.request.urlopen(req, timeout=60)
            except urllib.error.HTTPError as e:
                resp = e
            except Exception as e:  # network error
                self.send_error(502, f"Upstream error: {e}")
                return

            status = resp.status if hasattr(resp, "status") else resp.code
            ctype = (resp.headers.get("Content-Type") or "").lower()
            if status < 400 and ctype.startswith("text/html"):
                # The host returned a web page, not the file: session expired
                # or the copied request wasn't the actual download.
                self.send_error(502, "Upstream returned a web page, not the file. "
                                     "Copy the request again from your browser.")
                resp.close()
                return

            self.send_response(status)
            for k, v in resp.headers.items():
                if k.lower() in PASS_RESP:
                    self.send_header(k, v)
            if "content-length" not in {k.lower() for k in resp.headers.keys()}:
                self.send_header("Connection", "close")
                self.close_connection = True
            self.end_headers()

            if method == "HEAD":
                resp.close()
                return
            try:
                while True:
                    buf = resp.read(CHUNK)
                    if not buf:
                        break
                    self.wfile.write(buf)
            except (BrokenPipeError, ConnectionResetError):
                pass  # ps5upload closed this connection (normal for retries)
            finally:
                resp.close()

        def do_HEAD(self):
            self._forward("HEAD")

        def do_GET(self):
            self._forward("GET")

        def log_message(self, fmt, *args):
            sys.stderr.write("  " + (fmt % args) + "\n")

    return Handler


def main():
    ap = argparse.ArgumentParser(description=__doc__,
                                 formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("curl_file", help="text file containing the 'Copy as cURL' command "
                                      "(use - to read from stdin)")
    ap.add_argument("--port", type=int, default=8765)
    args = ap.parse_args()

    text = sys.stdin.read() if args.curl_file == "-" else open(args.curl_file).read()
    url, headers = parse_curl(text)

    name = urllib.parse.unquote(urllib.parse.urlparse(url).path.rsplit("/", 1)[-1]) or "file.pkg"
    local = f"http://127.0.0.1:{args.port}/{urllib.parse.quote(name)}"

    server = http.server.ThreadingHTTPServer(("127.0.0.1", args.port),
                                             make_handler(url, headers))
    server.daemon_threads = True
    print(f"Upstream : {urllib.parse.urlparse(url).netloc}")
    print(f"Headers  : {', '.join(headers) or '(none)'}")
    print(f"\nPaste this into ps5upload -> Install Package -> link field:\n\n  {local}\n")
    print("Leave this window open until the install finishes. Ctrl+C to stop.\n", flush=True)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        print("\nStopped.")


if __name__ == "__main__":
    main()
