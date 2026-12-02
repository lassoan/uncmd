//! SFTP via russh + russh-sftp (Apache-2.0). The async client runs on a
//! private tokio runtime; every trait call blocks on it.

use std::fmt;
use std::io::{self, Read};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use russh::keys::{HashAlg, PrivateKeyWithHashAlg, PublicKeyOrCertificate};
use russh_sftp::client::SftpSession;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::{join, ConnectError, ConnectionInfo, Credentials, RemoteFs, RemoteStat};
use crate::listing::Entry;

const CHUNK: usize = 256 * 1024;

pub struct SftpFs {
    info: ConnectionInfo,
    home: String,
    sftp: SftpSession,
    _ssh: russh::client::Handle<Client>,
    // Declared last: dropped after the session objects that use it.
    rt: tokio::runtime::Runtime,
}

impl fmt::Debug for SftpFs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SftpFs({})", self.info.url())
    }
}

#[derive(Default)]
struct HostKeyVerdict {
    unknown: Option<String>,
    changed: Option<String>,
}

pub struct Client {
    host: String,
    port: u16,
    trusted: Option<String>,
    known_hosts: Option<PathBuf>,
    verdict: Arc<Mutex<HostKeyVerdict>>,
}

impl russh::client::Handler for Client {
    type Error = russh::Error;

    async fn check_server_key(&mut self, key: &PublicKeyOrCertificate) -> Result<bool, Self::Error> {
        let PublicKeyOrCertificate::PublicKey { key, .. } = key else {
            return Ok(false); // host certificates are not supported
        };
        let fingerprint = key.fingerprint(HashAlg::Sha256).to_string();
        let known = match &self.known_hosts {
            Some(path) => russh::keys::check_known_hosts_path(&self.host, self.port, key, path),
            None => russh::keys::check_known_hosts(&self.host, self.port, key),
        };
        match known {
            Ok(true) => Ok(true),
            Err(russh::keys::Error::KeyChanged { .. }) => {
                self.verdict.lock().unwrap().changed = Some(fingerprint);
                Ok(false)
            }
            // Unknown host (or unreadable known_hosts): trust only what the user confirmed.
            Ok(false) | Err(_) => {
                if self.trusted.as_deref() == Some(fingerprint.as_str()) {
                    let learned = match &self.known_hosts {
                        Some(path) => russh::keys::known_hosts::learn_known_hosts_path(&self.host, self.port, key, path),
                        None => russh::keys::known_hosts::learn_known_hosts(&self.host, self.port, key),
                    };
                    if let Err(e) = learned {
                        log_warn(&format!("could not save host key to known_hosts: {e}"));
                    }
                    Ok(true)
                } else {
                    self.verdict.lock().unwrap().unknown = Some(fingerprint);
                    Ok(false)
                }
            }
        }
    }
}

fn log_warn(msg: &str) {
    if cfg!(debug_assertions) {
        eprintln!("uncmd: {msg}");
    }
}

fn other(e: impl fmt::Display) -> io::Error {
    io::Error::other(e.to_string())
}

fn default_key_files() -> Vec<PathBuf> {
    let Some(home) = crate::system::home_dir() else { return Vec::new() };
    ["id_ed25519", "id_ecdsa", "id_rsa"].iter().map(|n| home.join(".ssh").join(n)).filter(|p| p.is_file()).collect()
}

impl SftpFs {
    pub fn connect(info: &ConnectionInfo, creds: &Credentials) -> Result<SftpFs, ConnectError> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(|e| ConnectError::Other(e.to_string()))?;
        let verdict = Arc::new(Mutex::new(HostKeyVerdict::default()));
        let client = Client {
            host: info.host.clone(),
            port: info.port,
            trusted: creds.trusted_fingerprint.clone(),
            known_hosts: creds.known_hosts.clone(),
            verdict: verdict.clone(),
        };
        let user = if info.user.is_empty() { whoami() } else { info.user.clone() };
        let key_files = creds.key_files.clone().unwrap_or_else(default_key_files);
        let password = creds.password.clone();

        let result = rt.block_on(async {
            let config = Arc::new(russh::client::Config {
                inactivity_timeout: None,
                keepalive_interval: Some(std::time::Duration::from_secs(30)),
                ..Default::default()
            });
            let mut ssh = russh::client::connect(config, (info.host.as_str(), info.port), client)
                .await
                .map_err(|e| e.to_string())?;

            let mut ok = false;
            if !password.is_empty() {
                ok = ssh.authenticate_password(&user, &password).await.map_err(|e| e.to_string())?.success();
            }
            if !ok {
                let rsa_hash = ssh.best_supported_rsa_hash().await.ok().flatten().flatten();
                for path in &key_files {
                    let key = russh::keys::load_secret_key(path, None)
                        .or_else(|_| russh::keys::load_secret_key(path, Some(&password)));
                    let Ok(key) = key else { continue };
                    let key = PrivateKeyWithHashAlg::new(Arc::new(key), rsa_hash);
                    if ssh.authenticate_publickey(&user, key).await.map_err(|e| e.to_string())?.success() {
                        ok = true;
                        break;
                    }
                }
            }
            if !ok {
                return Err(format!("authentication failed for user \"{user}\""));
            }

            let channel = ssh.channel_open_session().await.map_err(|e| e.to_string())?;
            channel.request_subsystem(true, "sftp").await.map_err(|e| e.to_string())?;
            let sftp = SftpSession::new(channel.into_stream()).await.map_err(|e| e.to_string())?;
            let home = sftp.canonicalize(".").await.map(|s| s.to_string()).unwrap_or_else(|_| "/".to_owned());
            Ok((ssh, sftp, home))
        });

        match result {
            Ok((ssh, sftp, home)) => Ok(SftpFs { info: info.clone(), home, sftp, _ssh: ssh, rt }),
            Err(msg) => {
                let v = verdict.lock().unwrap();
                Err(if let Some(fingerprint) = v.changed.clone() {
                    ConnectError::HostKeyChanged { fingerprint }
                } else if let Some(fingerprint) = v.unknown.clone() {
                    ConnectError::UnknownHostKey { fingerprint }
                } else {
                    ConnectError::Other(msg)
                })
            }
        }
    }
}

fn whoami() -> String {
    std::env::var("USER").or_else(|_| std::env::var("USERNAME")).unwrap_or_default()
}

impl RemoteFs for SftpFs {
    fn info(&self) -> &ConnectionInfo {
        &self.info
    }

    fn home(&self) -> String {
        self.home.clone()
    }

    fn list(&self, dir: &str) -> io::Result<Vec<Entry>> {
        self.rt.block_on(async {
            let rd = self.sftp.read_dir(dir).await.map_err(other)?;
            let mut out = Vec::new();
            for e in rd {
                let name = e.file_name().to_string();
                if name == "." || name == ".." {
                    continue;
                }
                let path = join(dir, &name);
                let mut md = e.metadata();
                let is_symlink = md.is_symlink();
                if is_symlink {
                    if let Ok(target) = self.sftp.metadata(path.as_str()).await {
                        md = target;
                    }
                }
                out.push(Entry {
                    hidden: name.starts_with('.'),
                    system: false,
                    online: false,
                    path: PathBuf::from(&path),
                    is_dir: md.is_dir(),
                    is_symlink,
                    size: if md.is_dir() { 0 } else { md.len() },
                    modified: md.modified().ok(),
                    name,
                });
            }
            Ok(out)
        })
    }

    fn stat(&self, path: &str) -> io::Result<Option<RemoteStat>> {
        self.rt.block_on(async {
            if !self.sftp.try_exists(path).await.map_err(other)? {
                return Ok(None);
            }
            let md = self.sftp.metadata(path).await.map_err(other)?;
            Ok(Some(RemoteStat { is_dir: md.is_dir(), size: md.len(), modified: md.modified().ok() }))
        })
    }

    fn read_file(&self, path: &str, sink: &mut dyn FnMut(&[u8]) -> io::Result<()>) -> io::Result<()> {
        self.rt.block_on(async {
            let mut f = self.sftp.open(path).await.map_err(other)?;
            let mut buf = vec![0u8; CHUNK];
            loop {
                let n = f.read(&mut buf).await?;
                if n == 0 {
                    break;
                }
                sink(&buf[..n])?;
            }
            Ok(())
        })
    }

    fn write_file(&self, path: &str, source: &mut dyn Read) -> io::Result<()> {
        self.rt.block_on(async {
            let mut f = self.sftp.create(path).await.map_err(other)?;
            let mut buf = vec![0u8; CHUNK];
            loop {
                let n = match source.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted && e.get_ref().is_none() => continue,
                    Err(e) => return Err(e),
                };
                f.write_all(&buf[..n]).await?;
            }
            f.shutdown().await?;
            Ok(())
        })
    }

    fn mkdir(&self, path: &str) -> io::Result<()> {
        self.rt.block_on(self.sftp.create_dir(path)).map_err(other)
    }

    fn remove_file(&self, path: &str) -> io::Result<()> {
        self.rt.block_on(self.sftp.remove_file(path)).map_err(other)
    }

    fn remove_dir(&self, path: &str) -> io::Result<()> {
        self.rt.block_on(self.sftp.remove_dir(path)).map_err(other)
    }

    fn rename(&self, from: &str, to: &str) -> io::Result<()> {
        self.rt.block_on(self.sftp.rename(from, to)).map_err(other)
    }

    fn for_job(self: Arc<Self>) -> io::Result<Arc<dyn RemoteFs>> {
        Ok(self)
    }
}
