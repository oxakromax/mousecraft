//! Who owns the foreground window.

use mousecraft_core::AppInfo;
use windows_sys::Win32::Foundation::{CloseHandle, HWND};
use windows_sys::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, GetWindowTextW, GetWindowThreadProcessId,
};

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
    fn own_process_path_is_readable() {
        let path = image_path(std::process::id()).unwrap();
        assert!(path.to_lowercase().ends_with(".exe"), "{path}");
    }
}
