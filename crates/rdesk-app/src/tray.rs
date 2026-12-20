#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    ShowWindow,
    CopyId,
    Exit,
}

#[cfg(windows)]
mod win {
    use std::sync::mpsc;

    use windows::core::w;
    use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError, HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows::Win32::Graphics::Gdi::{CreateBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, HBITMAP};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Threading::CreateMutexW;
    use windows::Win32::UI::Shell::{
        NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
        DestroyIcon, DestroyMenu, DispatchMessageW, FindWindowW, GetCursorPos, GetMessageW,
        HICON, ICONINFO, IDI_APPLICATION, LoadIconW, MF_SEPARATOR, MF_STRING, MSG,
        PostQuitMessage, RegisterClassW, SetForegroundWindow, ShowWindow, SW_RESTORE, SW_SHOW,
        TPM_BOTTOMALIGN, TPM_LEFTALIGN, TrackPopupMenu, TranslateMessage, WINDOW_EX_STYLE,
        WM_COMMAND, WM_DESTROY, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_RBUTTONUP, WM_USER,
        WNDCLASSW, WS_OVERLAPPEDWINDOW,
    };

    use super::TrayAction;

    const WM_TRAYICON: u32 = WM_USER + 42;
    const CMD_SHOW: usize = 1001;
    const CMD_COPY_ID: usize = 1002;
    const CMD_EXIT: usize = 1003;

    pub struct SingleInstanceGuard(#[allow(dead_code)] windows::Win32::Foundation::HANDLE);

    pub fn try_acquire_single_instance() -> Option<SingleInstanceGuard> {
        unsafe {
            let handle = CreateMutexW(None, false, w!("Local\\DeskControlGuiSingleton")).ok()?;
            if GetLastError() == ERROR_ALREADY_EXISTS {
                let _ = windows::Win32::Foundation::CloseHandle(handle);
                restore_main_window();
                return None;
            }
            Some(SingleInstanceGuard(handle))
        }
    }

    pub fn try_acquire_service_instance() -> Option<SingleInstanceGuard> {
        try_acquire_named_instance(w!("Global\\DeskControlServiceSingleton"))
    }

    pub fn try_acquire_named_instance(name: windows::core::PCWSTR) -> Option<SingleInstanceGuard> {
        unsafe {
            let handle = CreateMutexW(None, false, name).ok()?;
            if GetLastError() == ERROR_ALREADY_EXISTS {
                let _ = windows::Win32::Foundation::CloseHandle(handle);
                return None;
            }
            Some(SingleInstanceGuard(handle))
        }
    }

    pub fn restore_main_window() {
        unsafe {
            if let Ok(hwnd) = FindWindowW(None, w!("DeskControl")) {
                if !hwnd.0.is_null() {
                    let _ = ShowWindow(hwnd, SW_SHOW);
                    let _ = ShowWindow(hwnd, SW_RESTORE);
                    let _ = SetForegroundWindow(hwnd);
                }
            }
        }
    }

    struct TrayThreadState {
        tx: mpsc::Sender<TrayAction>,
        wake_cb: std::sync::Arc<dyn Fn() + Send + Sync>,
    }

    fn create_hicon_from_png(png_bytes: &[u8]) -> Option<HICON> {
        let img = image::load_from_memory(png_bytes).ok()?.resize_exact(32, 32, image::imageops::FilterType::Lanczos3).to_rgba8();
        let (w, h) = img.dimensions();
        let mut bgra = Vec::with_capacity((w * h * 4) as usize);
        for px in img.pixels() {
            bgra.push(px[2]); // B
            bgra.push(px[1]); // G
            bgra.push(px[0]); // R
            bgra.push(px[3]); // A
        }
        unsafe {
            let hdc = CreateCompatibleDC(None);
            let hbm_color: HBITMAP = CreateBitmap(w as i32, h as i32, 1, 32, Some(bgra.as_ptr() as *const _));
            let mask_bytes = vec![0u8; ((w * h) / 8) as usize];
            let hbm_mask: HBITMAP = CreateBitmap(w as i32, h as i32, 1, 1, Some(mask_bytes.as_ptr() as *const _));
            let info = ICONINFO {
                fIcon: true.into(),
                xHotspot: 0,
                yHotspot: 0,
                hbmMask: hbm_mask,
                hbmColor: hbm_color,
            };
            let icon = CreateIconIndirect(&info).ok();
            let _ = DeleteObject(hbm_color);
            let _ = DeleteObject(hbm_mask);
            let _ = DeleteDC(hdc);
            icon
        }
    }

    unsafe extern "system" fn tray_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let state_ptr = windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(
            hwnd,
            windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
        ) as *mut TrayThreadState;

        match msg {
            WM_TRAYICON => {
                let ev = (lparam.0 as u32) & 0xFFFF;
                if ev == WM_LBUTTONUP || ev == WM_LBUTTONDBLCLK {
                    restore_main_window();
                    if !state_ptr.is_null() {
                        let st = &*state_ptr;
                        let _ = st.tx.send(TrayAction::ShowWindow);
                        (st.wake_cb)();
                    }
                } else if ev == WM_RBUTTONUP {
                    if let Ok(menu) = CreatePopupMenu() {
                        let _ = AppendMenuW(menu, MF_STRING, CMD_SHOW, w!("Open DeskControl"));
                        let _ = AppendMenuW(menu, MF_STRING, CMD_COPY_ID, w!("Copy DeskControl ID"));
                        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
                        let _ = AppendMenuW(menu, MF_STRING, CMD_EXIT, w!("Exit DeskControl"));
                        let mut pt = POINT::default();
                        let _ = GetCursorPos(&mut pt);
                        let _ = SetForegroundWindow(hwnd);
                        let _ = TrackPopupMenu(menu, TPM_LEFTALIGN | TPM_BOTTOMALIGN, pt.x, pt.y, 0, hwnd, None);
                        let _ = DestroyMenu(menu);
                    }
                }
                LRESULT(0)
            }
            WM_COMMAND => {
                let cmd = wparam.0 & 0xFFFF;
                if !state_ptr.is_null() {
                    let st = &*state_ptr;
                    match cmd {
                        CMD_SHOW => {
                            restore_main_window();
                            let _ = st.tx.send(TrayAction::ShowWindow);
                            (st.wake_cb)();
                        }
                        CMD_COPY_ID => {
                            let _ = st.tx.send(TrayAction::CopyId);
                            (st.wake_cb)();
                        }
                        CMD_EXIT => {
                            let _ = st.tx.send(TrayAction::Exit);
                            (st.wake_cb)();
                        }
                        _ => {}
                    }
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }

    pub fn spawn_tray(
        png_bytes: &'static [u8],
        wake_cb: std::sync::Arc<dyn Fn() + Send + Sync>,
    ) -> mpsc::Receiver<TrayAction> {
        let (tx, rx) = mpsc::channel::<TrayAction>();
        std::thread::Builder::new()
            .name("deskcontrol-tray".into())
            .spawn(move || unsafe {
                let hinstance: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
                let class_name = w!("DeskControlTrayHiddenWnd");
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(tray_wnd_proc),
                    hInstance: hinstance,
                    lpszClassName: class_name,
                    ..Default::default()
                };
                let _ = RegisterClassW(&wc);
                let hwnd = match CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    class_name,
                    w!("DeskControlTray"),
                    WS_OVERLAPPEDWINDOW,
                    0,
                    0,
                    0,
                    0,
                    None,
                    None,
                    hinstance,
                    None,
                ) {
                    Ok(h) => h,
                    Err(_) => return,
                };

                let boxed = Box::new(TrayThreadState { tx, wake_cb });
                let raw_ptr = Box::into_raw(boxed);
                windows::Win32::UI::WindowsAndMessaging::SetWindowLongPtrW(
                    hwnd,
                    windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
                    raw_ptr as isize,
                );

                let custom_icon = create_hicon_from_png(png_bytes);
                let hicon = custom_icon.unwrap_or_else(|| LoadIconW(None, IDI_APPLICATION).unwrap_or_default());

                let mut nid = NOTIFYICONDATAW {
                    cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                    hWnd: hwnd,
                    uID: 1,
                    uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
                    uCallbackMessage: WM_TRAYICON,
                    hIcon: hicon,
                    ..Default::default()
                };
                let tip = "DeskControl - Encrypted Remote Desktop";
                for (i, ch) in tip.encode_utf16().take(nid.szTip.len() - 1).enumerate() {
                    nid.szTip[i] = ch;
                }
                let _ = Shell_NotifyIconW(NIM_ADD, &nid);

                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }

                let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
                if let Some(icon) = custom_icon {
                    let _ = DestroyIcon(icon);
                }
                drop(Box::from_raw(raw_ptr));
            })
            .ok();
        rx
    }
}

#[cfg(windows)]
pub use win::{
    restore_main_window, spawn_tray, try_acquire_named_instance, try_acquire_service_instance,
    try_acquire_single_instance,
};

#[cfg(not(windows))]
pub struct SingleInstanceGuard;

#[cfg(not(windows))]
pub fn try_acquire_single_instance() -> Option<SingleInstanceGuard> {
    Some(SingleInstanceGuard)
}

#[cfg(not(windows))]
pub fn try_acquire_service_instance() -> Option<SingleInstanceGuard> {
    Some(SingleInstanceGuard)
}

#[cfg(not(windows))]
pub fn restore_main_window() {}

#[cfg(not(windows))]
pub fn spawn_tray(
    _png_bytes: &'static [u8],
    _wake_cb: std::sync::Arc<dyn Fn() + Send + Sync>,
) -> std::sync::mpsc::Receiver<TrayAction> {
    let (_tx, rx) = std::sync::mpsc::channel();
    rx
}
