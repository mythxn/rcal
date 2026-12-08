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

    let args: Vec<CString> = std::env::args_os().map(|a| cstr(&a)).collect::<Option<_>>()?;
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
            && libc::posix_spawn(&mut pid, exe_c.as_ptr(), ptr::null(), &attr, argv.as_ptr(), envp.as_ptr()) == 0;
        libc::posix_spawnattr_destroy(&mut attr);
        if !ok {
            return None;
        }

        // The child shares our terminal and process group, so Ctrl-C reaches
        // it directly; we just wait and pass its result on.
        let mut status = 0;
        while libc::waitpid(pid, &mut status, 0) == -1 {
            if std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
                return Some(1);
            }
        }
        Some(if libc::WIFEXITED(status) {
            libc::WEXITSTATUS(status)
        } else {
            128 + libc::WTERMSIG(status)
        })
    }
}

fn cstr(s: &OsStr) -> Option<CString> {
    CString::new(s.as_bytes()).ok()
}
