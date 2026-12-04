//! A small, blocking FTP client: just what ps5dl needs to talk to ftpsrv.
//!
//! ftpsrv quirks handled here: no NLST, and MLSD lists the current folder
//! (ignoring its argument), so `list_dir` changes into the folder first.

use std::fmt;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpStream, ToSocketAddrs};
use std::time::Duration;

#[derive(Debug)]
pub enum FtpError {
    /// Network trouble: worth reconnecting and retrying.
    Io(io::Error),
    /// 4xx reply: temporary, worth retrying.
    Temporary(String),
    /// 5xx reply: the server refused (missing file, no permission, ...).
    Permanent(String),
    /// A reply we didn't expect.
    Protocol(String),
}

impl fmt::Display for FtpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FtpError::Io(e) => write!(f, "{e}"),
            FtpError::Temporary(m) | FtpError::Permanent(m) | FtpError::Protocol(m) => {
                write!(f, "{m}")
            }
        }
    }
}

impl std::error::Error for FtpError {}

impl From<io::Error> for FtpError {
    fn from(e: io::Error) -> Self {
        FtpError::Io(e)
    }
}

impl FtpError {
    pub fn is_permanent(&self) -> bool {
        matches!(self, FtpError::Permanent(_))
    }

    /// Worth reconnecting and trying again: a dropped connection or a 4xx.
    /// An unexpected reply is not; the command may already have worked.
    pub fn is_transient(&self) -> bool {
        matches!(self, FtpError::Io(_) | FtpError::Temporary(_))
    }
}

pub type FtpResult<T> = Result<T, FtpError>;

pub struct Ftp {
    reader: BufReader<TcpStream>,
    writer: TcpStream,
    peer: IpAddr,
    timeout: Duration,
}

impl Ftp {
    pub fn connect(host: &str, port: u16, timeout: Duration) -> FtpResult<Self> {
        let addr = resolve(host, port)?;
        let stream = TcpStream::connect_timeout(&addr, timeout)?;
        stream.set_read_timeout(Some(timeout))?;
        stream.set_write_timeout(Some(timeout))?;
        let _ = stream.set_nodelay(true);
        let mut ftp = Ftp {
            reader: BufReader::new(stream.try_clone()?),
            writer: stream,
            peer: addr.ip(),
            timeout,
        };
        ftp.expect(&[220])?;
        match ftp.cmd("USER anonymous")?.0 {
            230 => {}
            331 | 332 => {
                ftp.cmd_expect("PASS anonymous@", &[230, 202])?;
            }
            c => return Err(FtpError::Protocol(format!("login refused ({c})"))),
        }
        ftp.cmd_expect("TYPE I", &[200])?;
        Ok(ftp)
    }

    fn read_reply(&mut self) -> FtpResult<(u32, String)> {
        let mut first = String::new();
        if self.reader.read_line(&mut first)? == 0 {
            return Err(FtpError::Io(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "the FTP server closed the connection",
            )));
        }
        let first = first.trim_end().to_string();
        let code: u32 = first
            .get(..3)
            .and_then(|c| c.parse().ok())
            .ok_or_else(|| FtpError::Protocol(format!("bad FTP reply: {first:?}")))?;
        let mut text = first.clone();
        if first.as_bytes().get(3) == Some(&b'-') {
            let end = format!("{code} ");
            loop {
                let mut line = String::new();
                if self.reader.read_line(&mut line)? == 0 {
                    break;
                }
                let line = line.trim_end();
                text.push('\n');
                text.push_str(line);
                if line.starts_with(&end) {
                    break;
                }
            }
        }
        Ok((code, text))
    }

    fn classify(code: u32, text: String) -> FtpError {
        match code {
            400..=499 => FtpError::Temporary(text),
            500..=599 => FtpError::Permanent(text),
            _ => FtpError::Protocol(text),
        }
    }

    fn expect(&mut self, ok: &[u32]) -> FtpResult<(u32, String)> {
        let (code, text) = self.read_reply()?;
        if ok.contains(&code) {
            Ok((code, text))
        } else {
            Err(Self::classify(code, text))
        }
    }

    fn cmd(&mut self, line: &str) -> FtpResult<(u32, String)> {
        self.writer.write_all(line.as_bytes())?;
        self.writer.write_all(b"\r\n")?;
        self.writer.flush()?;
        self.read_reply()
    }

    /// A command that finishes with any 2xx reply. Servers differ here:
    /// ftpsrv on the PS5 answers RNTO and DELE with 226, most others with 250.
    fn cmd_done(&mut self, line: &str) -> FtpResult<(u32, String)> {
        let (code, text) = self.cmd(line)?;
        if (200..300).contains(&code) {
            Ok((code, text))
        } else {
            Err(Self::classify(code, text))
        }
    }

    fn cmd_expect(&mut self, line: &str, ok: &[u32]) -> FtpResult<(u32, String)> {
        let (code, text) = self.cmd(line)?;
        if ok.contains(&code) {
            Ok((code, text))
        } else {
            Err(Self::classify(code, text))
        }
    }

    /// Opens a passive data connection. Like Python's ftplib, the address in
    /// the PASV reply is ignored in favour of the control connection's peer.
    fn data_conn(&mut self) -> FtpResult<TcpStream> {
        let port = match self.cmd("PASV")? {
            (227, text) => parse_pasv(&text)?,
            _ => {
                let (_, text) = self.cmd_expect("EPSV", &[229])?;
                parse_epsv(&text)?
            }
        };
        let s = TcpStream::connect_timeout(&SocketAddr::new(self.peer, port), self.timeout)?;
        s.set_read_timeout(Some(self.timeout))?;
        s.set_write_timeout(Some(self.timeout))?;
        Ok(s)
    }

    fn transfer_in(&mut self, line: &str) -> FtpResult<Vec<u8>> {
        let mut data = self.data_conn()?;
        self.cmd_expect(line, &[125, 150])?;
        let mut buf = Vec::new();
        data.read_to_end(&mut buf)?;
        drop(data);
        self.expect(&[226, 250])?;
        Ok(buf)
    }

    pub fn retr(&mut self, path: &str) -> FtpResult<Vec<u8>> {
        self.transfer_in(&format!("RETR {path}"))
    }

    pub fn stor(&mut self, path: &str, bytes: &[u8]) -> FtpResult<()> {
        let mut data = self.data_conn()?;
        self.cmd_expect(&format!("STOR {path}"), &[125, 150])?;
        data.write_all(bytes)?;
        data.flush()?;
        let _ = data.shutdown(Shutdown::Write);
        drop(data);
        self.expect(&[226, 250])?;
        Ok(())
    }

    pub fn dele(&mut self, path: &str) -> FtpResult<()> {
        self.cmd_done(&format!("DELE {path}"))?;
        Ok(())
    }

    pub fn rename(&mut self, from: &str, to: &str) -> FtpResult<()> {
        self.cmd_expect(&format!("RNFR {from}"), &[350])?;
        self.cmd_done(&format!("RNTO {to}"))?;
        Ok(())
    }

    pub fn mkd(&mut self, path: &str) -> FtpResult<()> {
        self.cmd_done(&format!("MKD {path}"))?;
        Ok(())
    }

    pub fn cwd(&mut self, path: &str) -> FtpResult<()> {
        self.cmd_done(&format!("CWD {path}"))?;
        Ok(())
    }

    /// File names in `path`, trying MLSD (after CWD), then LIST, then NLST.
    pub fn list_dir(&mut self, path: &str) -> FtpResult<Vec<String>> {
        match self.cwd(path).and_then(|_| self.transfer_in("MLSD")) {
            Ok(raw) => {
                let _ = self.cwd("/");
                return Ok(text_lines(&raw)
                    .filter_map(|l| l.split_once(' ').map(|(_, n)| n.to_string()))
                    .filter(|n| n != "." && n != "..")
                    .collect());
            }
            Err(e) if e.is_permanent() => {
                let _ = self.cwd("/");
            }
            Err(e) => return Err(e),
        }

        match self.transfer_in(&format!("LIST {path}")) {
            Ok(raw) => {
                return Ok(text_lines(&raw)
                    .map(list_line_name)
                    .filter(|n| !n.is_empty() && n != "." && n != "..")
                    .collect())
            }
            Err(e) if e.is_permanent() => {}
            Err(e) => return Err(e),
        }

        match self.transfer_in(&format!("NLST {path}")) {
            Ok(raw) => Ok(text_lines(&raw)
                .map(|n| {
                    n.trim_end_matches('/')
                        .rsplit('/')
                        .next()
                        .unwrap_or("")
                        .to_string()
                })
                .filter(|n| !n.is_empty())
                .collect()),
            Err(e) if e.is_permanent() => Ok(Vec::new()),
            Err(e) => Err(e),
        }
    }
}

impl Drop for Ftp {
    fn drop(&mut self) {
        let _ = self.writer.write_all(b"QUIT\r\n");
    }
}

fn text_lines(raw: &[u8]) -> impl Iterator<Item = &str> {
    std::str::from_utf8(raw)
        .unwrap_or("")
        .lines()
        .map(|l| l.trim_end_matches('\r'))
        .filter(|l| !l.trim().is_empty())
}

/// The name in a `ls -l` style line: everything after the 8th field.
fn list_line_name(line: &str) -> String {
    let mut rest = line;
    for _ in 0..8 {
        rest = rest.trim_start();
        match rest.split_once(char::is_whitespace) {
            Some((_, r)) => rest = r,
            None => return rest.trim().to_string(),
        }
    }
    rest.trim().to_string()
}

pub(crate) fn resolve(host: &str, port: u16) -> io::Result<SocketAddr> {
    (host.trim(), port)
        .to_socket_addrs()?
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("can't resolve {host}")))
}

fn parse_pasv(text: &str) -> FtpResult<u16> {
    let inner = text
        .split_once('(')
        .and_then(|(_, r)| r.split_once(')'))
        .map(|(i, _)| i)
        .ok_or_else(|| FtpError::Protocol(format!("bad PASV reply: {text}")))?;
    let nums: Vec<u16> = inner
        .split(',')
        .filter_map(|n| n.trim().parse().ok())
        .collect();
    if nums.len() != 6 {
        return Err(FtpError::Protocol(format!("bad PASV reply: {text}")));
    }
    Ok(nums[4] * 256 + nums[5])
}

fn parse_epsv(text: &str) -> FtpResult<u16> {
    // 229 Entering Extended Passive Mode (|||port|)
    text.split_once('(')
        .and_then(|(_, r)| r.split_once(')'))
        .and_then(|(i, _)| i.trim_matches('|').parse().ok())
        .ok_or_else(|| FtpError::Protocol(format!("bad EPSV reply: {text}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ftpsrv on the PS5 confirms RNTO and DELE with 226, not 250.
    #[test]
    fn any_2xx_finishes_a_command() {
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (s, _) = listener.accept().unwrap();
            let mut r = BufReader::new(s.try_clone().unwrap());
            let mut w = s;
            w.write_all(b"220 ready\r\n").unwrap();
            for reply in [
                "230 ok",
                "200 type",
                "350 Awaiting new name",
                "226 Path renamed",
                "226 File deleted",
            ] {
                let mut line = String::new();
                r.read_line(&mut line).unwrap();
                w.write_all(format!("{reply}\r\n").as_bytes()).unwrap();
            }
        });
        let mut ftp = Ftp::connect("127.0.0.1", port, Duration::from_secs(5)).unwrap();
        ftp.rename("/a.tmp", "/a").unwrap();
        ftp.dele("/a").unwrap();
        server.join().unwrap();
    }

    #[test]
    fn pasv() {
        assert_eq!(
            parse_pasv("227 Entering Passive Mode (192,168,1,50,195,80).").unwrap(),
            50000
        );
        assert!(parse_pasv("227 nope").is_err());
    }

    #[test]
    fn list_names() {
        assert_eq!(
            list_line_name("-rw-r--r-- 1 root wheel 120 Dec 04 14:06 0001.job"),
            "0001.job"
        );
        assert_eq!(
            list_line_name("-rw-r--r-- 1 root wheel 120 Dec 04 14:06 my game.7z"),
            "my game.7z"
        );
    }

    #[test]
    fn epsv() {
        assert_eq!(
            parse_epsv("229 Entering Extended Passive Mode (|||6446|)").unwrap(),
            6446
        );
    }
}
