//! Windows release builds are a GUI-subsystem program (`windows_subsystem` in
//! `main.rs`): started from a console they have no stdout or stderr, so
//! `--help`, `--version` and usage errors would print nowhere.
//!
//! [`attach`] joins the parent's console and, when the standard handles are
//! not already redirected, points them at it. Limit that stays: `cmd.exe` and
//! PowerShell do not wait for a GUI program, so the prompt comes back before
//! the text and the text lands after it; `teskad --help | more` and
//! `teskad --help > file` (redirected handles) behave. Fixing it for good needs
//! a console-subsystem companion executable, which is out of scope here.
//! Elsewhere this does nothing.

#[cfg(not(windows))]
pub(super) fn attach() {}

#[cfg(windows)]
pub(super) fn attach() {
    use std::os::windows::io::IntoRawHandle;

    type Handle = *mut core::ffi::c_void;
    const ATTACH_PARENT_PROCESS: u32 = u32::MAX;
    const STD_OUTPUT_HANDLE: u32 = -11i32 as u32;
    const STD_ERROR_HANDLE: u32 = -12i32 as u32;
    const INVALID_HANDLE_VALUE: Handle = -1isize as Handle;

    unsafe extern "system" {
        fn AttachConsole(process_id: u32) -> i32;
        fn GetStdHandle(which: u32) -> Handle;
        fn SetStdHandle(which: u32, handle: Handle) -> i32;
    }

    // No parent console (started from the Start menu): nothing to show on.
    // Already attached (a debug build is a console program): harmless failure.
    // SAFETY: plain Win32 calls with valid constants.
    if unsafe { AttachConsole(ATTACH_PARENT_PROCESS) } == 0 {
        return;
    }
    for which in [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // SAFETY: as above.
        let current = unsafe { GetStdHandle(which) };
        // A handle the parent redirected (pipe, file) is kept.
        if !current.is_null() && current != INVALID_HANDLE_VALUE {
            continue;
        }
        if let Ok(console) = std::fs::OpenOptions::new().write(true).open("CONOUT$") {
            // The handle stays open for the life of the process, on purpose.
            // SAFETY: the handle is valid and owned by nobody else.
            unsafe { SetStdHandle(which, console.into_raw_handle()) };
        }
    }
}
