//! Restarting the PC the careful way.
//!
//! `shutdown /r /t 30` looks like the obvious route, but Microsoft documents
//! that a timeout above zero implies `/f`, which closes running apps without
//! warning and loses unsaved work. The API call below asks for no force: apps
//! with unsaved changes make Windows show its own prompt, and the user keeps
//! control. The countdown it shows can be cancelled until it ends.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;

use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HANDLE, LUID};
use windows_sys::Win32::Security::{
    AdjustTokenPrivileges, LookupPrivilegeValueW, LUID_AND_ATTRIBUTES, SE_PRIVILEGE_ENABLED,
    SE_SHUTDOWN_NAME, TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
};
use windows_sys::Win32::System::Shutdown::{
    AbortSystemShutdownW, InitiateSystemShutdownExW, SHTDN_REASON_FLAG_PLANNED,
    SHTDN_REASON_MAJOR_APPLICATION, SHTDN_REASON_MINOR_MAINTENANCE,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

/// Shortest and longest countdown the window may ask for, in seconds.
pub const MIN_DELAY: u32 = 15;
pub const MAX_DELAY: u32 = 300;

/// A planned application maintenance restart, so the event log says why.
const REASON: u32 =
    SHTDN_REASON_MAJOR_APPLICATION | SHTDN_REASON_MINOR_MAINTENANCE | SHTDN_REASON_FLAG_PLANNED;

pub const MESSAGE: &str =
    "ShaderSweep is restarting Windows to finish removing files the display driver was holding open.";

pub fn clamp_delay(seconds: u32) -> u32 {
    seconds.clamp(MIN_DELAY, MAX_DELAY)
}

fn wide(text: &str) -> Vec<u16> {
    OsStr::new(text)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// Runs `call` with the shutdown privilege turned on, then puts the privilege
/// back as it was. Administrators hold it, but it starts disabled in the
/// token, and leaving it enabled afterwards would widen what the rest of the
/// process can do for no reason.
fn with_shutdown_privilege<T>(call: impl FnOnce() -> T) -> Result<T, String> {
    // SAFETY: `token` is only used between a successful `OpenProcessToken`
    // and the `CloseHandle` on every path below. `privileges` and `previous`
    // are fully initialised records that outlive the calls using them, and
    // `previous` is passed with its real size.
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
            &mut token,
        ) == 0
        {
            return Err("Could not read the process token.".into());
        }

        let mut luid = LUID {
            LowPart: 0,
            HighPart: 0,
        };
        if LookupPrivilegeValueW(std::ptr::null(), SE_SHUTDOWN_NAME, &mut luid) == 0 {
            CloseHandle(token);
            return Err("Could not find the shutdown privilege.".into());
        }

        let privileges = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [LUID_AND_ATTRIBUTES {
                Luid: luid,
                Attributes: SE_PRIVILEGE_ENABLED,
            }],
        };
        let mut previous = TOKEN_PRIVILEGES {
            PrivilegeCount: 0,
            Privileges: [LUID_AND_ATTRIBUTES {
                Luid: LUID {
                    LowPart: 0,
                    HighPart: 0,
                },
                Attributes: 0,
            }],
        };
        let mut previous_len = 0u32;
        let adjusted = AdjustTokenPrivileges(
            token,
            0,
            &privileges,
            std::mem::size_of::<TOKEN_PRIVILEGES>() as u32,
            &mut previous,
            &mut previous_len,
        );
        // AdjustTokenPrivileges can succeed without granting everything, so
        // the last error is the real answer.
        let granted = adjusted != 0 && GetLastError() == 0;

        let outcome = if granted {
            Ok(call())
        } else {
            Err("Windows did not allow this app to restart the PC.".into())
        };

        // `previous` lists only what the first call changed, so restoring it
        // is a no op when the privilege was already on. A failed restore
        // cannot be acted on here, and the call itself has already happened.
        if adjusted != 0 {
            AdjustTokenPrivileges(
                token,
                0,
                &previous,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
        }
        CloseHandle(token);
        outcome
    }
}

/// Starts a restart countdown. Running apps are never forced closed.
pub fn request_restart(delay_seconds: u32) -> Result<(), String> {
    let message = wide(MESSAGE);
    // The last error is read inside the call, before the privilege restore
    // can overwrite it.
    let (ok, error) = with_shutdown_privilege(|| {
        // SAFETY: `message` is nul terminated and outlives the call. A null
        // machine name means this computer. GetLastError only reads the
        // thread's last error.
        unsafe {
            let ok = InitiateSystemShutdownExW(
                std::ptr::null(),
                message.as_ptr(),
                clamp_delay(delay_seconds),
                0, // do not force apps with unsaved changes closed
                1, // restart rather than power off
                REASON,
            );
            (ok, GetLastError())
        }
    })?;

    if ok != 0 {
        return Ok(());
    }
    match error {
        1115 => Err("Windows is already shutting down.".into()),
        code => Err(format!("Windows refused the restart (error {code}).")),
    }
}

/// Cancels a restart countdown that has not finished.
pub fn cancel_restart() -> Result<(), String> {
    // SAFETY: a null machine name means this computer.
    let ok = with_shutdown_privilege(|| unsafe { AbortSystemShutdownW(std::ptr::null()) })?;
    if ok != 0 {
        Ok(())
    } else {
        Err("There is no restart to cancel, or it has already begun.".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_countdown_stays_within_sane_limits() {
        assert_eq!(clamp_delay(0), MIN_DELAY);
        assert_eq!(clamp_delay(60), 60);
        assert_eq!(clamp_delay(100_000), MAX_DELAY);
    }

    #[test]
    fn the_reason_is_a_planned_application_restart() {
        assert_ne!(REASON & SHTDN_REASON_FLAG_PLANNED, 0);
        assert_eq!(REASON & 0x00ff_0000, SHTDN_REASON_MAJOR_APPLICATION);
    }

    /// Starts a ten minute countdown and cancels it straight away. It shows
    /// Windows' restart dialog for a moment, so it only runs on request:
    /// cargo test -- --ignored restart_can_be_scheduled_and_cancelled
    #[test]
    #[ignore]
    fn restart_can_be_scheduled_and_cancelled() {
        request_restart(MAX_DELAY).expect("the restart should be accepted");
        cancel_restart().expect("the countdown should cancel");
    }
}
