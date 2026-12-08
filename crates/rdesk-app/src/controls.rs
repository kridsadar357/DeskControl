use anyhow::Result;

#[cfg(windows)]
mod win_impl {
    use super::*;
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };
    use windows::core::{w, PWSTR};
    use windows::Win32::Foundation::{BOOL, HWND, LPARAM, LUID, WPARAM};
    use windows::Win32::Graphics::Gdi::GetStockObject;
    use windows::Win32::Graphics::Gdi::{BLACK_BRUSH, HBRUSH};
    use windows::Win32::Security::{
        AdjustTokenPrivileges, LookupPrivilegeValueW, SE_PRIVILEGE_ENABLED, SE_SHUTDOWN_NAME,
        TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Shutdown::{
        InitiateSystemShutdownExW, LockWorkStation, SHTDN_REASON_FLAG_PLANNED,
        SHTDN_REASON_MAJOR_OTHER,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    use windows::Win32::UI::Input::KeyboardAndMouse::BlockInput;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetSystemMetrics,
        PeekMessageW, PostMessageW, PostQuitMessage, RegisterClassW, SendMessageTimeoutW,
        SetWindowDisplayAffinity, ShowWindow, TranslateMessage, HWND_BROADCAST, HWND_TOPMOST,
        MSG, PM_REMOVE, SC_MONITORPOWER, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
        SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SMTO_ABORTIFHUNG, SW_SHOW, WDA_EXCLUDEFROMCAPTURE,
        WM_CLOSE, WM_DESTROY, WM_SYSCOMMAND, WNDCLASSW, WS_EX_LAYERED, WS_EX_TOOLWINDOW,
        WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
    };

    pub struct HostSessionControls {
        input_blocked: bool,
        blank_stop: Option<Arc<AtomicBool>>,
        blank_hwnd: Option<isize>,
    }

    impl Default for HostSessionControls {
        fn default() -> Self {
            Self {
                input_blocked: false,
                blank_stop: None,
                blank_hwnd: None,
            }
        }
    }

    impl Drop for HostSessionControls {
        fn drop(&mut self) {
            self.set_block_remote_input(false);
            self.set_blank_screen(false);
        }
    }

    impl HostSessionControls {
        pub fn set_block_remote_input(&mut self, block: bool) {
            if self.input_blocked == block {
                return;
            }
            unsafe {
                let res = BlockInput(BOOL(if block { 1 } else { 0 }));
                if res.is_ok() {
                    self.input_blocked = block;
                } else {
                    tracing::warn!(
                        "BlockInput({block}) failed (requires Administrator / service mode)"
                    );
                }
            }
        }

        pub fn set_blank_screen(&mut self, blank: bool) {
            if blank {
                if self.blank_stop.is_some() {
                    return;
                }
                let stop = Arc::new(AtomicBool::new(false));
                let st = Arc::clone(&stop);
                let (hwnd_tx, hwnd_rx) = std::sync::mpsc::channel::<isize>();
                std::thread::Builder::new()
                    .name("rdesk-blank-screen".into())
                    .spawn(move || unsafe {
                        let hinst = GetModuleHandleW(None).unwrap_or_default();
                        let cls_name = w!("RdeskBlankOverlay");
                        let wc = WNDCLASSW {
                            lpfnWndProc: Some(blank_wnd_proc),
                            hInstance: hinst.into(),
                            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
                            lpszClassName: cls_name,
                            ..Default::default()
                        };
                        let _ = RegisterClassW(&wc);

                        let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
                        let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
                        let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
                        let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);

                        let ex_style =
                            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT | WS_EX_LAYERED;
                        if let Ok(hwnd) = CreateWindowExW(
                            ex_style,
                            cls_name,
                            w!(""),
                            WS_POPUP,
                            vx,
                            vy,
                            vw,
                            vh,
                            HWND_TOPMOST,
                            None,
                            hinst,
                            None,
                        ) {
                            // Exclude overlay from DXGI/GDI capture so the remote viewer still sees desktop
                            let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
                            let _ = ShowWindow(hwnd, SW_SHOW);
                            let _ = hwnd_tx.send(hwnd.0 as isize);

                            let mut msg = MSG::default();
                            while !st.load(Ordering::Relaxed) {
                                while PeekMessageW(&mut msg, hwnd, 0, 0, PM_REMOVE).as_bool() {
                                    let _ = TranslateMessage(&msg);
                                    DispatchMessageW(&msg);
                                }
                                std::thread::sleep(std::time::Duration::from_millis(50));
                            }
                            let _ = DestroyWindow(hwnd);
                        } else {
                            let _ = hwnd_tx.send(0);
                        }
                    })
                    .ok();

                if let Ok(h) = hwnd_rx.recv_timeout(std::time::Duration::from_secs(1)) {
                    if h != 0 {
                        self.blank_hwnd = Some(h);
                    }
                }
                self.blank_stop = Some(stop);

                // Best-effort monitor power off as well (non-blocking)
                unsafe {
                    let mut _res = 0usize;
                    let _ = SendMessageTimeoutW(
                        HWND_BROADCAST,
                        WM_SYSCOMMAND,
                        WPARAM(SC_MONITORPOWER as usize),
                        LPARAM(2),
                        SMTO_ABORTIFHUNG,
                        200,
                        Some(&mut _res),
                    );
                }
            } else {
                if let Some(st) = self.blank_stop.take() {
                    st.store(true, Ordering::Relaxed);
                }
                if let Some(h) = self.blank_hwnd.take() {
                    unsafe {
                        let _ = PostMessageW(HWND(h as *mut _), WM_CLOSE, WPARAM(0), LPARAM(0));
                    }
                }
                unsafe {
                    let mut _res = 0usize;
                    let _ = SendMessageTimeoutW(
                        HWND_BROADCAST,
                        WM_SYSCOMMAND,
                        WPARAM(SC_MONITORPOWER as usize),
                        LPARAM(-1isize),
                        SMTO_ABORTIFHUNG,
                        200,
                        Some(&mut _res),
                    );
                }
            }
        }
    }

    unsafe extern "system" fn blank_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> windows::Win32::Foundation::LRESULT {
        if msg == WM_DESTROY {
            PostQuitMessage(0);
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }

    pub fn lock_workstation() -> Result<()> {
        unsafe {
            LockWorkStation()?;
        }
        Ok(())
    }

    pub fn reboot_machine() -> Result<()> {
        unsafe {
            let mut token = Default::default();
            OpenProcessToken(
                GetCurrentProcess(),
                TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
                &mut token,
            )?;
            let mut luid = LUID::default();
            LookupPrivilegeValueW(None, SE_SHUTDOWN_NAME, &mut luid)?;
            let mut tp = TOKEN_PRIVILEGES {
                PrivilegeCount: 1,
                ..Default::default()
            };
            tp.Privileges[0].Luid = luid;
            tp.Privileges[0].Attributes = SE_PRIVILEGE_ENABLED;
            AdjustTokenPrivileges(token, false, Some(&tp), 0, None, None)?;

            let mut msg_buf: Vec<u16> = "rdesk remote reboot requested\0".encode_utf16().collect();
            InitiateSystemShutdownExW(
                None,
                PWSTR(msg_buf.as_mut_ptr()),
                1,
                true,
                true,
                SHTDN_REASON_MAJOR_OTHER | SHTDN_REASON_FLAG_PLANNED,
            )?;
        }
        Ok(())
    }
}

#[cfg(not(windows))]
mod win_impl {
    use super::*;
    #[derive(Default)]
    pub struct HostSessionControls;
    impl HostSessionControls {
        pub fn set_block_remote_input(&mut self, _block: bool) {}
        pub fn set_blank_screen(&mut self, _blank: bool) {}
    }
    #[cfg(target_os = "macos")]
    pub fn lock_workstation() -> Result<()> {
        // ⌃⌘Q equivalent: puts the display to sleep, which locks when a password is required.
        std::process::Command::new("pmset")
            .arg("displaysleepnow")
            .spawn()?;
        Ok(())
    }
    #[cfg(target_os = "macos")]
    pub fn reboot_machine() -> Result<()> {
        std::process::Command::new("osascript")
            .args(["-e", "tell application \"System Events\" to restart"])
            .spawn()?;
        Ok(())
    }
    #[cfg(not(target_os = "macos"))]
    pub fn lock_workstation() -> Result<()> {
        Ok(())
    }
    #[cfg(not(target_os = "macos"))]
    pub fn reboot_machine() -> Result<()> {
        Ok(())
    }
}

pub use win_impl::{lock_workstation, reboot_machine, HostSessionControls};
