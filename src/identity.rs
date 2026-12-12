//! Make macOS treat rcal as the app asking for calendar access.
//!
//! By default macOS asks on behalf of whatever app launched rcal (Terminal,
//! iTerm, an editor, an agent...). If that app may not ask for calendar
//! access, macOS refuses without showing a prompt. So rcal starts a copy of
//! itself that "disclaims" its parent. The copy is then responsible for
//! itself, macOS prompts for "rcal", and the grant works from any terminal.

use std::ffi::{CString, OsStr};
use std::os::unix::ffi::OsStrExt;
use std::ptr;

use signal_hook::iterator::Signals;

const MARKER: &str = "RCAL_SELF_RESPONSIBLE";

unsafe extern "C" {
    // In libSystem. Not in Apple's public headers, but stable and widely used.
    fn responsibility_spawnattrs_setdisclaim(
        attrs: *mut libc::posix_spawnattr_t,
        disclaim: libc::c_int,
    ) -> libc::c_int;
}

/// Re-runs rcal as its own responsible process and returns its exit code.
/// Returns `None` if this already is that process, or if spawning failed
/// (then rcal just carries on in this process).
pub fn run_self_responsible() -> Option<i32> {
    if std::env::var_os(MARKER).is_some() {
        return None;
    }
    let exe = std::env::current_exe().ok()?;
    let exe_c = cstr(exe.as_os_str())?;

    let args: Vec<CString> = std::env::args_os()
        .map(|a| cstr(&a))
        .collect::<Option<_>>()?;
    let mut envs: Vec<CString> = std::env::vars_os()
        .map(|(k, v)| {
            let mut kv = k.as_bytes().to_vec();
            kv.push(b'=');
            kv.extend_from_slice(v.as_bytes());
            CString::new(kv).ok()
        })
        .collect::<Option<_>>()?;
    envs.push(CString::new(format!("{MARKER}=1")).ok()?);

    let mut argv: Vec<*mut libc::c_char> = args.iter().map(|a| a.as_ptr() as *mut _).collect();
    argv.push(ptr::null_mut());
    let mut envp: Vec<*mut libc::c_char> = envs.iter().map(|e| e.as_ptr() as *mut _).collect();
    envp.push(ptr::null_mut());

    unsafe {
        let mut attr: libc::posix_spawnattr_t = ptr::null_mut();
        if libc::posix_spawnattr_init(&mut attr) != 0 {
            return None;
        }
        let mut pid: libc::pid_t = 0;
        let ok = responsibility_spawnattrs_setdisclaim(&mut attr, 1) == 0
            && libc::posix_spawn(
                &mut pid,
                exe_c.as_ptr(),
                ptr::null(),
                &attr,
                argv.as_ptr(),
                envp.as_ptr(),
            ) == 0;
        libc::posix_spawnattr_destroy(&mut attr);
        if !ok {
            return None;
        }
        Some(wait_for_child(pid))
    }
}

fn wait_for_child(pid: libc::pid_t) -> i32 {
    // Terminal signals normally reach both processes; an agent might instead
    // signal only the launcher. Forward catchable termination signals to the
    // child as well. Keep its PID reserved until the forwarder is shut down.
    if let Ok(mut signals) = Signals::new([libc::SIGTERM, libc::SIGINT, libc::SIGHUP]) {
        let handle = signals.handle();
        std::thread::scope(|scope| {
            if let Ok(forwarder) = std::thread::Builder::new().spawn_scoped(scope, move || {
                for signal in signals.forever() {
                    unsafe { libc::kill(pid, signal) };
                }
            }) {
                let mut info = std::mem::MaybeUninit::<libc::siginfo_t>::uninit();
                while unsafe {
                    libc::waitid(
                        libc::P_PID,
                        pid as _,
                        info.as_mut_ptr(),
                        libc::WEXITED | libc::WNOWAIT,
                    )
                } == -1
                {
                    if std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
                        break;
                    }
                }
                handle.close();
                let _ = forwarder.join();
            }
        });
    }
    let mut status = 0;
    while unsafe { libc::waitpid(pid, &mut status, 0) } == -1 {
        if std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            return 1;
        }
    }
    if libc::WIFEXITED(status) {
        libc::WEXITSTATUS(status)
    } else {
        128 + libc::WTERMSIG(status)
    }
}

fn cstr(s: &OsStr) -> Option<CString> {
    CString::new(s.as_bytes()).ok()
}
