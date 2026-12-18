//! Who owns the foreground window.

use std::ptr::null_mut;

use mousecraft_core::AppInfo;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HWND};
use windows_sys::Win32::Security::{
    GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TOKEN_MANDATORY_LABEL,
    TOKEN_QUERY, TokenIntegrityLevel,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, GetWindowTextW, GetWindowThreadProcessId,
};

use super::health::{self, Focus};

pub(super) fn app_info(window: HWND) -> AppInfo {
    let mut class = [0u16; 257];
    // SAFETY: the length passed is the buffer's.
    let length = unsafe { GetClassNameW(window, class.as_mut_ptr(), class.len() as i32) };
    let class = text(&class, length);

    let mut title = [0u16; 512];
    // SAFETY: as above.
    let length = unsafe { GetWindowTextW(window, title.as_mut_ptr(), title.len() as i32) };
    let title = text(&title, length);

    let mut pid = 0;
    // SAFETY: `pid` is a valid out pointer.
    unsafe { GetWindowThreadProcessId(window, &mut pid) };

    compose(image_path(pid), class, title)
}

/// The process that owns `window`; 0 when the window is gone.
pub(super) fn process_of(window: HWND) -> u32 {
    let mut pid = 0;
    // SAFETY: `pid` is a valid out pointer; a bad window leaves it 0.
    unsafe { GetWindowThreadProcessId(window, &mut pid) };
    pid
}

/// Whether we can see the input of `window` and inject into it.
pub(super) fn focus(window: HWND) -> Focus {
    let pid = process_of(window);
    // SAFETY: the handle is checked and closed.
    let target = unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            None
        } else {
            let level = integrity_level(process);
            CloseHandle(process);
            level
        }
    };
    // SAFETY: the pseudo handle of this process needs no closing.
    let own = integrity_level(unsafe { GetCurrentProcess() });
    health::focus(pid, target, own)
}

/// The mandatory integrity RID of `process`.
fn integrity_level(process: HANDLE) -> Option<u32> {
    let mut token = null_mut();
    // SAFETY: `token` is a valid out pointer.
    if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) } == 0 {
        return None;
    }
    // Holds a TOKEN_MANDATORY_LABEL followed by its SID, suitably aligned.
    let mut buffer = [0u64; 32];
    let mut length = 0;
    // SAFETY: the size passed is the buffer's; the SID pointer read back points
    // into the buffer, and the last sub-authority of a label SID is the level.
    unsafe {
        let ok = GetTokenInformation(
            token,
            TokenIntegrityLevel,
            buffer.as_mut_ptr().cast(),
            size_of_val(&buffer) as u32,
            &mut length,
        );
        CloseHandle(token);
        if ok == 0 {
            return None;
        }
        let sid = (*buffer.as_ptr().cast::<TOKEN_MANDATORY_LABEL>()).Label.Sid;
        let count = *GetSidSubAuthorityCount(sid);
        let last = u32::from(count).checked_sub(1)?;
        Some(*GetSidSubAuthority(sid, last))
    }
}

fn text(buffer: &[u16], length: i32) -> Option<String> {
    let length = usize::try_from(length).unwrap_or(0).min(buffer.len());
    (length > 0).then(|| String::from_utf16_lossy(&buffer[..length]))
}

/// Full path of a process executable; `None` when Windows will not tell us.
fn image_path(pid: u32) -> Option<String> {
    // SAFETY: the handle is checked and closed; the buffer length is passed in.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return None;
        }
        let mut path = vec![0u16; 32_768];
        let mut length = path.len() as u32;
        let ok =
            QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, path.as_mut_ptr(), &mut length);
        CloseHandle(process);
        (ok != 0).then(|| String::from_utf16_lossy(&path[..length as usize]))
    }
}

/// Elevated windows may hide their process; the window class stands in then.
fn compose(path: Option<String>, class: Option<String>, title: Option<String>) -> AppInfo {
    let process_name = path
        .as_deref()
        .and_then(|path| path.rsplit(['\\', '/']).next())
        .map(str::to_owned)
        .or_else(|| class.clone())
        .unwrap_or_default();
    AppInfo {
        process_name,
        window_class: class,
        title,
    }
}

#[cfg(test)]
mod tests {
    use std::ptr::null;

    use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow};

    use super::*;

    #[test]
    fn process_name_is_the_file_name_or_the_class() {
        let named = compose(
            Some(r"C:\Program Files\Mozilla Firefox\firefox.exe".into()),
            Some("MozillaWindowClass".into()),
            None,
        );
        assert_eq!(named.process_name, "firefox.exe");
        assert_eq!(named.window_class.as_deref(), Some("MozillaWindowClass"));
        let hidden = compose(None, Some("ConsoleWindowClass".into()), None);
        assert_eq!(hidden.process_name, "ConsoleWindowClass");
    }

    #[test]
    fn a_window_of_our_own_is_reachable() {
        assert_eq!(focus(null_mut()), Focus::Gone);
        let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
        // SAFETY: a system class; the window is destroyed below.
        unsafe {
            let window = CreateWindowExW(
                0,
                class.as_ptr(),
                null(),
                0,
                0,
                0,
                0,
                0,
                null_mut(),
                null_mut(),
                null_mut(),
                null(),
            );
            assert!(!window.is_null());
            assert_eq!(focus(window), Focus::Reachable);
            DestroyWindow(window);
        }
    }

    #[test]
    fn own_process_path_is_readable() {
        let path = image_path(std::process::id()).unwrap();
        assert!(path.to_lowercase().ends_with(".exe"), "{path}");
    }
}
