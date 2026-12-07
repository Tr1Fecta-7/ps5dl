//! Talks to the ps5dl payload on a jailbroken PS5, the same way `ps5dl.py`
//! does: job files, the status file and control files over FTP (ftpsrv), and
//! the payload itself over the ELF loader port.
//!
//! Everything here blocks; call it from a background thread.

pub mod ftp;
pub mod link;

use std::fmt;
use std::io::Write;
use std::net::TcpStream;
use std::thread::sleep;
use std::time::{Duration, Instant};

use ftp::{Ftp, FtpError};

pub use link::{parse_link, suggest_out_path};

pub const BASE: &str = "/data/ps5dl";
pub const QUEUE: &str = "/data/ps5dl/queue";
pub const DEFAULT_FTP_PORT: u16 = 2121;
pub const DEFAULT_LOADER_PORT: u16 = 9021;
pub const DEFAULT_CONNECTIONS: u8 = 8;
pub const DEFAULT_DOWNLOAD_DIR: &str = "/data/homebrew";

/// How long a heartbeat may stay unchanged before we call the downloader gone.
pub const BEAT_TIMEOUT: Duration = Duration::from_secs(6);

#[derive(Debug)]
pub enum Error {
    /// Couldn't reach ftpsrv at all.
    Connect {
        host: String,
        port: u16,
        source: FtpError,
    },
    Ftp(FtpError),
    /// Couldn't hand the payload to the ELF loader.
    Payload {
        host: String,
        port: u16,
        source: std::io::Error,
    },
    /// Something the user can fix (shown as-is).
    User(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Connect { host, port, source } => write!(
                f,
                "Can't reach FTP on {host}:{port} ({source}). Is the PS5 on, and is ftpsrv loaded?"
            ),
            Error::Ftp(e) => write!(f, "FTP error: {e}"),
            Error::Payload { host, port, source } => write!(
                f,
                "Couldn't send the payload to {host}:{port} ({source}). Is the ELF loader \
                 running? Rerun the jailbreak."
            ),
            Error::User(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for Error {}

impl From<FtpError> for Error {
    fn from(e: FtpError) -> Self {
        Error::Ftp(e)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

// ------------------------------------------------------------------ data --

/// Where a queue entry stands, from its file extension.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum JobState {
    Queued,
    Done,
    Failed,
    Skipped,
    Expired,
}

impl JobState {
    pub const ALL: [JobState; 5] = [
        JobState::Queued,
        JobState::Done,
        JobState::Failed,
        JobState::Skipped,
        JobState::Expired,
    ];

    pub fn ext(self) -> &'static str {
        match self {
            JobState::Queued => ".job",
            JobState::Done => ".done",
            JobState::Failed => ".failed",
            JobState::Skipped => ".skipped",
            JobState::Expired => ".expired",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            JobState::Queued => "Queued",
            JobState::Done => "Done",
            JobState::Failed => "Failed",
            JobState::Skipped => "Skipped",
            JobState::Expired => "Link expired",
        }
    }

    /// Can it be given a fresh link?
    pub fn relinkable(self) -> bool {
        !matches!(self, JobState::Done)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Job {
    pub num: u32,
    pub state: JobState,
    pub file: String,
    pub url: String,
    pub out: String,
    pub connections: u8,
    pub insecure: bool,
    pub error: Option<String>,
}

impl Job {
    pub fn name(&self) -> &str {
        let n = self.out.rsplit('/').next().unwrap_or("");
        if n.is_empty() {
            "?"
        } else {
            n
        }
    }
}

/// The payload's `/data/ps5dl/status.txt`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Status {
    pub state: String,
    pub job: Option<u32>,
    pub name: String,
    pub done: u64,
    pub total: u64,
    pub speed: f64,
    pub connections: u32,
    pub out: String,
    pub pending: u32,
    pub beat: Option<u64>,
    pub msg: String,
    pub version: String,
}

impl Status {
    pub fn parse(raw: &[u8]) -> Self {
        let kv = parse_kv(raw);
        let get = |k: &str| kv.iter().find(|(key, _)| key == k).map(|(_, v)| v.as_str());
        let num = |k: &str| get(k).and_then(|v| v.trim().parse::<u64>().ok());
        Status {
            state: get("state").unwrap_or("").to_string(),
            job: num("job").map(|n| n as u32),
            name: get("name").unwrap_or("").to_string(),
            done: num("done").unwrap_or(0),
            total: num("total").unwrap_or(0),
            speed: get("speed")
                .and_then(|v| v.trim().parse().ok())
                .unwrap_or(0.0),
            connections: num("connections").unwrap_or(0) as u32,
            out: get("out").unwrap_or("").to_string(),
            pending: num("pending").unwrap_or(0) as u32,
            beat: num("beat"),
            msg: get("msg").unwrap_or("").to_string(),
            version: get("version").unwrap_or("").to_string(),
        }
    }

    /// Is a job actively being worked on (downloading, starting, paused on an expired link)?
    pub fn is_busy(&self) -> bool {
        matches!(
            self.state.as_str(),
            "downloading" | "expired" | "starting" | "stopping"
        )
    }

    pub fn fraction(&self) -> f64 {
        if self.total == 0 {
            0.0
        } else {
            (self.done as f64 / self.total as f64).min(1.0)
        }
    }

    pub fn eta(&self) -> Option<Duration> {
        (self.speed > 0.0 && self.total > self.done)
            .then(|| Duration::from_secs_f64((self.total - self.done) as f64 / self.speed))
    }
}

/// Everything the app shows, fetched in one go.
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub status: Option<Status>,
    pub jobs: Vec<Job>,
    pub fetched_at: Option<Instant>,
}

pub fn parse_kv(raw: &[u8]) -> Vec<(String, String)> {
    String::from_utf8_lossy(raw)
        .lines()
        .filter_map(|l| {
            let (k, v) = l.split_once('=').unwrap_or((l, ""));
            (!k.is_empty()).then(|| (k.to_string(), v.trim_end_matches('\r').to_string()))
        })
        .collect()
}

pub fn job_text(url: &str, out: &str, connections: u8, insecure: bool) -> Vec<u8> {
    let mut s = format!("url={url}\nout={out}\nconnections={connections}\n");
    if insecure {
        s.push_str("insecure=1\n");
    }
    s.into_bytes()
}

/// "1.5 GB", like the CLI.
pub fn human_bytes(n: f64) -> String {
    let mut n = n;
    for unit in ["B", "KB", "MB", "GB"] {
        if n < 1024.0 {
            return if unit == "B" {
                format!("{n:.0} B")
            } else {
                format!("{n:.1} {unit}")
            };
        }
        n /= 1024.0;
    }
    format!("{n:.1} TB")
}

/// "1h05m" or "4m09s".
pub fn human_eta(d: Duration) -> String {
    let s = d.as_secs();
    let (h, m) = (s / 3600, (s % 3600) / 60);
    if h > 0 {
        format!("{h}h{m:02}m")
    } else {
        format!("{m}m{:02}s", s % 60)
    }
}

fn check_out_path(out: &str) -> Result<()> {
    if !out.starts_with('/') {
        return Err(Error::User(format!(
            "The save path must be a full path on the PS5, like {DEFAULT_DOWNLOAD_DIR}/game.7z"
        )));
    }
    if out.ends_with('/') || out.contains('\n') || out.contains('\r') {
        return Err(Error::User(
            "The save path must end with a file name.".into(),
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------- client --

/// Connection settings for one console.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub host: String,
    pub ftp_port: u16,
    pub loader_port: u16,
}

impl Target {
    pub fn new(host: impl Into<String>) -> Self {
        Target {
            host: host.into().trim().to_string(),
            ftp_port: DEFAULT_FTP_PORT,
            loader_port: DEFAULT_LOADER_PORT,
        }
    }
}

/// A connection to one PS5. Reconnects by itself when ftpsrv drops it.
pub struct Ps5 {
    pub target: Target,
    ftp: Option<Ftp>,
    timeout: Duration,
}

impl Ps5 {
    /// Connects right away, so a wrong IP fails here with a clear message.
    pub fn connect(target: Target) -> Result<Self> {
        let mut ps5 = Ps5 {
            target,
            ftp: None,
            timeout: Duration::from_secs(10),
        };
        if let Err(e) = ps5.conn() {
            return Err(ps5.connect_error(e));
        }
        Ok(ps5)
    }

    fn connect_error(&self, e: FtpError) -> Error {
        Error::Connect {
            host: self.target.host.clone(),
            port: self.target.ftp_port,
            source: e,
        }
    }

    fn conn(&mut self) -> std::result::Result<&mut Ftp, FtpError> {
        if self.ftp.is_none() {
            self.ftp = Some(Ftp::connect(
                &self.target.host,
                self.target.ftp_port,
                self.timeout,
            )?);
        }
        Ok(self.ftp.as_mut().unwrap())
    }

    /// Runs `f`, reconnecting and retrying on network or 4xx errors (3 tries).
    fn retry<T>(&mut self, mut f: impl FnMut(&mut Ftp) -> ftp::FtpResult<T>) -> Result<T> {
        let mut attempt = 0;
        loop {
            let r = self.conn().and_then(&mut f);
            match r {
                Ok(v) => return Ok(v),
                Err(e) if !e.is_transient() => {
                    if !e.is_permanent() {
                        // An odd reply: the connection's state is unknown.
                        self.ftp = None;
                    }
                    return Err(Error::Ftp(e));
                }
                Err(e) => {
                    self.ftp = None;
                    attempt += 1;
                    if attempt == 3 {
                        return Err(Error::Ftp(e));
                    }
                    sleep(Duration::from_secs(1));
                }
            }
        }
    }

    /// Like `retry`, but a 5xx ("no such file") becomes `None`.
    fn retry_opt<T>(&mut self, f: impl FnMut(&mut Ftp) -> ftp::FtpResult<T>) -> Result<Option<T>> {
        match self.retry(f) {
            Ok(v) => Ok(Some(v)),
            Err(Error::Ftp(e)) if e.is_permanent() => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub fn get(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
        self.retry_opt(|f| f.retr(path))
    }

    pub fn put(&mut self, path: &str, data: &[u8]) -> Result<()> {
        self.retry(|f| f.stor(path, data))
    }

    /// Write to `path.tmp`, then rename, so the payload never sees half a file.
    pub fn put_atomic(&mut self, path: &str, data: &[u8]) -> Result<()> {
        let tmp = format!("{path}.tmp");
        self.put(&tmp, data)?;
        self.retry(|f| f.rename(&tmp, path))
    }

    pub fn delete(&mut self, path: &str) -> Result<()> {
        self.retry_opt(|f| f.dele(path)).map(|_| ())
    }

    pub fn list_dir(&mut self, path: &str) -> Result<Vec<String>> {
        self.retry(|f| f.list_dir(path))
    }

    pub fn mkdirs(&mut self, path: &str) -> Result<()> {
        let mut cur = String::new();
        for part in path.split('/').filter(|p| !p.is_empty()) {
            cur.push('/');
            cur.push_str(part);
            let c = cur.clone();
            self.retry_opt(|f| f.mkd(&c))?; // "already exists" is a 5xx: fine
        }
        Ok(())
    }

    // ------------------------------------------------------------ queue --

    /// (number, state, file name), sorted by number.
    pub fn queue_files(&mut self) -> Result<Vec<(u32, JobState, String)>> {
        let mut out: Vec<_> = self
            .list_dir(QUEUE)?
            .into_iter()
            .filter_map(|name| {
                JobState::ALL.iter().find_map(|&st| {
                    let stem = name.strip_suffix(st.ext())?;
                    (!stem.is_empty() && stem.bytes().all(|b| b.is_ascii_digit()))
                        .then(|| Some((stem.parse().ok()?, st, name.clone())))
                        .flatten()
                })
            })
            .collect();
        out.sort();
        Ok(out)
    }

    fn read_job(&mut self, num: u32, state: JobState, file: String) -> Result<Job> {
        let raw = self.get(&format!("{QUEUE}/{file}"))?.unwrap_or_default();
        let kv = parse_kv(&raw);
        let get = |k: &str| kv.iter().find(|(key, _)| key == k).map(|(_, v)| v.clone());
        Ok(Job {
            num,
            state,
            file,
            url: get("url").unwrap_or_default(),
            out: get("out").unwrap_or_default(),
            connections: get("connections")
                .and_then(|c| c.trim().parse().ok())
                .unwrap_or(DEFAULT_CONNECTIONS),
            insecure: get("insecure").as_deref() == Some("1"),
            error: get("error").filter(|e| !e.is_empty()),
        })
    }

    /// Every queue entry with its details.
    pub fn jobs(&mut self) -> Result<Vec<Job>> {
        let files = self.queue_files()?;
        files
            .into_iter()
            .map(|(n, st, f)| self.read_job(n, st, f))
            .collect()
    }

    pub fn status(&mut self) -> Result<Option<Status>> {
        Ok(self
            .get(&format!("{BASE}/status.txt"))?
            .map(|raw| Status::parse(&raw)))
    }

    pub fn snapshot(&mut self) -> Result<Snapshot> {
        let status = self.status()?;
        let jobs = self.jobs()?;
        Ok(Snapshot {
            status,
            jobs,
            fetched_at: Some(Instant::now()),
        })
    }

    pub fn log(&mut self) -> Result<String> {
        Ok(self
            .get(&format!("{BASE}/log.txt"))?
            .map(|raw| String::from_utf8_lossy(&raw).into_owned())
            .unwrap_or_default())
    }

    /// Is the payload alive? Watches the heartbeat for `wait`.
    pub fn is_running(&mut self, wait: Duration) -> Result<bool> {
        let Some(a) = self.status()?.and_then(|s| s.beat) else {
            return Ok(false);
        };
        sleep(wait);
        Ok(self.status()?.and_then(|s| s.beat).is_some_and(|b| b != a))
    }

    /// Adds a download; returns its job number. Doesn't start the payload.
    pub fn add(&mut self, url: &str, out: &str, connections: u8, insecure: bool) -> Result<u32> {
        check_out_path(out)?;
        let connections = connections.clamp(1, 16);
        self.mkdirs(QUEUE)?;
        let jobs = self.jobs()?;
        if let Some(j) = jobs
            .iter()
            .find(|j| matches!(j.state, JobState::Queued | JobState::Expired) && j.out == out)
        {
            return Err(Error::User(format!(
                "Job {:04} already saves to {out}. Pick a different save path, or give job {:04} \
                 a new link.",
                j.num, j.num
            )));
        }
        let num = jobs.iter().map(|j| j.num).max().unwrap_or(0) + 1;
        self.put_atomic(
            &format!("{QUEUE}/{num:04}.job"),
            &job_text(url, out, connections, insecure),
        )?;
        Ok(num)
    }

    /// Gives job `num` a fresh link and puts it back in the queue.
    pub fn relink(&mut self, num: u32, url: &str) -> Result<()> {
        let job = self
            .jobs()?
            .into_iter()
            .find(|j| j.num == num)
            .ok_or_else(|| Error::User(format!("There's no job {num:04} in the queue.")))?;
        if job.state == JobState::Done {
            return Err(Error::User(format!("Job {num:04} is already done.")));
        }
        self.put_atomic(
            &format!("{QUEUE}/{num:04}.job"),
            &job_text(url, &job.out, job.connections, job.insecure),
        )?;
        if job.state != JobState::Queued {
            self.delete(&format!("{QUEUE}/{}", job.file))?;
        }
        Ok(())
    }

    /// The job that most needs a fresh link: the paused one, else the oldest expired one.
    pub fn job_needing_link(&mut self) -> Result<Option<u32>> {
        if let Some(st) = self.status()? {
            if st.state == "expired" {
                if let Some(j) = st.job {
                    return Ok(Some(j));
                }
            }
        }
        Ok(self
            .jobs()?
            .into_iter()
            .find(|j| j.state == JobState::Expired)
            .map(|j| j.num))
    }

    pub fn skip(&mut self) -> Result<()> {
        self.put(&format!("{BASE}/skip"), b"skip\n")
    }

    pub fn stop(&mut self) -> Result<()> {
        self.put(&format!("{BASE}/stop"), b"stop\n")
    }

    /// Takes a job out of the queue (a partial download stays on the PS5).
    pub fn remove(&mut self, num: u32) -> Result<()> {
        let job = self
            .queue_files()?
            .into_iter()
            .find(|(n, _, _)| *n == num)
            .ok_or_else(|| Error::User(format!("There's no job {num:04} in the queue.")))?;
        if job.1 == JobState::Queued {
            let st = self.status()?;
            if st.is_some_and(|s| s.job == Some(num) && s.is_busy())
                && self.is_running(Duration::from_secs(2))?
            {
                return Err(Error::User(
                    "That game is downloading right now. Skip it first, then remove it.".into(),
                ));
            }
        }
        self.delete(&format!("{QUEUE}/{}", job.2))
    }

    /// Forgets finished, failed and skipped entries. Returns how many.
    pub fn clear_finished(&mut self) -> Result<usize> {
        let mut n = 0;
        for (_, st, f) in self.queue_files()? {
            if matches!(st, JobState::Done | JobState::Failed | JobState::Skipped) {
                self.delete(&format!("{QUEUE}/{f}"))?;
                n += 1;
            }
        }
        Ok(n)
    }

    /// Is the downloader working on something? Payload 2.1+ stays loaded
    /// while paused (state "stopped"); older ones exit instead.
    fn is_working(&mut self) -> Result<bool> {
        Ok(self.is_running(Duration::from_secs(2))?
            && self.status()?.is_some_and(|s| s.state != "stopped"))
    }

    /// Stops the downloader and empties the whole queue. Partial files stay.
    pub fn clear_all(&mut self) -> Result<usize> {
        if self.is_working()? {
            self.stop()?;
            let deadline = Instant::now() + Duration::from_secs(60);
            while self.is_working()? {
                if Instant::now() > deadline {
                    return Err(Error::User(
                        "The PS5 didn't stop in time; try again in a moment.".into(),
                    ));
                }
            }
        }
        let files = self.queue_files()?;
        for (_, _, f) in &files {
            self.delete(&format!("{QUEUE}/{f}"))?;
        }
        self.delete(&format!("{BASE}/stop"))?;
        Ok(files.len())
    }

    /// Starts the payload unless it's already running, and lifts a pause.
    /// Returns true if the payload was sent.
    pub fn ensure_running(&mut self, elf: &[u8]) -> Result<bool> {
        if self.is_running(Duration::from_secs(3))? {
            // 2.1+ stays loaded while paused, until the stop file goes.
            let paused = self.status()?.is_some_and(|s| s.state == "stopped");
            self.delete(&format!("{BASE}/stop"))?;
            for _ in 0..10 {
                if !paused || self.status()?.is_none_or(|s| s.state != "stopped") {
                    break;
                }
                sleep(Duration::from_millis(500));
            }
            return Ok(false);
        }
        self.delete(&format!("{BASE}/stop"))?;
        self.delete(&format!("{BASE}/skip"))?;
        let old = self.status()?.and_then(|s| s.beat);
        send_payload(&self.target, elf)?;
        for _ in 0..30 {
            sleep(Duration::from_secs(1));
            let beat = self.status()?.and_then(|s| s.beat);
            if beat.is_some() && beat != old {
                return Ok(true);
            }
        }
        Err(Error::User(
            "Sent the payload, but the PS5 hasn't reported back yet. Check the PS5 log.".into(),
        ))
    }
}

/// Sends the payload to the ELF loader.
pub fn send_payload(target: &Target, elf: &[u8]) -> Result<()> {
    let err = |source| Error::Payload {
        host: target.host.clone(),
        port: target.loader_port,
        source,
    };
    let addr = ftp::resolve(&target.host, target.loader_port).map_err(err)?;
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_secs(15)).map_err(err)?;
    s.set_write_timeout(Some(Duration::from_secs(30)))
        .map_err(err)?;
    s.write_all(elf).map_err(err)?;
    s.flush().map_err(err)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_parses() {
        let raw = b"state=downloading\njob=0003\nname=game.7z\ndone=1048576\ntotal=4194304\n\
                    speed=524288\nconnections=8\nout=/data/homebrew/game.7z\npending=2\nbeat=42\n\
                    msg=\nversion=2.0\n";
        let s = Status::parse(raw);
        assert_eq!(s.state, "downloading");
        assert_eq!(s.job, Some(3));
        assert_eq!(s.pending, 2);
        assert_eq!(s.beat, Some(42));
        assert!((s.fraction() - 0.25).abs() < 1e-9);
        assert_eq!(s.eta(), Some(Duration::from_secs(6)));
        assert!(s.is_busy());
    }

    #[test]
    fn kv_keeps_equals_in_values() {
        let kv = parse_kv(b"url=https://x/y?a=1&b=2\r\nout=/data/a\n");
        assert_eq!(kv[0], ("url".into(), "https://x/y?a=1&b=2".into()));
        assert_eq!(kv[1].1, "/data/a");
    }

    #[test]
    fn human() {
        assert_eq!(human_bytes(512.0), "512 B");
        assert_eq!(human_bytes(1536.0), "1.5 KB");
        assert_eq!(human_bytes(46.1 * 1024.0 * 1024.0 * 1024.0), "46.1 GB");
        assert_eq!(human_eta(Duration::from_secs(3 * 3600 + 5 * 60)), "3h05m");
        assert_eq!(human_eta(Duration::from_secs(249)), "4m09s");
    }

    #[test]
    fn out_paths() {
        assert!(check_out_path("/data/homebrew/a.7z").is_ok());
        assert!(check_out_path("data/a.7z").is_err());
        assert!(check_out_path("/data/homebrew/").is_err());
    }
}
