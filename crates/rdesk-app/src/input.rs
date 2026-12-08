use std::collections::HashSet;

use anyhow::Result;
use rdesk_core::protocol::{InputEvent, MonitorInfo, MouseButtonKind};

pub fn normalized_to_virtual_desktop(
    x_norm: f32,
    y_norm: f32,
    monitor_index: u32,
    monitors: &[MonitorInfo],
    vscreen_x: i32,
    vscreen_y: i32,
    vscreen_w: i32,
    vscreen_h: i32,
) -> (i32, i32) {
    let mon = monitors
        .iter()
        .find(|m| m.index == monitor_index)
        .or_else(|| monitors.first());
    let (mx, my, mw, mh) = match mon {
        Some(m) => (m.x, m.y, m.width.max(1) as i32, m.height.max(1) as i32),
        None => (vscreen_x, vscreen_y, vscreen_w.max(1), vscreen_h.max(1)),
    };

    let xn = x_norm.clamp(0.0, 1.0) as f64;
    let yn = y_norm.clamp(0.0, 1.0) as f64;
    let px = mx as f64 + xn * (mw - 1).max(0) as f64;
    let py = my as f64 + yn * (mh - 1).max(0) as f64;

    let vw = (vscreen_w - 1).max(1) as f64;
    let vh = (vscreen_h - 1).max(1) as f64;
    let abs_x = (((px - vscreen_x as f64) * 65535.0) / vw)
        .round()
        .clamp(0.0, 65535.0) as i32;
    let abs_y = (((py - vscreen_y as f64) * 65535.0) / vh)
        .round()
        .clamp(0.0, 65535.0) as i32;
    (abs_x, abs_y)
}

/// Encodes any UTF-8 string (English, Thai consonants/vowels/tone marks, symbols) into UTF-16 code units.
pub fn encode_utf16_units(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

pub fn filter_printable_text(text: &str) -> String {
    text.chars()
        .filter(|&c| !c.is_control() && c != ' ')
        .collect()
}

pub fn is_non_text_key(key: eframe::egui::Key) -> bool {
    use eframe::egui::Key;
    matches!(
        key,
        Key::ArrowDown
            | Key::ArrowLeft
            | Key::ArrowRight
            | Key::ArrowUp
            | Key::Escape
            | Key::Tab
            | Key::Backspace
            | Key::Enter
            | Key::Space
            | Key::Insert
            | Key::Delete
            | Key::Home
            | Key::End
            | Key::PageUp
            | Key::PageDown
            | Key::F1
            | Key::F2
            | Key::F3
            | Key::F4
            | Key::F5
            | Key::F6
            | Key::F7
            | Key::F8
            | Key::F9
            | Key::F10
            | Key::F11
            | Key::F12
            | Key::F13
            | Key::F14
            | Key::F15
            | Key::F16
            | Key::F17
            | Key::F18
            | Key::F19
            | Key::F20
    )
}

/// Maps `egui::Key` to `(Windows Virtual-Key code, is_extended_key)`.
pub fn egui_key_to_vk(key: eframe::egui::Key) -> Option<(u16, bool)> {
    use eframe::egui::Key;
    let res = match key {
        Key::ArrowDown => (0x28, true),
        Key::ArrowLeft => (0x25, true),
        Key::ArrowRight => (0x27, true),
        Key::ArrowUp => (0x26, true),
        Key::Escape => (0x1B, false),
        Key::Tab => (0x09, false),
        Key::Backspace => (0x08, false),
        Key::Enter => (0x0D, false),
        Key::Space => (0x20, false),
        Key::Insert => (0x2D, true),
        Key::Delete => (0x2E, true),
        Key::Home => (0x24, true),
        Key::End => (0x23, true),
        Key::PageUp => (0x21, true),
        Key::PageDown => (0x22, true),
        Key::Copy => (0x43, false),
        Key::Cut => (0x58, false),
        Key::Paste => (0x56, false),
        Key::Colon | Key::Semicolon => (0xBA, false),
        Key::Comma => (0xBC, false),
        Key::Backslash | Key::Pipe => (0xDC, false),
        Key::Slash | Key::Questionmark => (0xBF, false),
        Key::Exclamationmark => (0x31, false),
        Key::OpenBracket | Key::OpenCurlyBracket => (0xDB, false),
        Key::CloseBracket | Key::CloseCurlyBracket => (0xDD, false),
        Key::Backtick => (0xC0, false),
        Key::Minus => (0xBD, false),
        Key::Period => (0xBE, false),
        Key::Plus | Key::Equals => (0xBB, false),
        Key::Quote => (0xDE, false),
        Key::Num0 => (0x30, false),
        Key::Num1 => (0x31, false),
        Key::Num2 => (0x32, false),
        Key::Num3 => (0x33, false),
        Key::Num4 => (0x34, false),
        Key::Num5 => (0x35, false),
        Key::Num6 => (0x36, false),
        Key::Num7 => (0x37, false),
        Key::Num8 => (0x38, false),
        Key::Num9 => (0x39, false),
        Key::A => (0x41, false),
        Key::B => (0x42, false),
        Key::C => (0x43, false),
        Key::D => (0x44, false),
        Key::E => (0x45, false),
        Key::F => (0x46, false),
        Key::G => (0x47, false),
        Key::H => (0x48, false),
        Key::I => (0x49, false),
        Key::J => (0x4A, false),
        Key::K => (0x4B, false),
        Key::L => (0x4C, false),
        Key::M => (0x4D, false),
        Key::N => (0x4E, false),
        Key::O => (0x4F, false),
        Key::P => (0x50, false),
        Key::Q => (0x51, false),
        Key::R => (0x52, false),
        Key::S => (0x53, false),
        Key::T => (0x54, false),
        Key::U => (0x55, false),
        Key::V => (0x56, false),
        Key::W => (0x57, false),
        Key::X => (0x58, false),
        Key::Y => (0x59, false),
        Key::Z => (0x5A, false),
        Key::F1 => (0x70, false),
        Key::F2 => (0x71, false),
        Key::F3 => (0x72, false),
        Key::F4 => (0x73, false),
        Key::F5 => (0x74, false),
        Key::F6 => (0x75, false),
        Key::F7 => (0x76, false),
        Key::F8 => (0x77, false),
        Key::F9 => (0x78, false),
        Key::F10 => (0x79, false),
        Key::F11 => (0x7A, false),
        Key::F12 => (0x7B, false),
        Key::F13 => (0x7C, false),
        Key::F14 => (0x7D, false),
        Key::F15 => (0x7E, false),
        Key::F16 => (0x7F, false),
        Key::F17 => (0x80, false),
        Key::F18 => (0x81, false),
        Key::F19 => (0x82, false),
        Key::F20 => (0x83, false),
        _ => return None,
    };
    Some(res)
}

#[cfg(windows)]
mod win_impl {
    use super::*;
    use windows::core::w;
    use windows::Win32::Foundation::BOOL;
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
        KEYBD_EVENT_FLAGS, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE,
        MAPVK_VK_TO_VSC, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN,
        MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE,
        MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL,
        MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT, VIRTUAL_KEY,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
        SM_YVIRTUALSCREEN,
    };

    pub struct InputInjector {
        pressed_vks: HashSet<u16>,
    }

    impl Default for InputInjector {
        fn default() -> Self {
            Self {
                pressed_vks: HashSet::new(),
            }
        }
    }

    impl Drop for InputInjector {
        fn drop(&mut self) {
            self.release_all_keys();
        }
    }

    impl InputInjector {
        pub fn release_all_keys(&mut self) {
            let vks: Vec<u16> = self.pressed_vks.drain().collect();
            if vks.is_empty() {
                return;
            }
            crate::capture::switch_to_input_desktop();
            let inputs: Vec<INPUT> = vks
                .into_iter()
                .map(|vk| {
                    let extended = matches!(vk, 0x21..=0x28 | 0x2D | 0x2E | 0x5B | 0x5C | 0xA3 | 0xA5);
                    make_vk_input(vk, 0, extended, false)
                })
                .collect();
            unsafe {
                let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
            }
        }

        pub fn inject(&mut self, ev: &InputEvent, monitors: &[MonitorInfo]) {
            crate::capture::switch_to_input_desktop();
            match ev {
                InputEvent::MouseMove {
                    x_norm,
                    y_norm,
                    monitor_index,
                } => {
                    let (ax, ay) = map_norm_coords(*x_norm, *y_norm, *monitor_index, monitors);
                    let input = INPUT {
                        r#type: INPUT_MOUSE,
                        Anonymous: INPUT_0 {
                            mi: MOUSEINPUT {
                                dx: ax,
                                dy: ay,
                                mouseData: 0,
                                dwFlags: MOUSEEVENTF_MOVE
                                    | MOUSEEVENTF_ABSOLUTE
                                    | MOUSEEVENTF_VIRTUALDESK,
                                time: 0,
                                dwExtraInfo: 0,
                            },
                        },
                    };
                    unsafe {
                        let _ = SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
                    }
                }
                InputEvent::MouseButton {
                    button,
                    pressed,
                    x_norm,
                    y_norm,
                    monitor_index,
                } => {
                    let (ax, ay) = map_norm_coords(*x_norm, *y_norm, *monitor_index, monitors);
                    let (btn_flag, mouse_data) = match (button, *pressed) {
                        (MouseButtonKind::Left, true) => (MOUSEEVENTF_LEFTDOWN, 0),
                        (MouseButtonKind::Left, false) => (MOUSEEVENTF_LEFTUP, 0),
                        (MouseButtonKind::Right, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
                        (MouseButtonKind::Right, false) => (MOUSEEVENTF_RIGHTUP, 0),
                        (MouseButtonKind::Middle, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
                        (MouseButtonKind::Middle, false) => (MOUSEEVENTF_MIDDLEUP, 0),
                        (MouseButtonKind::X1, true) => (MOUSEEVENTF_XDOWN, 0x0001),
                        (MouseButtonKind::X1, false) => (MOUSEEVENTF_XUP, 0x0001),
                        (MouseButtonKind::X2, true) => (MOUSEEVENTF_XDOWN, 0x0002),
                        (MouseButtonKind::X2, false) => (MOUSEEVENTF_XUP, 0x0002),
                    };
                    let inputs = [
                        INPUT {
                            r#type: INPUT_MOUSE,
                            Anonymous: INPUT_0 {
                                mi: MOUSEINPUT {
                                    dx: ax,
                                    dy: ay,
                                    mouseData: 0,
                                    dwFlags: MOUSEEVENTF_MOVE
                                        | MOUSEEVENTF_ABSOLUTE
                                        | MOUSEEVENTF_VIRTUALDESK,
                                    time: 0,
                                    dwExtraInfo: 0,
                                },
                            },
                        },
                        INPUT {
                            r#type: INPUT_MOUSE,
                            Anonymous: INPUT_0 {
                                mi: MOUSEINPUT {
                                    dx: ax,
                                    dy: ay,
                                    mouseData: mouse_data,
                                    dwFlags: btn_flag | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                                    time: 0,
                                    dwExtraInfo: 0,
                                },
                            },
                        },
                    ];
                    unsafe {
                        let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
                    }
                }
                InputEvent::MouseWheel { delta_x, delta_y } => {
                    let mut inputs = Vec::new();
                    if *delta_y != 0 {
                        inputs.push(INPUT {
                            r#type: INPUT_MOUSE,
                            Anonymous: INPUT_0 {
                                mi: MOUSEINPUT {
                                    dx: 0,
                                    dy: 0,
                                    mouseData: *delta_y as u32,
                                    dwFlags: MOUSEEVENTF_WHEEL,
                                    time: 0,
                                    dwExtraInfo: 0,
                                },
                            },
                        });
                    }
                    if *delta_x != 0 {
                        inputs.push(INPUT {
                            r#type: INPUT_MOUSE,
                            Anonymous: INPUT_0 {
                                mi: MOUSEINPUT {
                                    dx: 0,
                                    dy: 0,
                                    mouseData: *delta_x as u32,
                                    dwFlags: MOUSEEVENTF_HWHEEL,
                                    time: 0,
                                    dwExtraInfo: 0,
                                },
                            },
                        });
                    }
                    if !inputs.is_empty() {
                        unsafe {
                            let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
                        }
                    }
                }
                InputEvent::Key {
                    vk,
                    scan_code,
                    extended,
                    pressed,
                } => {
                    if *pressed {
                        self.pressed_vks.insert(*vk);
                    } else {
                        self.pressed_vks.remove(vk);
                    }
                    let input = make_vk_input(*vk, *scan_code, *extended, *pressed);
                    unsafe {
                        let _ = SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
                    }
                }
                InputEvent::UnicodeText { text } => {
                    let units = encode_utf16_units(text);
                    if units.is_empty() {
                        return;
                    }
                    let mut inputs = Vec::with_capacity(units.len() * 2);
                    for u in units {
                        inputs.push(INPUT {
                            r#type: INPUT_KEYBOARD,
                            Anonymous: INPUT_0 {
                                ki: KEYBDINPUT {
                                    wVk: VIRTUAL_KEY(0),
                                    wScan: u,
                                    dwFlags: KEYEVENTF_UNICODE,
                                    time: 0,
                                    dwExtraInfo: 0,
                                },
                            },
                        });
                        inputs.push(INPUT {
                            r#type: INPUT_KEYBOARD,
                            Anonymous: INPUT_0 {
                                ki: KEYBDINPUT {
                                    wVk: VIRTUAL_KEY(0),
                                    wScan: u,
                                    dwFlags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                                    time: 0,
                                    dwExtraInfo: 0,
                                },
                            },
                        });
                    }
                    unsafe {
                        let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
                    }
                }
                InputEvent::ReleaseAllModifiers => {
                    self.release_all_keys();
                }
            }
        }
    }

    fn make_vk_input(vk: u16, scan_code: u16, extended: bool, pressed: bool) -> INPUT {
        let scan = if scan_code != 0 {
            scan_code
        } else {
            unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) as u16 }
        };
        let mut flags = KEYBD_EVENT_FLAGS(0);
        if extended {
            flags |= KEYEVENTF_EXTENDEDKEY;
        }
        if !pressed {
            flags |= KEYEVENTF_KEYUP;
        }
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(vk),
                    wScan: scan,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    fn map_norm_coords(
        x_norm: f32,
        y_norm: f32,
        monitor_index: u32,
        monitors: &[MonitorInfo],
    ) -> (i32, i32) {
        unsafe {
            let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
            let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
            let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN);
            let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN);
            normalized_to_virtual_desktop(x_norm, y_norm, monitor_index, monitors, vx, vy, vw, vh)
        }
    }

    pub fn trigger_ctrl_alt_del() -> Result<()> {
        unsafe {
            let module = LoadLibraryW(w!("sas.dll"))?;
            let proc = GetProcAddress(module, windows::core::s!("SendSAS"))
                .ok_or_else(|| anyhow::anyhow!("SendSAS not found in sas.dll"))?;
            let send_sas: unsafe extern "system" fn(BOOL) = std::mem::transmute(proc);
            send_sas(BOOL(0));
        }
        Ok(())
    }
}

#[cfg(target_os = "macos")]
mod win_impl {
    pub use crate::macos::{trigger_ctrl_alt_del, InputInjector};
}

#[cfg(not(any(windows, target_os = "macos")))]
mod win_impl {
    use super::*;
    #[derive(Default)]
    pub struct InputInjector;
    impl InputInjector {
        pub fn inject(&mut self, _ev: &InputEvent, _monitors: &[MonitorInfo]) {}
        pub fn release_all_keys(&mut self) {}
    }
    pub fn trigger_ctrl_alt_del() -> Result<()> {
        Ok(())
    }
}

pub use win_impl::{trigger_ctrl_alt_del, InputInjector};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multi_monitor_virtual_desktop_mapping() {
        let monitors = vec![
            MonitorInfo {
                index: 0,
                name: "Left".into(),
                x: -1920,
                y: 0,
                width: 1920,
                height: 1080,
                is_primary: false,
            },
            MonitorInfo {
                index: 1,
                name: "Primary".into(),
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
                is_primary: true,
            },
        ];
        // Left edge of left monitor -> virtual desktop 0
        assert_eq!(
            normalized_to_virtual_desktop(0.0, 0.0, 0, &monitors, -1920, 0, 3840, 1080),
            (0, 0)
        );
        // Right edge of primary monitor -> virtual desktop (65535, 65535)
        assert_eq!(
            normalized_to_virtual_desktop(1.0, 1.0, 1, &monitors, -1920, 0, 3840, 1080),
            (65535, 65535)
        );
        // Top-left of primary monitor -> around half of virtual desktop width
        let (x, y) = normalized_to_virtual_desktop(0.0, 0.5, 1, &monitors, -1920, 0, 3840, 1080);
        assert!((32700..=32850).contains(&x));
        assert!((32700..=32850).contains(&y));
    }

    #[test]
    fn thai_and_english_utf16_encoding_preserves_tone_marks() {
        let mixed = "สวัสดี ครับ Hello!";
        let units = encode_utf16_units(mixed);
        let decoded = String::from_utf16(&units).unwrap();
        assert_eq!(decoded, mixed);
        assert_eq!(filter_printable_text("ก ข\nค"), "กขค");
    }

    #[test]
    fn egui_keys_map_to_expected_windows_vks() {
        use eframe::egui::Key;
        assert_eq!(egui_key_to_vk(Key::C), Some((0x43, false)));
        assert_eq!(egui_key_to_vk(Key::Enter), Some((0x0D, false)));
        assert_eq!(egui_key_to_vk(Key::ArrowUp), Some((0x26, true)));
        assert_eq!(egui_key_to_vk(Key::Delete), Some((0x2E, true)));
        assert_eq!(egui_key_to_vk(Key::F12), Some((0x7B, false)));
    }
}
