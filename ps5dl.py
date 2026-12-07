#!/usr/bin/env python3
"""
ps5dl.py - a download queue that runs on the PS5 itself, controlled from your Mac.

The PS5 downloads every game straight from the internet, one after another,
even with your Mac closed. This script adds games to the queue, starts the
payload when needed, and shows progress.

Needs on the PS5: the jailbreak (ELF loader on 9021) and ftpsrv (FTP on 2121).
Keep ps5dl.elf next to this script.

Add games (works while another is downloading):
  pbpaste > game1.txt
  python3 ps5dl.py add game1.txt --ps5 192.168.1.50 --out /data/homebrew/game1.7z
  pbpaste > game2.txt
  python3 ps5dl.py add game2.txt --ps5 192.168.1.50 --out /data/homebrew/game2.7z --no-watch

Other commands (all take --ps5 IP):
  watch            progress bar for the queue
  queue            list queued / finished games
  relink FILE      give a game whose link expired a fresh link (--job N to pick one)
  skip             move past the current game (progress kept)
  remove N         take game N out of the queue
  stop             pause everything (progress kept)
  resume           start again after stop / reboot / crash
  clear            forget finished, failed and skipped entries
  clear --all      stop and empty the whole queue
  log              show the PS5-side log
"""

import argparse
import ftplib
import io
import os
import posixpath
import shlex
import socket
import sys
import time

BASE = "/data/ps5dl"
QUEUE = BASE + "/queue"
HERE = os.path.dirname(os.path.abspath(__file__))
EXTS = (".job", ".done", ".failed", ".skipped", ".expired")
LABEL = {".job": "queued", ".done": "done", ".failed": "FAILED", ".skipped": "skipped",
         ".expired": "LINK EXPIRED - needs relink"}


# ---------------------------------------------------------------- helpers --

def read_link(path):
    text = open(path).read().strip()
    if text.startswith("curl "):
        for tok in shlex.split(text.replace("\\\n", " ")):
            if tok.startswith(("http://", "https://")):
                return tok
    if text.startswith(("http://", "https://")) and not any(c.isspace() for c in text):
        return text
    sys.exit(f"No link found in {path}. Copy the direct link and run: pbpaste > {path}")


def human(n):
    n = float(n)
    for unit in ("B", "KB", "MB", "GB", "TB"):
        if n < 1024 or unit == "TB":
            return f"{n:.1f} {unit}" if unit != "B" else f"{n:.0f} B"
        n /= 1024


def fmt_eta(sec):
    sec = int(sec)
    h, m = sec // 3600, (sec % 3600) // 60
    return f"{h}h{m:02d}m" if h else f"{m}m{sec % 60:02d}s"


def parse_kv(raw):
    d = {}
    for line in raw.decode(errors="replace").splitlines():
        k, _, v = line.partition("=")
        if k:
            d[k] = v
    return d


def job_text(link, out, conns, insecure):
    lines = [f"url={link}", f"out={out}", f"connections={conns}"]
    if insecure:
        lines.append("insecure=1")
    return ("\n".join(lines) + "\n").encode()


# -------------------------------------------------------------------- FTP --

class PS5:
    def __init__(self, host, port):
        self.host, self.port, self.ftp = host, port, None

    def _conn(self):
        if self.ftp is None:
            f = ftplib.FTP()
            f.connect(self.host, self.port, timeout=15)
            f.login("anonymous", "")
            f.voidcmd("TYPE I")
            self.ftp = f
        return self.ftp

    def _retry(self, fn):
        for attempt in range(3):
            try:
                return fn(self._conn())
            except (OSError, EOFError, ftplib.error_temp, ftplib.error_reply):
                self.ftp = None
                if attempt == 2:
                    raise
                time.sleep(1)

    def put(self, path, data):
        self._retry(lambda f: f.storbinary("STOR " + path, io.BytesIO(data)))

    def put_atomic(self, path, data):
        tmp = path + ".tmp"
        self.put(tmp, data)
        self.rename(tmp, path)

    def get(self, path):
        def go(f):
            buf = io.BytesIO()
            f.retrbinary("RETR " + path, buf.write)
            return buf.getvalue()
        try:
            return self._retry(go)
        except ftplib.error_perm:
            return None

    def delete(self, path):
        try:
            self._retry(lambda f: f.delete(path))
        except ftplib.error_perm:
            pass

    def rename(self, a, b):
        self._retry(lambda f: f.rename(a, b))

    def listdir(self, path):
        """File names in a folder. ftpsrv has no NLST and its MLSD lists the
        current folder (ignoring the argument), so change into it first."""
        def via_mlsd(f):
            f.cwd(path)
            try:
                return [name for name, facts in f.mlsd() if name not in (".", "..")]
            finally:
                f.cwd("/")

        def via_list(f):
            lines = []
            f.retrlines("LIST " + path, lines.append)
            return [l.split(None, 8)[-1] for l in lines if l.strip()]

        def via_nlst(f):
            return [posixpath.basename(n.rstrip("/")) for n in f.nlst(path)]

        for how in (via_mlsd, via_list, via_nlst):
            try:
                return self._retry(how)
            except ftplib.error_perm:
                continue
        return []

    def mkdirs(self, path):
        cur = ""
        for p in [x for x in path.split("/") if x]:
            cur += "/" + p
            try:
                self._retry(lambda f: f.mkd(cur))
            except ftplib.error_perm:
                pass


def connect_ps5(args):
    ps5 = PS5(args.ps5, args.ftp_port)
    try:
        ps5._conn()
    except Exception as e:
        sys.exit(f"Can't reach FTP on {args.ps5}:{args.ftp_port} ({e}). Is ftpsrv loaded?")
    return ps5


# ------------------------------------------------------------------ queue --

def queue_entries(ps5):
    """[(num, ext, filename)] sorted by number."""
    out = []
    for name in ps5.listdir(QUEUE):
        for ext in EXTS:
            if name.endswith(ext) and name[: -len(ext)].isdigit():
                out.append((int(name[: -len(ext)]), ext, name))
    return sorted(out)


def next_number(ps5):
    nums = [n for n, _, _ in queue_entries(ps5)]
    return (max(nums) + 1) if nums else 1


def job_info(ps5, name):
    raw = ps5.get(f"{QUEUE}/{name}")
    return parse_kv(raw) if raw else {}


def status(ps5):
    raw = ps5.get(f"{BASE}/status.txt")
    return parse_kv(raw) if raw else {}


def is_running(ps5, wait=3.0):
    a = status(ps5).get("beat")
    if a is None:
        return False
    time.sleep(wait)
    b = status(ps5).get("beat")
    return b is not None and b != a


def send_payload(args):
    elf = args.elf or os.path.join(HERE, "ps5dl.elf")
    if not os.path.exists(elf):
        sys.exit(f"Can't find {elf}. Keep ps5dl.elf next to this script or pass --elf.")
    data = open(elf, "rb").read()
    try:
        with socket.create_connection((args.ps5, args.loader_port), timeout=15) as s:
            s.sendall(data)
    except Exception as e:
        sys.exit(f"Couldn't send the payload to {args.ps5}:{args.loader_port} ({e}). "
                 f"Is the ELF loader running (rerun the jailbreak)?")


def ensure_running(ps5, args, quiet=False):
    if is_running(ps5):
        # payload 2.1+ stays loaded while paused, until the stop file goes
        paused = status(ps5).get("state") == "stopped"
        ps5.delete(f"{BASE}/stop")
        for _ in range(10):
            if not paused or status(ps5).get("state") != "stopped":
                break
            time.sleep(0.5)
        return False
    ps5.delete(f"{BASE}/stop")
    ps5.delete(f"{BASE}/skip")
    old = status(ps5).get("beat")
    send_payload(args)
    for _ in range(30):
        time.sleep(1)
        b = status(ps5).get("beat")
        if b is not None and b != old:
            if not quiet:
                print("  Started the downloader on the PS5.")
            return True
    print("  Sent the payload, but the PS5 hasn't reported back yet. Check with: log")
    return True


# ------------------------------------------------------------------ watch --

def watch(ps5, args, follow_job=None, request=None):
    """Progress for the whole queue. If follow_job + request are given, a
    changed request file is sent as a fresh link for that job."""
    width = 28
    req_mtime = os.path.getmtime(request) if request and os.path.exists(request) else 0
    shown_job, last_state, expired_help_for = None, None, None
    last_beat, last_beat_change = None, time.time()
    while True:
        st = status(ps5)
        if not st:
            time.sleep(1)
            continue
        beat = st.get("beat")
        if beat != last_beat:
            last_beat, last_beat_change = beat, time.time()
        elif time.time() - last_beat_change > 20:
            print("\n\n  The PS5 stopped reporting (payload not running, or the PS5 restarted).\n"
                  f"  After reloading the jailbreak + ftpsrv, run: python3 ps5dl.py resume "
                  f"--ps5 {args.ps5}")
            return 1

        state, job, name = st.get("state", "?"), st.get("job", ""), st.get("name", "")

        # forward a fresh link for the followed job
        if follow_job is not None and request and os.path.exists(request):
            m = os.path.getmtime(request)
            if m != req_mtime:
                req_mtime = m
                try:
                    relink_job(ps5, follow_job, read_link(request))
                    print(f"\n  Sent the new link for job {follow_job:04d} to the PS5.", flush=True)
                except SystemExit as e:
                    print(f"\n  {e}", flush=True)

        if job and job != shown_job:
            if shown_job:
                prev = [e for n, e, _ in queue_entries(ps5) if n == int(shown_job)]
                result = LABEL.get(prev[0], prev[0]) if prev else "finished"
                print(f"\n  Job {shown_job}: {result}", flush=True)
            pending = int(st.get("pending", 0) or 0)
            more = f"  ({pending} more queued)" if pending else ""
            print(f"\n  Now downloading job {job}: {name}{more}", flush=True)
            shown_job = job

        if state in ("downloading", "stopping", "expired"):
            done, total = int(st.get("done", 0) or 0), int(st.get("total", 0) or 0)
            speed = float(st.get("speed", 0) or 0)
            pending = int(st.get("pending", 0) or 0)
            if total:
                frac = min(done / total, 1.0)
                filled = int(frac * width)
                bar = "#" * filled + "-" * (width - filled)
                eta = fmt_eta((total - done) / speed) if speed > 0 else "--"
                tag = "  PAUSED: link expired" if state == "expired" else (
                    f"  +{pending} queued" if pending else "")
                print(f"\r  [{bar}] {frac * 100:5.1f}%  {human(done)} / {human(total)}  "
                      f"{human(speed)}/s  ETA {eta}{tag}    ", end="", flush=True)
            if state == "expired" and expired_help_for != job:
                expired_help_for = job
                auto = follow_job is not None and request and int(job) == follow_job
                print(f"\n\n  The link for {name} expired - progress is kept. Get a fresh link for "
                      f"the SAME file and copy it, then in another tab:\n")
                if auto:
                    print(f"      pbpaste > {request}        (sent to the PS5 automatically)\n")
                else:
                    print(f"      pbpaste > fresh.txt\n      python3 ps5dl.py relink fresh.txt "
                          f"--ps5 {args.ps5}\n")
                print("  (If other games are queued, the PS5 starts the next one meanwhile.)\n",
                      flush=True)
        elif state != last_state:
            if state == "starting" and st.get("msg"):
                pass
            elif state == "idle":
                if shown_job:
                    prev = [e for n, e, _ in queue_entries(ps5) if n == int(shown_job)]
                    result = LABEL.get(prev[0], prev[0]) if prev else "finished"
                    print(f"\n  Job {shown_job}: {result}", flush=True)
                    shown_job = None
                extra = f" Note: {st['msg']}" if st.get("msg") else ""
                print(f"\n  Queue empty - the PS5 waits for more games.{extra}", flush=True)
            elif state in ("finished", "stopped"):
                if shown_job:
                    prev = [e for n, e, _ in queue_entries(ps5) if n == int(shown_job)]
                    if prev:
                        print(f"\n  Job {shown_job}: {LABEL.get(prev[0], prev[0])}")
                print(f"\n  PS5: {st.get('msg', state)}")
                print_queue(ps5, None)
                return 0
        last_state = state
        time.sleep(1)


# --------------------------------------------------------------- commands --

def relink_job(ps5, num, link):
    entries = {n: (e, f) for n, e, f in queue_entries(ps5)}
    if num not in entries:
        sys.exit(f"There's no job {num} in the queue.")
    ext, fname = entries[num]
    if ext == ".done":
        sys.exit(f"Job {num:04d} is already done.")
    info = job_info(ps5, fname)
    data = job_text(link, info.get("out", ""), info.get("connections", "8"),
                    info.get("insecure") == "1")
    ps5.put_atomic(f"{QUEUE}/{num:04d}.job", data)
    if ext != ".job":
        ps5.delete(f"{QUEUE}/{fname}")


def print_queue(ps5, st):
    st = st if st is not None else status(ps5)
    entries = queue_entries(ps5)
    if not entries:
        print("  The queue is empty.")
        return
    cur = st.get("job") if st.get("state") in ("downloading", "expired", "starting",
                                                "stopping") else None
    print()
    for num, ext, fname in entries:
        info = job_info(ps5, fname)
        name = posixpath.basename(info.get("out", "?"))
        label = LABEL.get(ext, ext)
        if cur and int(cur) == num and ext == ".job":
            done, total = int(st.get("done", 0) or 0), int(st.get("total", 0) or 0)
            label = ("PAUSED: link expired" if st.get("state") == "expired" else
                     f"downloading {done * 100 // total if total else 0}%")
        err = f"  ({info['error']})" if info.get("error") else ""
        print(f"  {num:04d}  {label:<28} {name}{err}")
    print()


def cmd_add(args):
    link = read_link(args.request)
    ps5 = connect_ps5(args)
    ps5.mkdirs(QUEUE)
    for n, ext, fname in queue_entries(ps5):
        if ext in (".job", ".expired") and job_info(ps5, fname).get("out") == args.out:
            sys.exit(f"Job {n:04d} already saves to {args.out}. Use a different --out, or "
                     f"`relink` to give job {n:04d} a new link.")
    num = next_number(ps5)
    ps5.put_atomic(f"{QUEUE}/{num:04d}.job",
                   job_text(link, args.out, args.connections, args.insecure))
    print(f"  Added job {num:04d}: {posixpath.basename(args.out)}")
    started = ensure_running(ps5, args)
    if not started:
        st = status(ps5)
        if st.get("job") and int(st["job"]) != num:
            print(f"  It starts after the current download ({st.get('name')}).")
    if args.no_watch:
        return 0
    print("  Closing this window won't stop the PS5 (reattach with: watch).\n", flush=True)
    try:
        return watch(ps5, args, follow_job=num, request=args.request)
    except KeyboardInterrupt:
        print("\n\n  Stopped watching. The PS5 keeps going.")
        return 0


def cmd_watch(args):
    ps5 = connect_ps5(args)
    if not is_running(ps5):
        print(f"  The downloader isn't running on the PS5. Start it with: python3 ps5dl.py "
              f"resume --ps5 {args.ps5}")
        print_queue(ps5, None)
        return 1
    try:
        return watch(ps5, args)
    except KeyboardInterrupt:
        print("\n\n  Stopped watching. The PS5 keeps going.")
        return 0


def cmd_queue(args):
    ps5 = connect_ps5(args)
    st = status(ps5)
    running = is_running(ps5, wait=2.0)
    state = "paused" if running and st.get("state") == "stopped" else \
        "running" if running else "not running"
    print(f"  Downloader on the PS5: {state}")
    print_queue(ps5, st if running else {})


def cmd_relink(args):
    link = read_link(args.request)
    ps5 = connect_ps5(args)
    entries = queue_entries(ps5)
    num = args.job
    if num is None:
        st = status(ps5)
        if st.get("state") == "expired" and st.get("job"):
            num = int(st["job"])
        else:
            exp = [n for n, e, _ in entries if e == ".expired"]
            if not exp:
                sys.exit("No game is waiting for a fresh link. Use --job N to pick one.")
            num = exp[0]
    relink_job(ps5, num, link)
    print(f"  Gave job {num:04d} the new link.")
    ensure_running(ps5, args)


def cmd_skip(args):
    ps5 = connect_ps5(args)
    ps5.put(f"{BASE}/skip", b"skip\n")
    print("  Asked the PS5 to skip the current game (progress kept). Re-add it later with relink.")


def cmd_remove(args):
    ps5 = connect_ps5(args)
    st = status(ps5)
    for n, ext, fname in queue_entries(ps5):
        if n == args.job:
            if ext == ".job" and st.get("job") and int(st["job"]) == n and is_running(ps5):
                sys.exit("That game is downloading right now. Use `skip` first, then remove it.")
            ps5.delete(f"{QUEUE}/{fname}")
            print(f"  Removed job {n:04d}. (A partly downloaded file stays on the PS5.)")
            return 0
    sys.exit(f"There's no job {args.job} in the queue.")


def cmd_stop(args):
    ps5 = connect_ps5(args)
    ps5.put(f"{BASE}/stop", b"stop\n")
    print("  Asked the PS5 to stop. Progress is kept; continue later with: resume")


def cmd_resume(args):
    ps5 = connect_ps5(args)
    if ensure_running(ps5, args) is False:
        print("  The downloader is running.")
    if args.no_watch:
        return 0
    try:
        return watch(ps5, args)
    except KeyboardInterrupt:
        print("\n\n  Stopped watching. The PS5 keeps going.")
        return 0


def cmd_clear(args):
    ps5 = connect_ps5(args)
    def working():  # payload 2.1+ stays loaded while paused ("stopped")
        return is_running(ps5, wait=2.0) and status(ps5).get("state") != "stopped"

    if args.all and working():
        ps5.put(f"{BASE}/stop", b"stop\n")
        print("  Stopping the current download first...", flush=True)
        for _ in range(30):
            if not working():
                break
        else:
            sys.exit("  The PS5 didn't stop in time; try again in a moment.")
    n = 0
    for _, ext, fname in queue_entries(ps5):
        if args.all or ext in (".done", ".failed", ".skipped"):
            ps5.delete(f"{QUEUE}/{fname}")
            n += 1
    if args.all:
        ps5.delete(f"{BASE}/stop")
        print(f"  Emptied the queue ({n} entr{'y' if n == 1 else 'ies'} removed).")
        print("  Partly downloaded files stay on the PS5. Re-adding a game with the same --out "
              "resumes it.")
    else:
        print(f"  Cleared {n} finished entr{'y' if n == 1 else 'ies'}.")


def cmd_log(args):
    ps5 = connect_ps5(args)
    raw = ps5.get(f"{BASE}/log.txt")
    print(raw.decode(errors="replace") if raw else "  No log on the PS5 yet.")


def main():
    ap = argparse.ArgumentParser(description=__doc__,
                                 formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)

    def common(p, loader=False):
        p.add_argument("--ps5", required=True, help="PS5 IP address")
        p.add_argument("--ftp-port", type=int, default=2121, help="ftpsrv port (default 2121)")
        if loader:
            p.add_argument("--loader-port", type=int, default=9021,
                           help="ELF loader port (default 9021)")
            p.add_argument("--elf", help="path to ps5dl.elf (default: next to this script)")

    for name in ("add", "start"):
        p = sub.add_parser(name, help="add a game to the queue (starts the downloader if needed)")
        p.add_argument("request", help="file with the direct link (pbpaste > request.txt)")
        common(p, loader=True)
        p.add_argument("--out", required=True, help="where to save on the PS5")
        p.add_argument("--connections", type=int, default=8, help="1-16, default 8")
        p.add_argument("--insecure", action="store_true", help="skip certificate checks")
        p.add_argument("--no-watch", action="store_true", help="don't show the progress bar")
        p.set_defaults(func=cmd_add)

    p = sub.add_parser("watch", help="progress bar for the queue")
    common(p)
    p.set_defaults(func=cmd_watch)

    p = sub.add_parser("queue", help="list the queue")
    common(p)
    p.set_defaults(func=cmd_queue)

    p = sub.add_parser("relink", help="give a game a fresh link")
    p.add_argument("request", help="file with the fresh link")
    common(p, loader=True)
    p.add_argument("--job", type=int, help="job number (default: the one waiting)")
    p.set_defaults(func=cmd_relink)

    p = sub.add_parser("skip", help="move past the current game")
    common(p)
    p.set_defaults(func=cmd_skip)

    p = sub.add_parser("remove", help="take a game out of the queue")
    p.add_argument("job", type=int)
    common(p)
    p.set_defaults(func=cmd_remove)

    p = sub.add_parser("stop", help="pause everything")
    common(p)
    p.set_defaults(func=cmd_stop)

    p = sub.add_parser("resume", help="start the downloader again")
    common(p, loader=True)
    p.add_argument("--no-watch", action="store_true")
    p.set_defaults(func=cmd_resume)

    p = sub.add_parser("clear", help="forget finished entries (--all: empty the whole queue)")
    common(p)
    p.add_argument("--all", action="store_true",
                   help="stop the downloader and remove every entry, queued ones too")
    p.set_defaults(func=cmd_clear)

    p = sub.add_parser("log", help="show the PS5-side log")
    common(p)
    p.set_defaults(func=cmd_log)

    args = ap.parse_args()
    sys.exit(args.func(args) or 0)


if __name__ == "__main__":
    main()
