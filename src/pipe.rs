//! The private line between `pluto --mcp` and the browser window: a named pipe
//! only this Windows user can open, carrying one JSON line each way per call.

use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::time::Duration;

use windows::core::{Result, HSTRING, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, LocalFree, SetHandleInformation, ERROR_PIPE_CONNECTED, HANDLE,
    HANDLE_FLAGS, HANDLE_FLAG_INHERIT, HLOCAL,
};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{
    GetTokenInformation, TokenUser, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY,
    TOKEN_USER,
};
use windows::Win32::Storage::FileSystem::{
    FILE_FLAGS_AND_ATTRIBUTES, FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX,
    SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT,
};
use windows::Win32::System::Console::{
    GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeServerProcessId, PeekNamedPipe,
    PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES,
    PIPE_WAIT,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
};

use crate::system;

/// No call or answer is longer; screenshots are the largest.
const MAX_LINE: u64 = 48 * 1024 * 1024;
const PIPE_BUSY: i32 = 231;

fn path(profile: &Path) -> String {
    let instance = system::instance_name(profile);
    format!(r"\\.\pipe\{instance}-agents")
}

struct Owned(HANDLE);
impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: opened by us, closed once.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// The Windows user a process runs as.
fn user_of(process: HANDLE) -> Result<String> {
    // SAFETY: valid out-pointers; the buffer is as large as Windows asked for
    // and aligned for the pointer TOKEN_USER starts with.
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(process, TOKEN_QUERY, &mut token)?;
        let token = Owned(token);
        let mut size = 0;
        let _ = GetTokenInformation(token.0, TokenUser, None, 0, &mut size);
        let mut buffer = vec![0usize; (size as usize).div_ceil(size_of::<usize>()).max(8)];
        let bytes = (buffer.len() * size_of::<usize>()) as u32;
        let to = buffer.as_mut_ptr().cast::<c_void>();
        GetTokenInformation(token.0, TokenUser, Some(to), bytes, &mut size)?;
        let user = &*buffer.as_ptr().cast::<TOKEN_USER>();
        let mut sid = PWSTR::null();
        ConvertSidToStringSidW(user.User.Sid, &mut sid)?;
        let text = sid.to_string().unwrap_or_default();
        LocalFree(Some(HLOCAL(sid.0.cast())));
        Ok(text)
    }
}

fn my_user() -> Result<String> {
    // SAFETY: a pseudo handle that needs no closing.
    user_of(unsafe { GetCurrentProcess() })
}

/// A new end of the pipe. The default permissions would let everyone read it.
fn listen(path: &HSTRING, first: bool) -> Result<File> {
    let rights = HSTRING::from(format!("D:P(A;;GA;;;{})", my_user()?));
    // SAFETY: strings and the descriptor outlive the call that uses them; the
    // new handle is owned by the returned file alone.
    unsafe {
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            &rights,
            SDDL_REVISION_1,
            &mut descriptor,
            None,
        )?;
        let security = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: false.into(),
        };
        // The first end fails if another program already took the name.
        let alone = if first {
            FILE_FLAG_FIRST_PIPE_INSTANCE
        } else {
            FILE_FLAGS_AND_ATTRIBUTES(0)
        };
        let pipe = CreateNamedPipeW(
            path,
            PIPE_ACCESS_DUPLEX | alone,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_UNLIMITED_INSTANCES,
            64 * 1024,
            64 * 1024,
            0,
            Some(&security),
        );
        let failed = GetLastError();
        LocalFree(Some(HLOCAL(descriptor.0)));
        if pipe.is_invalid() {
            return Err(failed.into());
        }
        Ok(File::from_raw_handle(pipe.0))
    }
}

/// Takes calls until dropped.
pub struct Server {
    stop: Arc<AtomicBool>,
    path: String,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // The listening thread is waiting for someone to connect.
        let _ = OpenOptions::new().read(true).write(true).open(&self.path);
    }
}

/// `call` gets each line, on a thread of its own, and returns where the answer
/// will come from; the second function hears about callers that went away.
pub fn serve(
    profile: &Path,
    call: impl Fn(String) -> (u64, Receiver<String>) + Send + Sync + 'static,
    gone: impl Fn(u64) + Send + Sync + 'static,
) -> Result<Server> {
    let path = path(profile);
    let name = HSTRING::from(&path);
    let mut next = listen(&name, true)?;
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = stop.clone();
    let handlers = Arc::new((call, gone));
    std::thread::spawn(move || loop {
        // SAFETY: the handle is open for as long as `next` lives.
        let connected = unsafe {
            ConnectNamedPipe(HANDLE(next.as_raw_handle()), None).is_ok()
                || GetLastError() == ERROR_PIPE_CONNECTED
        };
        if stopped.load(Ordering::SeqCst) {
            return;
        }
        let Ok(fresh) = listen(&name, false) else {
            return;
        };
        let pipe = std::mem::replace(&mut next, fresh);
        if connected {
            let handlers = handlers.clone();
            std::thread::spawn(move || {
                let _ = answer(pipe, &handlers.0, &handlers.1);
            });
        }
    });
    Ok(Server { stop, path })
}

fn answer(
    mut pipe: File,
    call: &impl Fn(String) -> (u64, Receiver<String>),
    gone: &impl Fn(u64),
) -> io::Result<()> {
    let line = read_line(&pipe)?;
    let (id, reply) = call(line);
    loop {
        match reply.recv_timeout(Duration::from_millis(500)) {
            Ok(text) => {
                pipe.write_all(text.as_bytes())?;
                pipe.write_all(b"\n")?;
                // Closing would throw away what has not been read yet.
                return pipe.sync_all();
            }
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
            Err(RecvTimeoutError::Timeout) => {
                // SAFETY: an open handle and no out-pointers.
                let here = unsafe {
                    PeekNamedPipe(HANDLE(pipe.as_raw_handle()), None, 0, None, None, None)
                };
                if here.is_err() {
                    gone(id);
                    return Ok(());
                }
            }
        }
    }
}

fn read_line(pipe: &File) -> io::Result<String> {
    let mut line = String::new();
    BufReader::new(pipe.take(MAX_LINE)).read_line(&mut line)?;
    if line.ends_with('\n') {
        Ok(line)
    } else {
        Err(io::ErrorKind::UnexpectedEof.into())
    }
}

/// One call to the browser. `NotFound` means none is listening.
pub fn ask(profile: &Path, line: &str) -> io::Result<String> {
    let path = path(profile);
    let mut tries = 0;
    let mut pipe = loop {
        let opened = OpenOptions::new()
            .read(true)
            .write(true)
            // Whoever is at the other end may not act as us.
            .custom_flags((SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION).0)
            .open(&path);
        match opened {
            Err(e) if e.raw_os_error() == Some(PIPE_BUSY) && tries < 100 => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(20));
            }
            other => break other?,
        }
    };
    if !same_user(&pipe) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "something that is not your Pluto is listening in its place",
        ));
    }
    pipe.write_all(line.as_bytes())?;
    pipe.write_all(b"\n")?;
    read_line(&pipe)
}

/// Start the browser. It outlives us, and must not hold our client's pipes open.
pub fn start_browser(profile: &Path) -> io::Result<()> {
    // SAFETY: our own standard handles.
    unsafe {
        for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            if let Ok(handle) = GetStdHandle(which) {
                let _ = SetHandleInformation(handle, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0));
            }
        }
    }
    const DETACHED: u32 = 0x8;
    const NEW_GROUP: u32 = 0x200;
    const LEAVE_JOB: u32 = 0x0100_0000;
    let start = |flags| {
        Command::new(std::env::current_exe()?)
            .env("PLUTO_DATA", profile)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(flags)
            .spawn()
            .map(drop)
    };
    // Not every client lets its programs leave its job.
    start(DETACHED | NEW_GROUP | LEAVE_JOB).or_else(|_| start(DETACHED | NEW_GROUP))
}

/// Another account on this PC could have created a pipe with our name.
fn same_user(pipe: &File) -> bool {
    let mut process = 0;
    // SAFETY: an open handle and a valid out-pointer.
    let user = unsafe {
        GetNamedPipeServerProcessId(HANDLE(pipe.as_raw_handle()), &mut process)
            .and_then(|()| OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process))
            .map(Owned)
            .and_then(|p| user_of(p.0))
    };
    matches!((user, my_user()), (Ok(a), Ok(b)) if a == b)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;

    #[test]
    fn calls_are_answered_until_the_server_goes() {
        let name = std::env::temp_dir().join(format!("PlutoTest-{}", std::process::id()));
        assert_eq!(ask(&name, "x").unwrap_err().kind(), io::ErrorKind::NotFound);
        let echo = |line: String| {
            let (tx, rx) = channel();
            tx.send(line.trim().to_uppercase()).unwrap();
            (1, rx)
        };
        let server = serve(&name, echo, |_| {}).unwrap();
        assert!(serve(&name, echo, |_| {}).is_err(), "the name is taken");
        let long = "a".repeat(300_000);
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| {
                    assert_eq!(ask(&name, &long).unwrap().trim(), long.to_uppercase());
                });
            }
        });
        drop(server);
        std::thread::sleep(Duration::from_millis(100));
        assert!(ask(&name, "x").is_err());
    }
}
