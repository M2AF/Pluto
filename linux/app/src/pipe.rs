//! The way in for `pluto --mcp`: a socket in a folder only the user can open. One
//! JSON line each way per connection, as with the Windows build's named pipe.

use std::fs;
use std::io::{self, BufRead, BufReader, ErrorKind, Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::time::Duration;

use gtk::gio;
use gtk::gio::prelude::*;

/// No call or answer is longer than this.
const MAX_LINE: u64 = 64 * 1024 * 1024;

/// In the folder the system gives each user for this, or in the profile. Socket
/// addresses must be short, so the profile is named by a hash (FNV-1a).
fn path(profile: &Path) -> PathBuf {
    let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR").filter(|d| !d.is_empty()) else {
        return profile.join("agents.sock");
    };
    let profile = std::path::absolute(profile).unwrap_or_else(|_| profile.to_owned());
    let hash = profile
        .as_os_str()
        .as_encoded_bytes()
        .iter()
        .fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
            (h ^ u64::from(*b)).wrapping_mul(0x100_0000_01b3)
        });
    PathBuf::from(dir)
        .join("pluto")
        .join(format!("agents-{hash:016x}.sock"))
}

/// Is the program at the other end run by the same user?
fn same_user(stream: &UnixStream) -> io::Result<bool> {
    let socket =
        gio::Socket::from_fd(OwnedFd::from(stream.try_clone()?)).map_err(io::Error::other)?;
    let theirs = socket.credentials().and_then(|c| c.unix_user());
    // GIO made the connection non-blocking, for our handle too.
    stream.set_nonblocking(false)?;
    let ours = gio::Credentials::new().unix_user();
    Ok(matches!((theirs, ours), (Ok(a), Ok(b)) if a == b))
}

/// Takes calls until dropped.
pub struct Server {
    stop: Arc<AtomicBool>,
    path: PathBuf,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // The listening thread is waiting for someone to connect.
        let _ = UnixStream::connect(&self.path);
        let _ = fs::remove_file(&self.path);
    }
}

fn listen(path: &Path) -> io::Result<UnixListener> {
    if let Some(dir) = path.parent().filter(|d| !d.is_dir()) {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
    }
    let listener = match UnixListener::bind(path) {
        Err(e) if e.kind() == ErrorKind::AddrInUse => {
            // Left behind by a Pluto that was killed, unless someone answers.
            if UnixStream::connect(path).is_ok() {
                return Err(e);
            }
            fs::remove_file(path)?;
            UnixListener::bind(path)
        }
        other => other,
    }?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

/// `call` gets each line, on a thread of its own, and returns where the answer
/// will come from; the second function hears about callers that went away.
pub fn serve(
    profile: &Path,
    call: impl Fn(String) -> (u64, Receiver<String>) + Send + Sync + 'static,
    gone: impl Fn(u64) + Send + Sync + 'static,
) -> io::Result<Server> {
    let path = path(profile);
    let listener = listen(&path)?;
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = stop.clone();
    let handlers = Arc::new((call, gone));
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            if stopped.load(Ordering::SeqCst) {
                return;
            }
            match stream {
                Ok(stream) => {
                    let handlers = handlers.clone();
                    std::thread::spawn(move || {
                        let _ = answer(stream, &handlers.0, &handlers.1);
                    });
                }
                // Out of file handles, say: it would fail again at once.
                Err(_) => std::thread::sleep(Duration::from_millis(200)),
            }
        }
    });
    Ok(Server { stop, path })
}

fn answer(
    mut stream: UnixStream,
    call: &impl Fn(String) -> (u64, Receiver<String>),
    gone: &impl Fn(u64),
) -> io::Result<()> {
    if !same_user(&stream)? {
        return Ok(());
    }
    let line = read_line(&stream)?;
    let (id, reply) = call(line);
    loop {
        match reply.recv_timeout(Duration::from_millis(500)) {
            Ok(text) => {
                stream.write_all(text.as_bytes())?;
                return stream.write_all(b"\n");
            }
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
            Err(RecvTimeoutError::Timeout) => {
                // Callers say nothing more, so an end is the only thing to read.
                stream.set_nonblocking(true)?;
                let left = matches!(stream.read(&mut [0]), Ok(0));
                stream.set_nonblocking(false)?;
                if left {
                    gone(id);
                    return Ok(());
                }
            }
        }
    }
}

fn read_line(stream: &UnixStream) -> io::Result<String> {
    let mut line = String::new();
    BufReader::new(stream.take(MAX_LINE)).read_line(&mut line)?;
    if line.ends_with('\n') {
        Ok(line)
    } else {
        Err(ErrorKind::UnexpectedEof.into())
    }
}

/// One call to the browser. `NotFound` means none is listening.
pub fn ask(profile: &Path, line: &str) -> io::Result<String> {
    let mut stream = UnixStream::connect(path(profile)).map_err(|e| match e.kind() {
        ErrorKind::ConnectionRefused => ErrorKind::NotFound.into(),
        _ => e,
    })?;
    if !same_user(&stream)? {
        return Err(io::Error::new(
            ErrorKind::PermissionDenied,
            "something that is not your Pluto is listening in its place",
        ));
    }
    stream.write_all(line.as_bytes())?;
    stream.write_all(b"\n")?;
    read_line(&stream)
}

/// Start the browser. It outlives us, and must not hold our client's pipes open.
pub fn start_browser(_profile: &Path) -> io::Result<()> {
    let exe = std::env::current_exe()?;
    // An update replaced it since this process started.
    let exe = match exe.to_str().and_then(|e| e.strip_suffix(" (deleted)")) {
        Some(updated) => PathBuf::from(updated),
        None => exe,
    };
    // The same environment, so it finds the same profile.
    Command::new(exe)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map(drop)
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::channel;

    use super::*;

    #[test]
    fn calls_are_answered_until_the_server_goes() {
        let profile = std::env::temp_dir().join(format!("pluto-pipe-{}", std::process::id()));
        fs::create_dir_all(&profile).unwrap();
        assert_eq!(ask(&profile, "x").unwrap_err().kind(), ErrorKind::NotFound);
        // As a Pluto that was killed leaves it.
        let at = path(&profile);
        fs::create_dir_all(at.parent().unwrap()).unwrap();
        drop(UnixListener::bind(&at).unwrap());
        assert_eq!(ask(&profile, "x").unwrap_err().kind(), ErrorKind::NotFound);

        let echo = |line: String| {
            let (tx, rx) = channel();
            tx.send(line.trim().to_uppercase()).unwrap();
            (1, rx)
        };
        let server = serve(&profile, echo, |_| {}).unwrap();
        assert!(serve(&profile, echo, |_| {}).is_err(), "the name is taken");
        assert_eq!(
            fs::metadata(&at).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let long = "a".repeat(300_000);
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| assert_eq!(ask(&profile, &long).unwrap().trim(), long.to_uppercase()));
            }
        });
        drop(server);
        assert!(ask(&profile, "x").is_err());

        // Someone who hangs up is noticed.
        let (left, heard) = channel();
        let (waiting, never) = channel::<String>();
        let never = std::sync::Mutex::new(Some(never));
        let server = serve(
            &profile,
            move |_| (7, never.lock().unwrap().take().unwrap()),
            move |id| left.send(id).unwrap(),
        )
        .unwrap();
        let mut caller = UnixStream::connect(&at).unwrap();
        caller.write_all(b"x\n").unwrap();
        drop(caller);
        assert_eq!(heard.recv_timeout(Duration::from_secs(5)), Ok(7));
        drop((server, waiting));
        fs::remove_dir_all(profile).unwrap();
    }
}
