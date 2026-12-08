//! macOS host backends: CoreGraphics screen capture and CGEvent input injection.
//!
//! Uses raw FFI against the system CoreGraphics / CoreFoundation / ApplicationServices
//! frameworks so no extra crates are pulled into the build.

#![allow(non_upper_case_globals, non_snake_case, clippy::upper_case_acronyms)]

use std::collections::HashSet;
use std::ffi::c_void;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
use rdesk_core::protocol::{InputEvent, MonitorInfo, MouseButtonKind};

use crate::capture::{CaptureResult, CapturedFrame};

type CGDirectDisplayID = u32;
type CGImageRef = *mut c_void;
type CGEventRef = *mut c_void;
type CFTypeRef = *const c_void;
type CFDataRef = *const c_void;
type CFDictionaryRef = *const c_void;
type CFStringRef = *const c_void;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct CGPoint {
    x: f64,
    y: f64,
}
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct CGSize {
    width: f64,
    height: f64,
}
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct CGRect {
    origin: CGPoint,
    size: CGSize,
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGGetActiveDisplayList(max: u32, displays: *mut CGDirectDisplayID, count: *mut u32) -> i32;
    fn CGMainDisplayID() -> CGDirectDisplayID;
    fn CGDisplayBounds(display: CGDirectDisplayID) -> CGRect;
    fn CGDisplayCreateImage(display: CGDirectDisplayID) -> CGImageRef;
    fn CGImageGetWidth(image: CGImageRef) -> usize;
    fn CGImageGetHeight(image: CGImageRef) -> usize;
    fn CGImageGetBytesPerRow(image: CGImageRef) -> usize;
    fn CGImageGetBitsPerPixel(image: CGImageRef) -> usize;
    fn CGImageGetDataProvider(image: CGImageRef) -> *mut c_void;
    fn CGDataProviderCopyData(provider: *mut c_void) -> CFDataRef;
    fn CGImageRelease(image: CGImageRef);
    fn CGPreflightScreenCaptureAccess() -> bool;
    fn CGRequestScreenCaptureAccess() -> bool;

    fn CGEventCreateMouseEvent(
        source: *const c_void,
        mouse_type: u32,
        point: CGPoint,
        button: u32,
    ) -> CGEventRef;
    fn CGEventCreateKeyboardEvent(source: *const c_void, keycode: u16, keydown: bool) -> CGEventRef;
    fn CGEventCreateScrollWheelEvent2(
        source: *const c_void,
        units: u32,
        wheel_count: u32,
        wheel1: i32,
        wheel2: i32,
        wheel3: i32,
    ) -> CGEventRef;
    fn CGEventKeyboardSetUnicodeString(event: CGEventRef, len: usize, chars: *const u16);
    fn CGEventSetFlags(event: CGEventRef, flags: u64);
    fn CGEventSetIntegerValueField(event: CGEventRef, field: u32, value: i64);
    fn CGEventPost(tap: u32, event: CGEventRef);
    fn CGEventCreate(source: *const c_void) -> CGEventRef;
    fn CGEventGetLocation(event: CGEventRef) -> CGPoint;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFRelease(cf: CFTypeRef);
    fn CFDataGetBytePtr(data: CFDataRef) -> *const u8;
    fn CFDataGetLength(data: CFDataRef) -> isize;
    fn CFDictionaryCreate(
        allocator: *const c_void,
        keys: *const *const c_void,
        values: *const *const c_void,
        num: isize,
        key_callbacks: *const c_void,
        value_callbacks: *const c_void,
    ) -> CFDictionaryRef;
    static kCFTypeDictionaryKeyCallBacks: c_void;
    static kCFTypeDictionaryValueCallBacks: c_void;
    static kCFBooleanTrue: *const c_void;
}

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXIsProcessTrustedWithOptions(options: CFDictionaryRef) -> bool;
    static kAXTrustedCheckOptionPrompt: CFStringRef;
}

// CGEventType
const kCGEventLeftMouseDown: u32 = 1;
const kCGEventLeftMouseUp: u32 = 2;
const kCGEventRightMouseDown: u32 = 3;
const kCGEventRightMouseUp: u32 = 4;
const kCGEventMouseMoved: u32 = 5;
const kCGEventLeftMouseDragged: u32 = 6;
const kCGEventRightMouseDragged: u32 = 7;
const kCGEventOtherMouseDown: u32 = 25;
const kCGEventOtherMouseUp: u32 = 26;
const kCGEventOtherMouseDragged: u32 = 27;
const kCGHIDEventTap: u32 = 0;
const kCGScrollEventUnitPixel: u32 = 0;
const kCGMouseEventClickState: u32 = 1;

// CGEventFlags
const kCGEventFlagMaskShift: u64 = 0x0002_0000;
const kCGEventFlagMaskControl: u64 = 0x0004_0000;
const kCGEventFlagMaskAlternate: u64 = 0x0008_0000;
const kCGEventFlagMaskCommand: u64 = 0x0010_0000;

// ---------------------------------------------------------------------------
// Permissions
// ---------------------------------------------------------------------------

/// Asks macOS for Screen Recording + Accessibility permission (shows the system prompts
/// the first time). Returns `(screen_ok, accessibility_ok)`.
pub fn request_host_permissions() -> (bool, bool) {
    use std::sync::atomic::{AtomicBool, Ordering};
    // Show the system prompts at most once per app launch; later sessions only check.
    static PROMPTED: AtomicBool = AtomicBool::new(false);
    let prompt = !PROMPTED.swap(true, Ordering::SeqCst);
    unsafe {
        let screen_ok = CGPreflightScreenCaptureAccess() || (prompt && CGRequestScreenCaptureAccess());
        if !prompt {
            return (screen_ok, AXIsProcessTrustedWithOptions(std::ptr::null()));
        }
        let keys = [kAXTrustedCheckOptionPrompt as *const c_void];
        let values = [kCFBooleanTrue];
        let opts = CFDictionaryCreate(
            std::ptr::null(),
            keys.as_ptr(),
            values.as_ptr(),
            1,
            &kCFTypeDictionaryKeyCallBacks as *const c_void,
            &kCFTypeDictionaryValueCallBacks as *const c_void,
        );
        let ax_ok = AXIsProcessTrustedWithOptions(opts);
        if !opts.is_null() {
            CFRelease(opts);
        }
        (screen_ok, ax_ok)
    }
}

// ---------------------------------------------------------------------------
// Displays
// ---------------------------------------------------------------------------

fn active_displays() -> Vec<CGDirectDisplayID> {
    let mut ids = [0u32; 16];
    let mut count = 0u32;
    let err = unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut count) };
    if err != 0 || count == 0 {
        return vec![unsafe { CGMainDisplayID() }];
    }
    // Put the main display first so monitor index 0 is the primary screen.
    let main = unsafe { CGMainDisplayID() };
    let mut v: Vec<u32> = ids[..count as usize].to_vec();
    if let Some(pos) = v.iter().position(|&d| d == main) {
        v.swap(0, pos);
    }
    v
}

fn display_for_index(index: u32) -> CGDirectDisplayID {
    let ds = active_displays();
    ds.get(index as usize).copied().unwrap_or(ds[0])
}

/// Monitor geometry in global display points (the coordinate space CGEvent uses).
pub fn enumerate_monitors() -> Vec<MonitorInfo> {
    let main = unsafe { CGMainDisplayID() };
    active_displays()
        .into_iter()
        .enumerate()
        .map(|(i, id)| {
            let b = unsafe { CGDisplayBounds(id) };
            MonitorInfo {
                index: i as u32,
                name: format!("Display {}", i + 1),
                x: b.origin.x.round() as i32,
                y: b.origin.y.round() as i32,
                width: b.size.width.round().max(1.0) as u32,
                height: b.size.height.round().max(1.0) as u32,
                is_primary: id == main,
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Screen capture
// ---------------------------------------------------------------------------

/// Largest edge we send to the encoder. Retina panels are downscaled 2:1 when larger,
/// which keeps OpenH264 real-time without visibly hurting a remote-desktop view.
const MAX_EDGE: usize = 2560;

pub struct ScreenCapturer {
    monitor_index: u32,
    display: CGDirectDisplayID,
    last_frame: Option<CapturedFrame>,
    last_capture_at: Instant,
}

impl ScreenCapturer {
    pub fn new(monitor_index: u32) -> Result<Self> {
        let (screen_ok, _) = request_host_permissions();
        if !screen_ok {
            tracing::warn!(
                "Screen Recording permission not granted yet; enable DeskControl in System Settings → Privacy & Security → Screen Recording"
            );
        }
        Ok(Self {
            monitor_index,
            display: display_for_index(monitor_index),
            last_frame: None,
            last_capture_at: Instant::now() - Duration::from_secs(1),
        })
    }

    pub fn select_monitor(&mut self, monitor_index: u32) {
        self.monitor_index = monitor_index;
        self.display = display_for_index(monitor_index);
        self.last_frame = None;
    }

    #[allow(dead_code)]
    pub fn monitors(&self) -> Vec<MonitorInfo> {
        enumerate_monitors()
    }

    pub fn last_frame(&self) -> Option<&CapturedFrame> {
        self.last_frame.as_ref()
    }

    pub fn capture_frame(&mut self, timeout_ms: u32) -> Result<CaptureResult> {
        // CoreGraphics returns immediately; pace ourselves so an idle screen does not spin.
        let min_gap = Duration::from_millis(timeout_ms.clamp(8, 100) as u64);
        let since = self.last_capture_at.elapsed();
        if since < min_gap {
            std::thread::sleep(min_gap - since);
        }
        self.last_capture_at = Instant::now();

        let frame = unsafe { grab_display(self.display) }?;
        if let Some(prev) = &self.last_frame {
            if prev.width == frame.width && prev.height == frame.height && prev.bgra == frame.bgra {
                return Ok(CaptureResult::Unchanged);
            }
        }
        self.last_frame = Some(frame.clone());
        Ok(CaptureResult::Frame(frame))
    }
}

unsafe fn grab_display(display: CGDirectDisplayID) -> Result<CapturedFrame> {
    let image = CGDisplayCreateImage(display);
    if image.is_null() {
        return Err(anyhow!(
            "CGDisplayCreateImage failed (Screen Recording permission missing?)"
        ));
    }
    struct ImgGuard(CGImageRef);
    impl Drop for ImgGuard {
        fn drop(&mut self) {
            unsafe { CGImageRelease(self.0) }
        }
    }
    let _g = ImgGuard(image);

    let w = CGImageGetWidth(image);
    let h = CGImageGetHeight(image);
    let stride = CGImageGetBytesPerRow(image);
    if CGImageGetBitsPerPixel(image) != 32 || w == 0 || h == 0 {
        return Err(anyhow!("unsupported display pixel format"));
    }
    let data = CGDataProviderCopyData(CGImageGetDataProvider(image));
    if data.is_null() {
        return Err(anyhow!("CGDataProviderCopyData failed"));
    }
    let len = CFDataGetLength(data) as usize;
    let ptr = CFDataGetBytePtr(data);
    let src = std::slice::from_raw_parts(ptr, len);

    // Downscale 2:1 (nearest) when the panel is larger than MAX_EDGE.
    let step = if w.max(h) > MAX_EDGE { 2 } else { 1 };
    // H.264 wants even dimensions.
    let ow = (w / step) & !1;
    let oh = (h / step) & !1;
    let mut bgra = vec![0u8; ow * oh * 4];
    for y in 0..oh {
        let row = &src[(y * step) * stride..];
        let dst = &mut bgra[y * ow * 4..(y + 1) * ow * 4];
        if step == 1 {
            dst.copy_from_slice(&row[..ow * 4]);
        } else {
            for x in 0..ow {
                let s = x * step * 4;
                dst[x * 4..x * 4 + 4].copy_from_slice(&row[s..s + 4]);
            }
        }
    }
    CFRelease(data);
    // macOS screen images never contain the mouse pointer; draw it so the viewer sees
    // pointer movement (and so moving the mouse counts as a screen change).
    draw_cursor(&mut bgra, ow, oh, CGDisplayBounds(display));
    Ok(CapturedFrame {
        width: ow as u32,
        height: oh as u32,
        bgra,
    })
}

/// Classic arrow pointer: 'B' = black outline, 'W' = white fill, ' ' = transparent.
const CURSOR_ARROW: [&str; 19] = [
    "B",
    "BB",
    "BWB",
    "BWWB",
    "BWWWB",
    "BWWWWB",
    "BWWWWWB",
    "BWWWWWWB",
    "BWWWWWWWB",
    "BWWWWWWWWB",
    "BWWWWWWWWWB",
    "BWWWWWWBBBBB",
    "BWWWBWWB",
    "BWWBBWWB",
    "BWB  BWWB",
    "BB   BWWB",
    "B     BWWB",
    "      BWWB",
    "       BB",
];

fn current_mouse_location() -> Option<CGPoint> {
    unsafe {
        let ev = CGEventCreate(std::ptr::null());
        if ev.is_null() {
            return None;
        }
        let p = CGEventGetLocation(ev);
        CFRelease(ev as CFTypeRef);
        Some(p)
    }
}

fn draw_cursor(bgra: &mut [u8], w: usize, h: usize, bounds: CGRect) {
    let Some(loc) = current_mouse_location() else { return };
    if bounds.size.width <= 0.0 || bounds.size.height <= 0.0 {
        return;
    }
    let sx = w as f64 / bounds.size.width;
    let sy = h as f64 / bounds.size.height;
    let px = ((loc.x - bounds.origin.x) * sx).round() as i64;
    let py = ((loc.y - bounds.origin.y) * sy).round() as i64;
    if px < 0 || py < 0 || px >= w as i64 || py >= h as i64 {
        return; // pointer is on another display
    }
    // One cursor pixel per display point keeps it the same apparent size as locally.
    let scale = sx.round().max(1.0) as i64;
    for (ry, row) in CURSOR_ARROW.iter().enumerate() {
        for (rx, ch) in row.bytes().enumerate() {
            let color: [u8; 4] = match ch {
                b'B' => [0, 0, 0, 255],
                b'W' => [255, 255, 255, 255],
                _ => continue,
            };
            for dy in 0..scale {
                for dx in 0..scale {
                    let x = px + rx as i64 * scale + dx;
                    let y = py + ry as i64 * scale + dy;
                    if x < w as i64 && y < h as i64 {
                        let i = (y as usize * w + x as usize) * 4;
                        bgra[i..i + 4].copy_from_slice(&color);
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Input injection
// ---------------------------------------------------------------------------

#[derive(Default)]
pub struct InputInjector {
    pressed_keys: HashSet<u16>,
    buttons_down: HashSet<u8>,
    last_point: CGPoint,
    last_click: Option<(Instant, u8, CGPoint)>,
    click_count: i64,
    scroll_accum: (f32, f32),
}

impl Drop for InputInjector {
    fn drop(&mut self) {
        self.release_all_keys();
    }
}

fn post(ev: CGEventRef) {
    if ev.is_null() {
        return;
    }
    unsafe {
        CGEventPost(kCGHIDEventTap, ev);
        CFRelease(ev as CFTypeRef);
    }
}

fn norm_to_point(x_norm: f32, y_norm: f32, monitor_index: u32) -> CGPoint {
    let b = unsafe { CGDisplayBounds(display_for_index(monitor_index)) };
    CGPoint {
        x: b.origin.x + x_norm.clamp(0.0, 1.0) as f64 * (b.size.width - 1.0).max(0.0),
        y: b.origin.y + y_norm.clamp(0.0, 1.0) as f64 * (b.size.height - 1.0).max(0.0),
    }
}

impl InputInjector {
    fn modifier_flags(&self) -> u64 {
        let mut f = 0u64;
        for vk in &self.pressed_keys {
            f |= match vk {
                0x10 | 0xA0 | 0xA1 => kCGEventFlagMaskShift,
                // Windows Ctrl → Command so Ctrl+C / Ctrl+V / Ctrl+A behave as expected on a Mac.
                0x11 | 0xA2 | 0xA3 => kCGEventFlagMaskCommand,
                0x12 | 0xA4 | 0xA5 => kCGEventFlagMaskAlternate,
                // Windows key → Control.
                0x5B | 0x5C => kCGEventFlagMaskControl,
                _ => 0,
            };
        }
        f
    }

    pub fn release_all_keys(&mut self) {
        let keys: Vec<u16> = self.pressed_keys.drain().collect();
        for vk in keys {
            if let Some(code) = vk_to_mac_keycode(vk) {
                let ev = unsafe { CGEventCreateKeyboardEvent(std::ptr::null(), code, false) };
                if !ev.is_null() {
                    unsafe { CGEventSetFlags(ev, 0) };
                }
                post(ev);
            }
        }
        let buttons: Vec<u8> = self.buttons_down.drain().collect();
        for b in buttons {
            let (ty, btn) = match b {
                0 => (kCGEventLeftMouseUp, 0),
                1 => (kCGEventRightMouseUp, 1),
                n => (kCGEventOtherMouseUp, n as u32),
            };
            post(unsafe { CGEventCreateMouseEvent(std::ptr::null(), ty, self.last_point, btn) });
        }
    }

    pub fn inject(&mut self, ev: &InputEvent, _monitors: &[MonitorInfo]) {
        match ev {
            InputEvent::MouseMove {
                x_norm,
                y_norm,
                monitor_index,
            } => {
                let p = norm_to_point(*x_norm, *y_norm, *monitor_index);
                self.last_point = p;
                let (ty, btn) = if self.buttons_down.contains(&0) {
                    (kCGEventLeftMouseDragged, 0)
                } else if self.buttons_down.contains(&1) {
                    (kCGEventRightMouseDragged, 1)
                } else if let Some(&b) = self.buttons_down.iter().next() {
                    (kCGEventOtherMouseDragged, b as u32)
                } else {
                    (kCGEventMouseMoved, 0)
                };
                let e = unsafe { CGEventCreateMouseEvent(std::ptr::null(), ty, p, btn) };
                if !e.is_null() {
                    unsafe { CGEventSetFlags(e, self.modifier_flags()) };
                }
                post(e);
            }
            InputEvent::MouseButton {
                button,
                pressed,
                x_norm,
                y_norm,
                monitor_index,
            } => {
                let p = norm_to_point(*x_norm, *y_norm, *monitor_index);
                self.last_point = p;
                let b: u8 = match button {
                    MouseButtonKind::Left => 0,
                    MouseButtonKind::Right => 1,
                    MouseButtonKind::Middle => 2,
                    MouseButtonKind::X1 => 3,
                    MouseButtonKind::X2 => 4,
                };
                let ty = match (b, *pressed) {
                    (0, true) => kCGEventLeftMouseDown,
                    (0, false) => kCGEventLeftMouseUp,
                    (1, true) => kCGEventRightMouseDown,
                    (1, false) => kCGEventRightMouseUp,
                    (_, true) => kCGEventOtherMouseDown,
                    (_, false) => kCGEventOtherMouseUp,
                };
                if *pressed {
                    // Track multi-click (double/triple click) so Finder & text selection work.
                    let now = Instant::now();
                    let is_repeat = matches!(self.last_click, Some((t, lb, lp))
                        if lb == b
                            && now.duration_since(t) < Duration::from_millis(450)
                            && (lp.x - p.x).abs() < 6.0
                            && (lp.y - p.y).abs() < 6.0);
                    self.click_count = if is_repeat { (self.click_count % 3) + 1 } else { 1 };
                    self.last_click = Some((now, b, p));
                    self.buttons_down.insert(b);
                } else {
                    self.buttons_down.remove(&b);
                }
                let e = unsafe { CGEventCreateMouseEvent(std::ptr::null(), ty, p, b as u32) };
                if !e.is_null() {
                    unsafe {
                        CGEventSetIntegerValueField(e, kCGMouseEventClickState, self.click_count.max(1));
                        CGEventSetFlags(e, self.modifier_flags());
                    }
                }
                post(e);
            }
            InputEvent::MouseWheel { delta_x, delta_y } => {
                // Windows wheel deltas are 120 per notch; convert to ~40 px per notch.
                self.scroll_accum.0 += *delta_x as f32 / 3.0;
                self.scroll_accum.1 += *delta_y as f32 / 3.0;
                let dx = self.scroll_accum.0.trunc() as i32;
                let dy = self.scroll_accum.1.trunc() as i32;
                self.scroll_accum.0 -= dx as f32;
                self.scroll_accum.1 -= dy as f32;
                if dx != 0 || dy != 0 {
                    // Windows: positive horizontal = right; macOS wheel2: positive = left.
                    let e = unsafe {
                        CGEventCreateScrollWheelEvent2(
                            std::ptr::null(),
                            kCGScrollEventUnitPixel,
                            2,
                            dy,
                            -dx,
                            0,
                        )
                    };
                    post(e);
                }
            }
            InputEvent::Key { vk, pressed, .. } => {
                if *pressed {
                    self.pressed_keys.insert(*vk);
                } else {
                    self.pressed_keys.remove(vk);
                }
                let Some(code) = vk_to_mac_keycode(*vk) else {
                    return;
                };
                let e = unsafe { CGEventCreateKeyboardEvent(std::ptr::null(), code, *pressed) };
                if !e.is_null() {
                    unsafe { CGEventSetFlags(e, self.modifier_flags()) };
                }
                post(e);
            }
            InputEvent::UnicodeText { text } => {
                let units: Vec<u16> = text.encode_utf16().collect();
                // CGEventKeyboardSetUnicodeString accepts at most 20 UTF-16 units per event.
                for chunk in units.chunks(20) {
                    for down in [true, false] {
                        let e = unsafe { CGEventCreateKeyboardEvent(std::ptr::null(), 0, down) };
                        if e.is_null() {
                            continue;
                        }
                        unsafe {
                            CGEventSetFlags(e, 0);
                            CGEventKeyboardSetUnicodeString(e, chunk.len(), chunk.as_ptr());
                        }
                        post(e);
                    }
                }
            }
            InputEvent::ReleaseAllModifiers => self.release_all_keys(),
        }
    }
}

/// macOS has no Secure Attention Sequence; the closest equivalent is the
/// Force Quit Applications window (⌘⌥⎋).
pub fn trigger_ctrl_alt_del() -> Result<()> {
    const ESC: u16 = 0x35;
    let flags = kCGEventFlagMaskCommand | kCGEventFlagMaskAlternate;
    for down in [true, false] {
        let e = unsafe { CGEventCreateKeyboardEvent(std::ptr::null(), ESC, down) };
        if !e.is_null() {
            unsafe { CGEventSetFlags(e, flags) };
        }
        post(e);
    }
    Ok(())
}

/// Maps Windows virtual-key codes (what every DeskControl viewer sends) to macOS
/// ANSI hardware key codes.
pub fn vk_to_mac_keycode(vk: u16) -> Option<u16> {
    let c = match vk {
        // Letters A–Z
        0x41 => 0x00, 0x42 => 0x0B, 0x43 => 0x08, 0x44 => 0x02, 0x45 => 0x0E, 0x46 => 0x03,
        0x47 => 0x05, 0x48 => 0x04, 0x49 => 0x22, 0x4A => 0x26, 0x4B => 0x28, 0x4C => 0x25,
        0x4D => 0x2E, 0x4E => 0x2D, 0x4F => 0x1F, 0x50 => 0x23, 0x51 => 0x0C, 0x52 => 0x0F,
        0x53 => 0x01, 0x54 => 0x11, 0x55 => 0x20, 0x56 => 0x09, 0x57 => 0x0D, 0x58 => 0x07,
        0x59 => 0x10, 0x5A => 0x06,
        // Digits 0–9
        0x30 => 0x1D, 0x31 => 0x12, 0x32 => 0x13, 0x33 => 0x14, 0x34 => 0x15, 0x35 => 0x17,
        0x36 => 0x16, 0x37 => 0x1A, 0x38 => 0x1C, 0x39 => 0x19,
        // Control keys
        0x08 => 0x33, // Backspace
        0x09 => 0x30, // Tab
        0x0D => 0x24, // Enter
        0x1B => 0x35, // Esc
        0x20 => 0x31, // Space
        0x2E => 0x75, // Delete (forward)
        0x2D => 0x72, // Insert → Help
        0x24 => 0x73, // Home
        0x23 => 0x77, // End
        0x21 => 0x74, // PageUp
        0x22 => 0x79, // PageDown
        0x25 => 0x7B, // Left
        0x26 => 0x7E, // Up
        0x27 => 0x7C, // Right
        0x28 => 0x7D, // Down
        0x14 => 0x39, // CapsLock
        // Modifiers (Ctrl → Command, Win → Control, Alt → Option)
        0x10 | 0xA0 => 0x38, // Shift / LShift
        0xA1 => 0x3C,        // RShift
        0x11 | 0xA2 => 0x37, // Ctrl / LCtrl → Command
        0xA3 => 0x36,        // RCtrl → Right Command
        0x12 | 0xA4 => 0x3A, // Alt / LAlt → Option
        0xA5 => 0x3D,        // RAlt → Right Option
        0x5B => 0x3B,        // LWin → Control
        0x5C => 0x3E,        // RWin → Right Control
        // Function keys
        0x70 => 0x7A, 0x71 => 0x78, 0x72 => 0x63, 0x73 => 0x76, 0x74 => 0x60, 0x75 => 0x61,
        0x76 => 0x62, 0x77 => 0x64, 0x78 => 0x65, 0x79 => 0x6D, 0x7A => 0x67, 0x7B => 0x6F,
        // OEM punctuation (US layout)
        0xBA => 0x29, // ;
        0xBB => 0x18, // =
        0xBC => 0x2B, // ,
        0xBD => 0x1B, // -
        0xBE => 0x2F, // .
        0xBF => 0x2C, // /
        0xC0 => 0x32, // `
        0xDB => 0x21, // [
        0xDC => 0x2A, // \
        0xDD => 0x1E, // ]
        0xDE => 0x27, // '
        // Numpad
        0x60 => 0x52, 0x61 => 0x53, 0x62 => 0x54, 0x63 => 0x55, 0x64 => 0x56, 0x65 => 0x57,
        0x66 => 0x58, 0x67 => 0x59, 0x68 => 0x5B, 0x69 => 0x5C,
        0x6A => 0x43, // *
        0x6B => 0x45, // +
        0x6D => 0x4E, // -
        0x6E => 0x41, // .
        0x6F => 0x4B, // /
        _ => return None,
    };
    Some(c)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keymap_covers_common_keys() {
        assert_eq!(vk_to_mac_keycode(0x41), Some(0x00)); // A
        assert_eq!(vk_to_mac_keycode(0x0D), Some(0x24)); // Enter
        assert_eq!(vk_to_mac_keycode(0x11), Some(0x37)); // Ctrl → Cmd
        assert_eq!(vk_to_mac_keycode(0xFF), None);
    }

    #[test]
    fn monitors_enumerate() {
        let m = enumerate_monitors();
        assert!(!m.is_empty());
        assert_eq!(m[0].index, 0);
    }
}

#[cfg(test)]
mod perf_probe {
    use super::*;

    #[test]
    #[ignore]
    fn perf_capture_and_encode() {
        let mut cap = ScreenCapturer::new(0).unwrap();
        let t = Instant::now();
        let mut last = None;
        for _ in 0..20 {
            let raw = Instant::now();
            let f = unsafe { grab_display(cap.display) }.unwrap();
            eprintln!("grab {:?} {}x{}", raw.elapsed(), f.width, f.height);
            last = Some(f);
        }
        eprintln!("capture avg {:?}", t.elapsed() / 20);
        let f = last.unwrap();
        let _ = cap.capture_frame(16);
        let mut enc = crate::codec::VideoEncoder::new(f.width, f.height, 30, 6000).unwrap();
        eprintln!("encoder {}", enc.backend_name());
        let t = Instant::now();
        for i in 0..20 {
            let mut b = f.bgra.clone();
            let n = b.len();
            b[(i * 4097) % n] ^= 0xFF;
            let e = Instant::now();
            let _ = enc.encode_bgra(&b, f.width, f.height).unwrap();
            eprintln!("encode {:?}", e.elapsed());
        }
        eprintln!("encode avg {:?}", t.elapsed() / 20);
    }
}
