//! Remembered settings, as a small `key=value` file in the user's config folder.

use std::path::PathBuf;

use ps5dl_core::{
    DEFAULT_CONNECTIONS, DEFAULT_DOWNLOAD_DIR, DEFAULT_FTP_PORT, DEFAULT_LOADER_PORT,
};

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub host: String,
    pub ftp_port: u16,
    pub loader_port: u16,
    pub download_dir: String,
    pub connections: u8,
    pub insecure: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            host: String::new(),
            ftp_port: DEFAULT_FTP_PORT,
            loader_port: DEFAULT_LOADER_PORT,
            download_dir: DEFAULT_DOWNLOAD_DIR.into(),
            connections: DEFAULT_CONNECTIONS,
            insecure: false,
        }
    }
}

fn config_dir() -> Option<PathBuf> {
    let env = |k: &str| {
        std::env::var_os(k)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    let base = if cfg!(target_os = "windows") {
        env("APPDATA")
    } else if cfg!(target_os = "macos") {
        env("HOME").map(|h| h.join("Library/Application Support"))
    } else {
        env("XDG_CONFIG_HOME").or_else(|| env("HOME").map(|h| h.join(".config")))
    }?;
    Some(base.join("ps5dl"))
}

fn path() -> Option<PathBuf> {
    config_dir().map(|d| d.join("settings.txt"))
}

impl Settings {
    pub fn load() -> Self {
        let mut s = Settings::default();
        let Some(text) = path().and_then(|p| std::fs::read_to_string(p).ok()) else {
            return s;
        };
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let v = v.trim();
            match k.trim() {
                "host" => s.host = v.to_string(),
                "ftp_port" => s.ftp_port = v.parse().unwrap_or(s.ftp_port),
                "loader_port" => s.loader_port = v.parse().unwrap_or(s.loader_port),
                "download_dir" if v.starts_with('/') => s.download_dir = v.to_string(),
                "connections" => {
                    s.connections = v
                        .parse::<u8>()
                        .map(|c| c.clamp(1, 16))
                        .unwrap_or(s.connections)
                }
                "insecure" => s.insecure = v == "1",
                _ => {}
            }
        }
        s
    }

    pub fn save(&self) {
        let Some(p) = path() else { return };
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let text = format!(
            "host={}\nftp_port={}\nloader_port={}\ndownload_dir={}\nconnections={}\ninsecure={}\n",
            self.host,
            self.ftp_port,
            self.loader_port,
            self.download_dir,
            self.connections,
            self.insecure as u8
        );
        let _ = std::fs::write(p, text);
    }
}
