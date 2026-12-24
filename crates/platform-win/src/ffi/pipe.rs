//! The daemon's named pipe: only this user may open it (its DACL names
//! only the user's SID), and each end checks who runs the other, as the
//! Unix socket checks uids. A pipe of the same name made first by anyone
//! else is refused: the daemon will not start on it, and the bridge will
//! not talk to it. The bridge opens it anonymously, so a server that is
//! not the daemon learns nothing of the user by impersonating it before
//! the bridge checks who serves the pipe.

#![allow(unsafe_code)]

use std::io;
use std::os::windows::io::AsRawHandle;

use tokio::net::windows::named_pipe::{
    ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions,
};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_CANT_OPEN_ANONYMOUS, ERROR_PIPE_BUSY, HANDLE, HLOCAL, LocalFree,
};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{
    GetTokenInformation, PSECURITY_DESCRIPTOR, RevertToSelf, SECURITY_ATTRIBUTES,
    SECURITY_IMPERSONATION_LEVEL, TOKEN_QUERY, TOKEN_USER, TokenImpersonationLevel, TokenUser,
};
use windows::Win32::System::Pipes::{
    GetNamedPipeClientProcessId, GetNamedPipeServerProcessId, ImpersonateNamedPipeClient,
    WaitNamedPipeW,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, OpenProcess, OpenProcessToken, OpenThreadToken,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::core::{HSTRING, PWSTR};

/// How long to wait for a free instance when every one is busy, in ms.
const BUSY_WAIT_MS: u32 = 5_000;

/// `SECURITY_ANONYMOUS` (`SecurityAnonymous << 16`): the server may not
/// identify the client, let alone act as it. (Tokio adds
/// `SECURITY_SQOS_PRESENT`, without which the level is not applied.)
const SECURITY_ANONYMOUS: u32 = 0;

fn other(what: &'static str) -> impl Fn(windows_core::Error) -> io::Error {
    move |e| io::Error::other(format!("{what}: {}", e.message()))
}

/// The SID (`S-1-5-21-…`) of the user a process runs as.
fn token_sid(process: HANDLE) -> io::Result<String> {
    // SAFETY: the token is read into a buffer of the size Windows asks
    // for, aligned for TOKEN_USER (u64 words), then closed; the SID string
    // Windows allocates is copied and freed with LocalFree.
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(process, TOKEN_QUERY, &mut token).map_err(other("a process token"))?;
        let mut len = 0u32;
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut len);
        let mut buf = vec![0u64; (len as usize).div_ceil(8).max(1)];
        let got = GetTokenInformation(
            token,
            TokenUser,
            Some(buf.as_mut_ptr().cast()),
            (buf.len() * 8) as u32,
            &mut len,
        );
        let _ = CloseHandle(token);
        got.map_err(other("a token's user"))?;
        let user = &*buf.as_ptr().cast::<TOKEN_USER>();
        let mut s = PWSTR::null();
        ConvertSidToStringSidW(user.User.Sid, &mut s).map_err(other("a user's SID"))?;
        let sid = s.to_string().map_err(|e| io::Error::other(e.to_string()));
        let _ = LocalFree(Some(HLOCAL(s.0.cast())));
        sid
    }
}

/// The SID of the user this process runs as.
pub fn user_sid() -> io::Result<String> {
    // SAFETY: this process's pseudo-handle, which needs no closing.
    token_sid(unsafe { GetCurrentProcess() })
}

fn process_sid(pid: u32) -> io::Result<String> {
    // SAFETY: a query-only handle, closed after use.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)
            .map_err(other("the process at the pipe's other end"))?;
        let sid = token_sid(h);
        let _ = CloseHandle(h);
        sid
    }
}

/// A new instance of the pipe `name` that only `sid` may open. `first`:
/// fail if the pipe exists already (someone else holds the name).
pub fn create(name: &str, sid: &str, first: bool) -> io::Result<NamedPipeServer> {
    // A protected DACL: everything for the user, nothing for anyone else.
    let sddl = HSTRING::from(format!("D:P(A;;GA;;;{sid})"));
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: the descriptor Windows allocates is alive while the pipe is
    // made (Windows copies it) and freed after; the attributes point at it
    // only for that call.
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(&sddl, SDDL_REVISION_1, &mut sd, None)
            .map_err(other("the pipe's security"))?;
        let mut sa = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd.0,
            bInheritHandle: false.into(),
        };
        let pipe = ServerOptions::new()
            .first_pipe_instance(first)
            .reject_remote_clients(true)
            .create_with_security_attributes_raw(
                name,
                (&mut sa as *mut SECURITY_ATTRIBUTES).cast(),
            );
        let _ = LocalFree(Some(HLOCAL(sd.0)));
        pipe
    }
}

/// The SID of the process connected to the daemon's end.
pub fn client_sid(pipe: &NamedPipeServer) -> io::Result<String> {
    let mut pid = 0u32;
    // SAFETY: a query on the pipe's handle, open while `pipe` is borrowed.
    unsafe { GetNamedPipeClientProcessId(HANDLE(pipe.as_raw_handle()), &mut pid) }
        .map_err(other("the pipe's client"))?;
    process_sid(pid)
}

/// The SID of the process serving the pipe the bridge opened.
pub fn server_sid(pipe: &NamedPipeClient) -> io::Result<String> {
    let mut pid = 0u32;
    // SAFETY: a query on the pipe's handle, open while `pipe` is borrowed.
    unsafe { GetNamedPipeServerProcessId(HANDLE(pipe.as_raw_handle()), &mut pid) }
        .map_err(other("the pipe's server"))?;
    process_sid(pid)
}

/// Open the pipe `name`. When every instance is busy, Windows' own wait
/// for one (on a thread of its own) decides when to try again.
pub async fn open(name: &str) -> io::Result<NamedPipeClient> {
    let busy = || io::Error::new(io::ErrorKind::TimedOut, "the deskmage daemon is busy");
    for _ in 0..8 {
        match ClientOptions::new()
            .security_qos_flags(SECURITY_ANONYMOUS)
            .open(name)
        {
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY.0 as i32) => {
                let (tx, rx) = tokio::sync::oneshot::channel();
                let wide = HSTRING::from(name);
                std::thread::Builder::new()
                    .name("deskmage-pipe-wait".into())
                    .spawn(move || {
                        // SAFETY: a NUL-terminated name alive for the call.
                        let free = unsafe { WaitNamedPipeW(&wide, BUSY_WAIT_MS) }.as_bool();
                        let _ = tx.send(free);
                    })?;
                if !rx.await.unwrap_or(false) {
                    return Err(busy());
                }
            }
            opened => return opened,
        }
    }
    Err(busy())
}

/// Whether the client of `pipe` lets its server learn who it is: the
/// server acts as the client of the last message read (for a moment, on
/// this thread) and asks for that identity. For tests of the bridge's
/// anonymity: `Ok(false)` is what a server gets from it.
#[doc(hidden)]
pub fn client_identifiable(pipe: &NamedPipeServer) -> io::Result<bool> {
    // SAFETY: the impersonation is this thread's and ends before the
    // function returns (RevertToSelf, whatever happened); the token opened
    // is closed after it is read into a value of its own size.
    unsafe {
        ImpersonateNamedPipeClient(HANDLE(pipe.as_raw_handle()))
            .map_err(other("acting as the pipe's client"))?;
        let mut token = HANDLE::default();
        let opened = OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, true, &mut token);
        RevertToSelf().map_err(other("ending the pipe client's impersonation"))?;
        match opened {
            Err(e) if e.code() == ERROR_CANT_OPEN_ANONYMOUS.to_hresult() => return Ok(false),
            Err(e) => return Err(other("the pipe client's token")(e)),
            Ok(()) => {}
        }
        let mut level = SECURITY_IMPERSONATION_LEVEL::default();
        let mut len = 0u32;
        let got = GetTokenInformation(
            token,
            TokenImpersonationLevel,
            Some((&mut level as *mut SECURITY_IMPERSONATION_LEVEL).cast()),
            size_of::<SECURITY_IMPERSONATION_LEVEL>() as u32,
            &mut len,
        );
        let _ = CloseHandle(token);
        got.map_err(other("the pipe client's impersonation level"))?;
        // SecurityAnonymous is 0; Identification and above name the user.
        Ok(level.0 > 0)
    }
}
