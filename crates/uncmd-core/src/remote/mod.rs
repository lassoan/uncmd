//! Remote file systems (SFTP, FTP) behind one blocking trait, so panels and
//! jobs can treat them alike. Remote paths are '/'-separated strings.

use std::fmt;
use std::io::{self, Read};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::SystemTime;

use crate::listing::Entry;

pub mod ftp;
pub mod sftp;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Protocol {
    Sftp,
    /// Plain FTP: unencrypted, including the password.
    Ftp,
}

impl Protocol {
    pub fn scheme(self) -> &'static str {
        match self {
            Protocol::Sftp => "sftp",
            Protocol::Ftp => "ftp",
        }
    }

    pub fn default_port(self) -> u16 {
        match self {
            Protocol::Sftp => 22,
            Protocol::Ftp => 21,
        }
    }
}

/// Where to connect (no secrets: safe to store in settings).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ConnectionInfo {
    pub protocol: Protocol,
    pub host: String,
    pub port: u16,
    pub user: String,
    /// Initial remote folder; empty = the login folder.
    pub path: String,
}

impl ConnectionInfo {
    /// "sftp://user@host:port/path" (port omitted when default).
    pub fn url(&self) -> String {
        let mut s = format!("{}://", self.protocol.scheme());
        if !self.user.is_empty() {
            s += &self.user;
            s.push('@');
        }
        s += &self.host;
        if self.port != self.protocol.default_port() {
            s += &format!(":{}", self.port);
        }
        if !self.path.is_empty() {
            if !self.path.starts_with('/') {
                s.push('/');
            }
            s += &self.path;
        }
        s
    }

    /// Parse "sftp://[user@]host[:port][/path]" or "ftp://...".
    pub fn parse(url: &str) -> Option<ConnectionInfo> {
        let (scheme, rest) = url.trim().split_once("://")?;
        let protocol = match scheme.to_ascii_lowercase().as_str() {
            "sftp" | "ssh" => Protocol::Sftp,
            "ftp" => Protocol::Ftp,
            _ => return None,
        };
        let (authority, path) = match rest.find('/') {
            Some(i) => (&rest[..i], rest[i..].to_owned()),
            None => (rest, String::new()),
        };
        let (user, hostport) = match authority.rsplit_once('@') {
            Some((u, h)) => (u.to_owned(), h),
            None => (String::new(), authority),
        };
        let (host, port) = match hostport.rsplit_once(':') {
            Some((h, p)) if !h.is_empty() => (h.to_owned(), p.parse().ok()?),
            _ => (hostport.to_owned(), protocol.default_port()),
        };
        if host.is_empty() {
            return None;
        }
        Some(ConnectionInfo { protocol, host, port, user, path })
    }
}

/// Everything needed to log in. Never persisted.
#[derive(Clone, Default)]
pub struct Credentials {
    /// Password (or private key passphrase for SFTP key login).
    pub password: String,
    /// SHA256 fingerprint of an unknown SSH host key the user agreed to trust.
    pub trusted_fingerprint: Option<String>,
    /// known_hosts file to use instead of ~/.ssh/known_hosts (tests).
    pub known_hosts: Option<PathBuf>,
    /// Private key files to try instead of ~/.ssh/id_* (tests).
    pub key_files: Option<Vec<PathBuf>>,
}

#[derive(Debug)]
pub enum ConnectError {
    /// The SSH host key is not in known_hosts: ask the user, then retry with
    /// `Credentials::trusted_fingerprint` set.
    UnknownHostKey { fingerprint: String },
    /// The SSH host key differs from known_hosts: possible attack, refuse.
    HostKeyChanged { fingerprint: String },
    Other(String),
}

impl fmt::Display for ConnectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConnectError::UnknownHostKey { fingerprint } => write!(f, "unknown host key {fingerprint}"),
            ConnectError::HostKeyChanged { fingerprint } => write!(
                f,
                "the server's host key ({fingerprint}) does not match the one in known_hosts. \
                 Someone could be intercepting the connection; refusing to connect."
            ),
            ConnectError::Other(s) => f.write_str(s),
        }
    }
}

/// Metadata of a remote item.
#[derive(Clone, Copy, Debug)]
pub struct RemoteStat {
    pub is_dir: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
}

/// A connected remote file system. All calls block.
pub trait RemoteFs: Send + Sync + fmt::Debug {
    fn info(&self) -> &ConnectionInfo;
    /// The folder the server put us in after login.
    fn home(&self) -> String;
    /// Children of `dir` (no "." / ".."); `Entry::path` holds the remote path.
    fn list(&self, dir: &str) -> io::Result<Vec<Entry>>;
    /// None if `path` does not exist.
    fn stat(&self, path: &str) -> io::Result<Option<RemoteStat>>;
    /// Stream the file's content into `sink`.
    fn read_file(&self, path: &str, sink: &mut dyn FnMut(&[u8]) -> io::Result<()>) -> io::Result<()>;
    /// Create or replace `path` with everything read from `source`.
    fn write_file(&self, path: &str, source: &mut dyn Read) -> io::Result<()>;
    fn mkdir(&self, path: &str) -> io::Result<()>;
    fn remove_file(&self, path: &str) -> io::Result<()>;
    fn remove_dir(&self, path: &str) -> io::Result<()>;
    fn rename(&self, from: &str, to: &str) -> io::Result<()>;
    /// A handle for a background job. SFTP multiplexes one session; FTP
    /// opens a second connection so the panel stays responsive.
    fn for_job(self: Arc<Self>) -> io::Result<Arc<dyn RemoteFs>>;
}

/// Connect and log in.
pub fn connect(info: &ConnectionInfo, creds: &Credentials) -> Result<Arc<dyn RemoteFs>, ConnectError> {
    match info.protocol {
        Protocol::Sftp => sftp::SftpFs::connect(info, creds).map(|fs| Arc::new(fs) as Arc<dyn RemoteFs>),
        Protocol::Ftp => ftp::FtpFs::connect(info, &creds.password)
            .map(|fs| Arc::new(fs) as Arc<dyn RemoteFs>)
            .map_err(|e| ConnectError::Other(e.to_string())),
    }
}

// ---- remote path helpers ----

pub fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_owned()
    } else if dir.ends_with('/') {
        format!("{dir}{name}")
    } else {
        format!("{dir}/{name}")
    }
}

/// Parent folder; None for "/" (or an empty path).
pub fn parent(path: &str) -> Option<String> {
    let t = path.trim_end_matches('/');
    if t.is_empty() {
        return None;
    }
    match t.rfind('/') {
        Some(0) => Some("/".to_owned()),
        Some(i) => Some(t[..i].to_owned()),
        None => None,
    }
}

pub fn file_name(path: &str) -> &str {
    let t = path.trim_end_matches('/');
    t.rsplit('/').next().unwrap_or(t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        let i = ConnectionInfo::parse("sftp://bob@example.com:2222/srv/data").unwrap();
        assert_eq!(i.protocol, Protocol::Sftp);
        assert_eq!((i.user.as_str(), i.host.as_str(), i.port, i.path.as_str()), ("bob", "example.com", 2222, "/srv/data"));
        assert_eq!(i.url(), "sftp://bob@example.com:2222/srv/data");

        let f = ConnectionInfo::parse("ftp://ftp.example.org").unwrap();
        assert_eq!((f.port, f.user.as_str(), f.path.as_str()), (21, "", ""));
        assert_eq!(f.url(), "ftp://ftp.example.org");

        assert!(ConnectionInfo::parse("http://x").is_none());
        assert!(ConnectionInfo::parse("sftp://").is_none());
        assert!(ConnectionInfo::parse("sftp://h:notaport").is_none());
    }

    #[test]
    fn paths() {
        assert_eq!(join("/a", "b"), "/a/b");
        assert_eq!(join("/", "b"), "/b");
        assert_eq!(parent("/a/b"), Some("/a".to_owned()));
        assert_eq!(parent("/a"), Some("/".to_owned()));
        assert_eq!(parent("/"), None);
        assert_eq!(file_name("/a/b/"), "b");
    }
}
