//! Plain FTP via suppaftp (MIT/Apache-2.0). Unencrypted: the UI says so.

use std::fmt;
use std::io::{self, Read};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use suppaftp::list::ListParser;
use suppaftp::types::FileType;
use suppaftp::{FtpError, FtpStream};

use super::{file_name, join, parent, ConnectionInfo, RemoteFs, RemoteStat};
use crate::listing::Entry;

pub struct FtpFs {
    info: ConnectionInfo,
    password: String,
    home: String,
    conn: Mutex<FtpStream>,
}

impl fmt::Debug for FtpFs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "FtpFs({})", self.info.url())
    }
}

fn other(e: FtpError) -> io::Error {
    match e {
        FtpError::ConnectionError(io) => io,
        e => io::Error::other(e.to_string()),
    }
}

impl FtpFs {
    pub fn connect(info: &ConnectionInfo, password: &str) -> io::Result<FtpFs> {
        use std::net::ToSocketAddrs;
        let addr = (info.host.as_str(), info.port)
            .to_socket_addrs()?
            .next()
            .ok_or_else(|| io::Error::other(format!("cannot resolve {}", info.host)))?;
        let mut ftp = FtpStream::connect_timeout(addr, Duration::from_secs(15)).map_err(other)?;
        let user = if info.user.is_empty() { "anonymous" } else { info.user.as_str() };
        ftp.login(user, password).map_err(other)?;
        ftp.transfer_type(FileType::Image).map_err(other)?;
        let home = ftp.pwd().unwrap_or_else(|_| "/".to_owned());
        Ok(FtpFs { info: info.clone(), password: password.to_owned(), home, conn: Mutex::new(ftp) })
    }

    fn with<T>(&self, f: impl FnOnce(&mut FtpStream) -> Result<T, FtpError>) -> io::Result<T> {
        let mut conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        f(&mut conn).map_err(other)
    }

    fn parse_listing(dir: &str, lines: &[String], mlsd: bool) -> Vec<Entry> {
        lines
            .iter()
            .filter_map(|line| {
                let f = if mlsd {
                    ListParser::parse_mlsd(line).ok()?
                } else {
                    ListParser::parse_posix(line).or_else(|_| ListParser::parse_dos(line)).ok()?
                };
                let name = f.name().to_owned();
                if name == "." || name == ".." || name.is_empty() {
                    return None;
                }
                Some(Entry {
                    path: PathBuf::from(join(dir, &name)),
                    hidden: name.starts_with('.'),
                    system: false,
                    online: false,
                    is_dir: f.is_directory(),
                    is_symlink: f.is_symlink(),
                    size: if f.is_directory() { 0 } else { f.size() as u64 },
                    modified: Some(f.modified()),
                    name,
                })
            })
            .collect()
    }
}

impl RemoteFs for FtpFs {
    fn info(&self) -> &ConnectionInfo {
        &self.info
    }

    fn home(&self) -> String {
        self.home.clone()
    }

    fn list(&self, dir: &str) -> io::Result<Vec<Entry>> {
        // MLSD gives machine-readable listings; fall back to LIST for old servers.
        match self.with(|c| c.mlsd(Some(dir))) {
            Ok(lines) => Ok(Self::parse_listing(dir, &lines, true)),
            Err(_) => {
                let lines = self.with(|c| c.list(Some(dir)))?;
                Ok(Self::parse_listing(dir, &lines, false))
            }
        }
    }

    fn stat(&self, path: &str) -> io::Result<Option<RemoteStat>> {
        let Some(dir) = parent(path) else {
            return Ok(Some(RemoteStat { is_dir: true, size: 0, modified: None }));
        };
        let name = file_name(path);
        Ok(self
            .list(&dir)?
            .into_iter()
            .find(|e| e.name == name)
            .map(|e| RemoteStat { is_dir: e.is_dir, size: e.size, modified: e.modified }))
    }

    fn read_file(&self, path: &str, sink: &mut dyn FnMut(&[u8]) -> io::Result<()>) -> io::Result<()> {
        self.with(|c| {
            c.retr(path, |reader| {
                let mut buf = vec![0u8; 64 * 1024];
                loop {
                    let n = reader.read(&mut buf).map_err(FtpError::ConnectionError)?;
                    if n == 0 {
                        return Ok(());
                    }
                    sink(&buf[..n]).map_err(FtpError::ConnectionError)?;
                }
            })
        })
    }

    fn write_file(&self, path: &str, source: &mut dyn Read) -> io::Result<()> {
        self.with(|c| c.put_file(path, &mut &mut *source)).map(|_| ())
    }

    fn mkdir(&self, path: &str) -> io::Result<()> {
        self.with(|c| c.mkdir(path))
    }

    fn remove_file(&self, path: &str) -> io::Result<()> {
        self.with(|c| c.rm(path))
    }

    fn remove_dir(&self, path: &str) -> io::Result<()> {
        self.with(|c| c.rmdir(path))
    }

    fn rename(&self, from: &str, to: &str) -> io::Result<()> {
        self.with(|c| c.rename(from, to))
    }

    fn for_job(self: Arc<Self>) -> io::Result<Arc<dyn RemoteFs>> {
        Ok(Arc::new(FtpFs::connect(&self.info, &self.password)?))
    }
}
