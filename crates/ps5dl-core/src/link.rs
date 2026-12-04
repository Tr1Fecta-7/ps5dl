//! Turning whatever the user pasted into a download link and a save path.

use crate::DEFAULT_DOWNLOAD_DIR;

/// Accepts a plain `http(s)://` link, or a whole `curl ...` command (as copied
/// from a browser's dev tools) and takes the first link from it.
pub fn parse_link(text: &str) -> Result<String, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("Paste a direct download link first.".into());
    }
    if text.starts_with("curl ") {
        let joined = text.replace("\\\r\n", " ").replace("\\\n", " ");
        return shell_words(&joined)
            .into_iter()
            .find(|t| is_http(t))
            .ok_or_else(|| "No http(s) link found in that curl command.".into());
    }
    if is_http(text) && !text.chars().any(char::is_whitespace) {
        return Ok(text.to_string());
    }
    Err("That doesn't look like a direct link. It should start with http:// or https://".into())
}

fn is_http(t: &str) -> bool {
    let l = t.to_ascii_lowercase();
    (l.starts_with("http://") || l.starts_with("https://")) && t.len() > 8
}

/// A POSIX-shell-ish split: enough for `curl 'url' -H '...'` and `curl "url"`.
fn shell_words(s: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut in_word = false;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                in_word = true;
                for c in chars.by_ref() {
                    if c == '\'' {
                        break;
                    }
                    cur.push(c);
                }
            }
            '"' => {
                in_word = true;
                while let Some(c) = chars.next() {
                    match c {
                        '"' => break,
                        '\\' => {
                            if let Some(&n) = chars.peek() {
                                if matches!(n, '"' | '\\' | '$' | '`') {
                                    cur.push(n);
                                    chars.next();
                                    continue;
                                }
                            }
                            cur.push('\\');
                        }
                        _ => cur.push(c),
                    }
                }
            }
            '\\' => {
                in_word = true;
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            }
            c if c.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut cur));
                    in_word = false;
                }
            }
            c => {
                in_word = true;
                cur.push(c);
            }
        }
    }
    if in_word {
        words.push(cur);
    }
    words
}

/// The file name a link points at, if it has a sensible one.
pub fn file_name_from_url(url: &str) -> Option<String> {
    let rest = url.split_once("://").map_or(url, |x| x.1);
    let path = rest.split(['?', '#']).next()?;
    let (_, path) = path.split_once('/')?;
    let last = path.rsplit('/').find(|s| !s.is_empty())?;
    let name = percent_decode(last);
    let name: String = name
        .chars()
        .map(|c| {
            if c == '/' || c == '\\' || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    let name = name.trim().to_string();
    (!name.is_empty() && name != "." && name != ".." && name.contains('.')).then_some(name)
}

/// `/data/homebrew/<file name from the link>`, or `None` if the link has no usable name.
pub fn suggest_out_path(url: &str, dir: &str) -> Option<String> {
    let dir = if dir.trim().is_empty() {
        DEFAULT_DOWNLOAD_DIR
    } else {
        dir.trim()
    };
    file_name_from_url(url).map(|n| format!("{}/{}", dir.trim_end_matches('/'), n))
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let hex = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push(h * 16 + l);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_links() {
        assert_eq!(
            parse_link("  https://a.b/c.7z?x=1&y=$2!  \n").unwrap(),
            "https://a.b/c.7z?x=1&y=$2!"
        );
        assert!(parse_link("").is_err());
        assert!(parse_link("ftp://a/b").is_err());
        assert!(parse_link("https://a.b/c d").is_err());
    }

    #[test]
    fn curl_commands() {
        let c =
            "curl 'https://cdn.example.com/f.7z?token=a&b=c' \\\n  -H 'Cookie: x=y' --compressed";
        assert_eq!(
            parse_link(c).unwrap(),
            "https://cdn.example.com/f.7z?token=a&b=c"
        );
        let c = r#"curl "https://cdn.example.com/f.7z?t=\$x" -H "A: b""#;
        assert_eq!(parse_link(c).unwrap(), "https://cdn.example.com/f.7z?t=$x");
    }

    #[test]
    fn names() {
        assert_eq!(
            suggest_out_path("https://x.com/dl/My%20Game%20(EU).7z?token=abc", "").unwrap(),
            "/data/homebrew/My Game (EU).7z"
        );
        assert_eq!(
            suggest_out_path("https://x.com/a/b.pkg", "/mnt/usb0/").unwrap(),
            "/mnt/usb0/b.pkg"
        );
        assert_eq!(suggest_out_path("https://x.com/download?id=5", ""), None);
        assert_eq!(suggest_out_path("https://x.com/", ""), None);
        assert_eq!(
            file_name_from_url("https://x.com/a%2F..%2Fb.7z").unwrap(),
            "a_.._b.7z"
        );
    }
}
