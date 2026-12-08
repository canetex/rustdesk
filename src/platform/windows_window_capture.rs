use base::message_proto::WindowInfo;
use std::{mem, ptr::null_mut};
use winapi::{
    shared::{
        minwindef::{BOOL, DWORD, FALSE, LPARAM, TRUE},
        windef::{HWND, RECT},
    },
    um::{
        dwmapi::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS},
        processthreadsapi::GetCurrentThreadId,
        winuser::{
            AttachThreadInput, BringWindowToTop, EnumWindows, GetAncestor, GetForegroundWindow,
            GetWindow, GetWindowLongW, GetWindowTextLengthW, GetWindowTextW,
            GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, SetForegroundWindow,
            ShowWindowAsync, GA_ROOTOWNER, GWL_EXSTYLE, GW_OWNER, SW_RESTORE, WS_EX_APPWINDOW,
            WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
        },
    },
};

fn to_hwnd(id: u64) -> HWND {
    id as usize as HWND
}

fn window_pid(hwnd: HWND) -> DWORD {
    let mut pid: DWORD = 0;
    unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    pid
}

fn is_cloaked(hwnd: HWND) -> bool {
    let mut cloaked: DWORD = 0;
    let hr = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut DWORD as _,
            mem::size_of::<DWORD>() as _,
        )
    };
    hr == 0 && cloaked != 0
}

fn window_title(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; len as usize + 1];
        let len = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as _);
        if len <= 0 {
            return String::new();
        }
        String::from_utf16_lossy(&buf[..len as usize])
    }
}

// The same rules the taskbar and Alt+Tab use, so the list matches what the user sees there.
fn is_app_window(hwnd: HWND) -> bool {
    unsafe {
        if IsWindowVisible(hwnd) == FALSE || is_cloaked(hwnd) {
            return false;
        }
        let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as DWORD;
        if ex_style & WS_EX_APPWINDOW == 0 {
            if !GetWindow(hwnd, GW_OWNER).is_null() {
                return false;
            }
            if ex_style & (WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE) != 0 {
                return false;
            }
        }
    }
    !window_title(hwnd).is_empty()
}

fn process_name(pid: DWORD) -> String {
    super::windows::get_process_executable_path(pid)
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_default()
}

pub fn list_windows() -> Vec<WindowInfo> {
    unsafe extern "system" fn enum_window(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let list = &mut *(lparam as *mut Vec<HWND>);
        if is_app_window(hwnd) {
            list.push(hwnd);
        }
        TRUE
    }
    let mut hwnds: Vec<HWND> = Vec::new();
    unsafe {
        EnumWindows(Some(enum_window), &mut hwnds as *mut Vec<HWND> as LPARAM);
    }
    let own_pid = std::process::id();
    hwnds
        .into_iter()
        .filter_map(|hwnd| {
            let pid = window_pid(hwnd);
            if pid == own_pid {
                return None;
            }
            Some(WindowInfo {
                id: hwnd as usize as u64,
                title: window_title(hwnd),
                process_name: process_name(pid),
                minimized: unsafe { IsIconic(hwnd) } != FALSE,
                ..Default::default()
            })
        })
        .collect()
}

pub fn is_valid_window(id: u64) -> bool {
    id != 0 && unsafe { IsWindow(to_hwnd(id)) } != FALSE
}

pub fn is_minimized(id: u64) -> bool {
    unsafe { IsIconic(to_hwnd(id)) != FALSE }
}

// Visible bounds in physical desktop pixels, without the invisible resize borders that
// GetWindowRect includes on Windows 10 and later.
pub fn window_rect(id: u64) -> Option<(i32, i32, i32, i32)> {
    let hwnd = to_hwnd(id);
    let mut rect: RECT = unsafe { mem::zeroed() };
    let hr = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut rect as *mut RECT as _,
            mem::size_of::<RECT>() as _,
        )
    };
    if hr != 0 || rect.right <= rect.left || rect.bottom <= rect.top {
        return None;
    }
    Some((rect.left, rect.top, rect.right, rect.bottom))
}

// Dialogs and menus of the selected application count as the window, so typing into an
// "open file" dialog it raised still works.
pub fn is_foreground(id: u64) -> bool {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_null() {
            return false;
        }
        let hwnd = to_hwnd(id);
        fg == hwnd || GetAncestor(fg, GA_ROOTOWNER) == hwnd || window_pid(fg) == window_pid(hwnd)
    }
}

pub fn restore_and_focus(id: u64) {
    if !is_valid_window(id) {
        return;
    }
    let hwnd = to_hwnd(id);
    unsafe {
        if IsIconic(hwnd) != FALSE {
            ShowWindowAsync(hwnd, SW_RESTORE);
        }
        if SetForegroundWindow(hwnd) != FALSE && GetForegroundWindow() == hwnd {
            return;
        }
        // Windows refuses to hand the foreground to another process unless the caller is
        // attached to the input queue of the current foreground window.
        let fg = GetForegroundWindow();
        let fg_thread = if fg.is_null() {
            0
        } else {
            GetWindowThreadProcessId(fg, null_mut())
        };
        let cur_thread = GetCurrentThreadId();
        let attached = fg_thread != 0
            && fg_thread != cur_thread
            && AttachThreadInput(cur_thread, fg_thread, TRUE) != FALSE;
        BringWindowToTop(hwnd);
        SetForegroundWindow(hwnd);
        if attached {
            AttachThreadInput(cur_thread, fg_thread, FALSE);
        }
    }
}
