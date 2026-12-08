//! End-to-end tests of the SFTP and FTP backends and the remote jobs against
//! in-process servers (russh + russh-sftp, libunftp) serving a temp folder.

use std::collections::HashMap;
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::TcpListener as StdListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use russh::keys::ssh_key::private::Ed25519Keypair;
use russh::keys::{PrivateKey, PublicKey};
use russh::server::{Auth, Msg, Session};
use russh::{Channel, ChannelId};
use russh_sftp::protocol::{
    Attrs, Data, File, FileAttributes, Handle, Name, OpenFlags, SftpString, Status, StatusCode, Version,
};
use tokio::sync::Mutex;
use uncmd_core::ops::{Job, Operation};
use uncmd_core::remote::{self, ConnectError, ConnectionInfo, Credentials, Protocol, RemoteFs};

static N: AtomicU64 = AtomicU64::new(0);

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!(
        "uncmd-remote-{name}-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

fn free_port() -> u16 {
    StdListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn tree(root: &Path) {
    fs::create_dir_all(root.join("sub/deeper")).unwrap();
    fs::write(root.join("a.txt"), "alpha").unwrap();
    fs::write(root.join("sub/b.txt"), "bravo").unwrap();
    fs::write(root.join("sub/deeper/c.bin"), vec![5u8; 700_000]).unwrap();
}

fn run(op: Operation) -> uncmd_core::Progress {
    let p = Job::spawn(op, || {}).wait();
    assert!(p.errors.is_empty(), "job errors: {:?}", p.errors);
    p
}

/// Upload a tree, list it, download it back, rename, delete: shared by SFTP and FTP.
fn exercise(fs_: Arc<dyn RemoteFs>, server_root: &Path, local: &Path) {
    let src = local.join("src");
    tree(&src);
    let home = fs_.home();

    run(Operation::Upload { fs: fs_.clone(), sources: vec![src.clone()], dest: home.clone(), delete_source: false });
    assert_eq!(fs::read_to_string(server_root.join("src/sub/b.txt")).unwrap(), "bravo");
    assert_eq!(fs::read(server_root.join("src/sub/deeper/c.bin")).unwrap().len(), 700_000);

    let remote_src = remote::join(&home, "src");
    let mut names: Vec<String> = fs_.list(&remote_src).unwrap().into_iter().map(|e| e.name).collect();
    names.sort();
    assert_eq!(names, ["a.txt", "sub"]);
    let st = fs_.stat(&remote::join(&remote_src, "a.txt")).unwrap().unwrap();
    assert!(!st.is_dir);
    assert_eq!(st.size, 5);
    assert!(fs_.stat(&remote::join(&remote_src, "missing")).unwrap().is_none());

    let back = local.join("back");
    let p = run(Operation::Download { fs: fs_.clone(), sources: vec![remote_src.clone()], dest: back.clone(), delete_source: false });
    assert_eq!(p.done_bytes, p.total_bytes);
    assert_eq!(fs::read_to_string(back.join("src/a.txt")).unwrap(), "alpha");
    assert_eq!(fs::read(back.join("src/sub/deeper/c.bin")).unwrap(), vec![5u8; 700_000]);

    fs_.rename(&remote::join(&remote_src, "a.txt"), &remote::join(&remote_src, "renamed.txt")).unwrap();
    assert!(server_root.join("src/renamed.txt").exists());
    fs_.mkdir(&remote::join(&remote_src, "newdir")).unwrap();
    assert!(server_root.join("src/newdir").is_dir());

    run(Operation::RemoteDelete { fs: fs_.clone(), sources: vec![remote_src] });
    assert!(!server_root.join("src").exists());

    // Move up (upload + delete local source).
    run(Operation::Upload { fs: fs_.clone(), sources: vec![src.join("a.txt")], dest: home, delete_source: true });
    assert!(server_root.join("a.txt").exists());
    assert!(!src.join("a.txt").exists());
}

// ------------------------------------------------------------------ SFTP --

/// Minimal SFTP server over a local folder, enough for the client we use.
struct SftpFsHandler {
    root: PathBuf,
    handles: HashMap<String, Open>,
    next: u64,
}

enum Open {
    File(fs::File),
    Dir { path: PathBuf, done: bool },
}

fn ok(id: u32) -> Status {
    Status { id, status_code: StatusCode::Ok, error_message: "Ok".into(), language_tag: "en-US".into() }
}

fn io_status(e: std::io::Error) -> StatusCode {
    match e.kind() {
        std::io::ErrorKind::NotFound => StatusCode::NoSuchFile,
        std::io::ErrorKind::PermissionDenied => StatusCode::PermissionDenied,
        _ => StatusCode::Failure,
    }
}

impl SftpFsHandler {
    fn local(&self, path: &SftpString) -> PathBuf {
        let p = path.to_string();
        let mut out = self.root.clone();
        for part in p.split('/').filter(|s| !s.is_empty() && *s != ".") {
            if part == ".." {
                out.pop();
            } else {
                out.push(part);
            }
        }
        out
    }

    fn handle(&mut self, open: Open) -> String {
        self.next += 1;
        let h = format!("h{}", self.next);
        self.handles.insert(h.clone(), open);
        h
    }
}

impl russh_sftp::server::Handler for SftpFsHandler {
    type Error = StatusCode;

    fn unimplemented(&self) -> Self::Error {
        StatusCode::OpUnsupported
    }

    async fn init(&mut self, _version: u32, _ext: HashMap<String, String>) -> Result<Version, Self::Error> {
        Ok(Version::new())
    }

    async fn open(&mut self, id: u32, filename: SftpString, pflags: OpenFlags, _a: FileAttributes) -> Result<Handle, Self::Error> {
        let path = self.local(&filename);
        let f = fs::OpenOptions::new()
            .read(pflags.contains(OpenFlags::READ))
            .write(pflags.contains(OpenFlags::WRITE))
            .create(pflags.contains(OpenFlags::CREATE))
            .truncate(pflags.contains(OpenFlags::TRUNCATE))
            .open(path)
            .map_err(io_status)?;
        let handle = self.handle(Open::File(f));
        Ok(Handle { id, handle: handle.into() })
    }

    async fn close(&mut self, id: u32, handle: russh_sftp::protocol::SftpHandle) -> Result<Status, Self::Error> {
        self.handles.remove(&String::from_utf8_lossy(handle.as_bytes()).into_owned());
        Ok(ok(id))
    }

    async fn read(&mut self, id: u32, handle: russh_sftp::protocol::SftpHandle, offset: u64, len: u32) -> Result<Data, Self::Error> {
        let Some(Open::File(f)) = self.handles.get_mut(&String::from_utf8_lossy(handle.as_bytes()).into_owned()) else { return Err(StatusCode::Failure) };
        f.seek(SeekFrom::Start(offset)).map_err(io_status)?;
        let mut buf = vec![0u8; len as usize];
        let n = f.read(&mut buf).map_err(io_status)?;
        if n == 0 {
            return Err(StatusCode::Eof);
        }
        buf.truncate(n);
        Ok(Data { id, data: buf })
    }

    async fn write(&mut self, id: u32, handle: russh_sftp::protocol::SftpHandle, offset: u64, data: Vec<u8>) -> Result<Status, Self::Error> {
        let Some(Open::File(f)) = self.handles.get_mut(&String::from_utf8_lossy(handle.as_bytes()).into_owned()) else { return Err(StatusCode::Failure) };
        f.seek(SeekFrom::Start(offset)).map_err(io_status)?;
        f.write_all(&data).map_err(io_status)?;
        Ok(ok(id))
    }

    async fn lstat(&mut self, id: u32, path: SftpString) -> Result<Attrs, Self::Error> {
        let m = fs::symlink_metadata(self.local(&path)).map_err(io_status)?;
        Ok(Attrs { id, attrs: FileAttributes::from(&m) })
    }

    async fn stat(&mut self, id: u32, path: SftpString) -> Result<Attrs, Self::Error> {
        let m = fs::metadata(self.local(&path)).map_err(io_status)?;
        Ok(Attrs { id, attrs: FileAttributes::from(&m) })
    }

    async fn fstat(&mut self, id: u32, handle: russh_sftp::protocol::SftpHandle) -> Result<Attrs, Self::Error> {
        let Some(Open::File(f)) = self.handles.get(&String::from_utf8_lossy(handle.as_bytes()).into_owned()) else { return Err(StatusCode::Failure) };
        let m = f.metadata().map_err(io_status)?;
        Ok(Attrs { id, attrs: FileAttributes::from(&m) })
    }

    async fn setstat(&mut self, id: u32, _path: SftpString, _attrs: FileAttributes) -> Result<Status, Self::Error> {
        Ok(ok(id))
    }

    async fn fsetstat(&mut self, id: u32, _h: russh_sftp::protocol::SftpHandle, _attrs: FileAttributes) -> Result<Status, Self::Error> {
        Ok(ok(id))
    }

    async fn opendir(&mut self, id: u32, path: SftpString) -> Result<Handle, Self::Error> {
        let path = self.local(&path);
        if !path.is_dir() {
            return Err(StatusCode::NoSuchFile);
        }
        let handle = self.handle(Open::Dir { path, done: false });
        Ok(Handle { id, handle: handle.into() })
    }

    async fn readdir(&mut self, id: u32, handle: russh_sftp::protocol::SftpHandle) -> Result<Name, Self::Error> {
        let Some(Open::Dir { path, done }) = self.handles.get_mut(&String::from_utf8_lossy(handle.as_bytes()).into_owned()) else { return Err(StatusCode::Failure) };
        if *done {
            return Err(StatusCode::Eof);
        }
        *done = true;
        let files = fs::read_dir(&*path)
            .map_err(io_status)?
            .filter_map(|e| e.ok())
            .filter_map(|e| {
                let m = e.metadata().ok()?;
                Some(File::new(e.file_name().to_string_lossy().into_owned(), FileAttributes::from(&m)))
            })
            .collect();
        Ok(Name { id, files })
    }

    async fn remove(&mut self, id: u32, filename: SftpString) -> Result<Status, Self::Error> {
        fs::remove_file(self.local(&filename)).map_err(io_status)?;
        Ok(ok(id))
    }

    async fn mkdir(&mut self, id: u32, path: SftpString, _attrs: FileAttributes) -> Result<Status, Self::Error> {
        fs::create_dir(self.local(&path)).map_err(io_status)?;
        Ok(ok(id))
    }

    async fn rmdir(&mut self, id: u32, path: SftpString) -> Result<Status, Self::Error> {
        fs::remove_dir(self.local(&path)).map_err(io_status)?;
        Ok(ok(id))
    }

    async fn realpath(&mut self, id: u32, path: SftpString) -> Result<Name, Self::Error> {
        let local = self.local(&path);
        let rel = local.strip_prefix(&self.root).unwrap_or(Path::new(""));
        let mut s = String::from("/");
        s += &rel.iter().map(|c| c.to_string_lossy()).collect::<Vec<_>>().join("/");
        Ok(Name { id, files: vec![File::dummy(s)] })
    }

    async fn rename(&mut self, id: u32, old: SftpString, new: SftpString) -> Result<Status, Self::Error> {
        fs::rename(self.local(&old), self.local(&new)).map_err(io_status)?;
        Ok(ok(id))
    }
}

struct SshHandler {
    root: PathBuf,
    client_key: PublicKey,
    channels: Arc<Mutex<HashMap<ChannelId, Channel<Msg>>>>,
}

impl russh::server::Handler for SshHandler {
    type Error = russh::Error;

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
        Ok(if user == "tester" && password == "secret" {
            Auth::Accept
        } else {
            Auth::Reject { proceed_with_methods: None, partial_success: false }
        })
    }

    async fn auth_publickey(&mut self, user: &str, key: russh::server::VerifiedPublicKey<'_>) -> Result<Auth, Self::Error> {
        Ok(if user == "tester" && key.public_key.key_data() == self.client_key.key_data() {
            Auth::Accept
        } else {
            Auth::Reject { proceed_with_methods: None, partial_success: false }
        })
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: russh::server::ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.channels.lock().await.insert(channel.id(), channel);
        reply.accept().await;
        Ok(())
    }

    async fn channel_eof(&mut self, channel: ChannelId, session: &mut Session) -> Result<(), Self::Error> {
        session.close(channel)?;
        Ok(())
    }

    async fn subsystem_request(&mut self, channel_id: ChannelId, name: &str, session: &mut Session) -> Result<(), Self::Error> {
        let channel = self.channels.lock().await.remove(&channel_id);
        match channel {
            Some(channel) if name == "sftp" => {
                session.channel_success(channel_id)?;
                let handler = SftpFsHandler { root: self.root.clone(), handles: HashMap::new(), next: 0 };
                russh_sftp::server::run(channel.into_stream(), handler).await;
            }
            _ => session.channel_failure(channel_id)?,
        }
        Ok(())
    }
}

fn key(seed: u8) -> PrivateKey {
    PrivateKey::from(Ed25519Keypair::from_seed(&[seed; 32]))
}

/// Start an SFTP server on a background thread; returns its port.
fn start_sftp_server(root: PathBuf, host_key: PrivateKey, client_key: PublicKey) -> u16 {
    let port = free_port();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async move {
            let config = Arc::new(russh::server::Config {
                keys: vec![host_key],
                auth_rejection_time: Duration::from_millis(10),
                auth_rejection_time_initial: Some(Duration::ZERO),
                ..Default::default()
            });
            let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await.unwrap();
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let handler = SshHandler {
                    root: root.clone(),
                    client_key: client_key.clone(),
                    channels: Arc::new(Mutex::new(HashMap::new())),
                };
                let config = config.clone();
                tokio::spawn(async move {
                    if let Ok(session) = russh::server::run_stream(config, stream, handler).await {
                        let _ = session.await;
                    }
                });
            }
        });
    });
    std::thread::sleep(Duration::from_millis(200));
    port
}

#[test]
fn sftp_host_keys_auth_and_transfers() {
    let base = tmp("sftp");
    let server_root = base.join("server");
    fs::create_dir_all(&server_root).unwrap();
    let client_key = key(9);
    let client_key_file = base.join("id_ed25519");
    fs::write(&client_key_file, client_key.to_openssh(russh::keys::ssh_key::LineEnding::LF).unwrap().as_bytes()).unwrap();

    let port = start_sftp_server(server_root.clone(), key(1), client_key.public_key().clone());
    let info = ConnectionInfo { protocol: Protocol::Sftp, host: "127.0.0.1".into(), port, user: "tester".into(), path: String::new() };
    let known_hosts = base.join("known_hosts");
    let creds = |password: &str, trusted: Option<String>| Credentials {
        password: password.into(),
        trusted_fingerprint: trusted,
        known_hosts: Some(known_hosts.clone()),
        key_files: Some(vec![]),
    };

    // 1. Unknown host key: refused, with the fingerprint for the user to confirm.
    let fingerprint = match remote::connect(&info, &creds("secret", None)) {
        Err(ConnectError::UnknownHostKey { fingerprint }) => fingerprint,
        other => panic!("expected unknown host key, got {other:?}"),
    };
    assert!(fingerprint.starts_with("SHA256:"), "{fingerprint}");
    assert!(!known_hosts.exists());

    // 2. Wrong password (host trusted): authentication error, key learned.
    match remote::connect(&info, &creds("wrong", Some(fingerprint.clone()))) {
        Err(ConnectError::Other(msg)) => assert!(msg.contains("authentication failed"), "{msg}"),
        other => panic!("expected auth failure, got {other:?}"),
    }
    assert!(known_hosts.exists());

    // 3. Known host + public key login (no password).
    let with_key = Credentials { key_files: Some(vec![client_key_file]), ..creds("", None) };
    let fs_ = remote::connect(&info, &with_key).expect("key login");
    assert_eq!(fs_.home(), "/");
    drop(fs_);

    // 4. Password login, then real work.
    let fs_ = remote::connect(&info, &creds("secret", None)).expect("password login");
    exercise(fs_, &server_root, &base.join("local"));

    // 5. Same address, different host key: refused as a possible attack.
    let port2 = start_sftp_server(server_root.clone(), key(2), client_key.public_key().clone());
    let lines = fs::read_to_string(&known_hosts).unwrap().replace(&format!("]:{port}"), &format!("]:{port2}"));
    assert!(lines.contains(&format!("]:{port2}")), "unexpected known_hosts format: {lines}");
    fs::write(&known_hosts, lines).unwrap();
    let info2 = ConnectionInfo { port: port2, ..info };
    match remote::connect(&info2, &creds("secret", Some(fingerprint))) {
        Err(ConnectError::HostKeyChanged { .. }) => {}
        other => panic!("expected host key changed, got {other:?}"),
    }

    let _ = fs::remove_dir_all(base);
}

// ------------------------------------------------------------------- FTP --

/// First port of `len` consecutive free ports below every OS's ephemeral range
/// (Linux 32768+, macOS/Windows 49152+). libunftp picks passive ports at random
/// with SO_REUSEADDR; a small range inside the ephemeral range collides with the
/// client's own source ports and TIME_WAIT sockets, which macOS answers with
/// "connection refused".
fn free_passive_range(len: u16) -> u16 {
    let seed = std::process::id() as u64 ^ std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos() as u64;
    for i in 0..100u64 {
        let base = 20_000 + ((seed.wrapping_add(i * 7919)) % 10_000) as u16;
        if (base..base + len).all(|p| StdListener::bind(("127.0.0.1", p)).is_ok()) {
            return base;
        }
    }
    panic!("no free passive port range");
}

fn start_ftp_server(root: PathBuf) -> u16 {
    const PASSIVE_LEN: u16 = 200;
    let port = free_port();
    let passive = free_passive_range(PASSIVE_LEN);
    std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async move {
            let server = libunftp::ServerBuilder::new(Box::new(move || unftp_sbe_fs::Filesystem::new(root.clone()).unwrap()))
                .passive_ports(passive..=passive + PASSIVE_LEN - 1)
                .build()
                .unwrap();
            server.listen(format!("127.0.0.1:{port}")).await.unwrap();
        });
    });
    std::thread::sleep(Duration::from_millis(300));
    port
}

#[test]
fn ftp_transfers() {
    let base = tmp("ftp");
    let server_root = base.join("server");
    fs::create_dir_all(&server_root).unwrap();
    let port = start_ftp_server(server_root.clone());
    let info = ConnectionInfo { protocol: Protocol::Ftp, host: "127.0.0.1".into(), port, user: String::new(), path: String::new() };
    let fs_ = remote::connect(&info, &Credentials::default()).expect("ftp login");
    exercise(fs_, &server_root, &base.join("local"));
    let _ = fs::remove_dir_all(base);
}
