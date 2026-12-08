#[allow(unused_imports)]
use anyhow::{anyhow, bail, Result};
use rdesk_core::protocol::MonitorInfo;

#[derive(Debug, Clone)]
pub struct CapturedFrame {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

pub enum CaptureResult {
    Frame(CapturedFrame),
    Unchanged,
}

#[cfg(windows)]
mod win_impl {
    use super::*;
    use std::ffi::c_void;

    use windows::core::Interface;
    use windows::Win32::Foundation::{BOOL, LPARAM, RECT};
    use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0};
    use windows::Win32::Graphics::Direct3D11::{
        D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Resource, ID3D11Texture2D,
        D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE,
        D3D11_MAP_READ, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    };
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, IDXGIAdapter, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput1,
        IDXGIOutputDuplication, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT,
        DXGI_OUTDUPL_FRAME_INFO, DXGI_OUTPUT_DESC,
    };
    use windows::Win32::Graphics::Gdi::{
        BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject,
        EnumDisplayMonitors, GetDC, GetDIBits, GetMonitorInfoW, ReleaseDC, SelectObject,
        BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HDC, HMONITOR, MONITORINFOEXW,
        SRCCOPY,
    };
    use windows::Win32::System::StationsAndDesktops::{
        CloseDesktop, OpenInputDesktop, SetThreadDesktop, DESKTOP_ACCESS_FLAGS,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        DrawIconEx, GetCursorInfo, GetIconInfo, CURSORINFO, CURSOR_SHOWING, DI_NORMAL, HCURSOR,
        HICON, ICONINFO,
    };

    #[derive(Clone)]
    struct MonitorTarget {
        info: MonitorInfo,
        adapter_idx: u32,
        output_idx: u32,
    }

    fn utf16_to_string(slice: &[u16]) -> String {
        let len = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
        String::from_utf16_lossy(&slice[..len])
    }

    pub fn switch_to_input_desktop() {
        unsafe {
            // 0x01FF = generic desktop access flags needed for reading/input
            let flags = DESKTOP_ACCESS_FLAGS(0x0001 | 0x0020 | 0x0040 | 0x0100);
            if let Ok(desk) = OpenInputDesktop(Default::default(), false, flags) {
                let _ = SetThreadDesktop(desk);
                let _ = CloseDesktop(desk);
            }
        }
    }

    fn discover_monitors() -> Vec<MonitorTarget> {
        let mut out = Vec::new();
        unsafe {
            if let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() {
                let mut adapter_idx = 0u32;
                while let Ok(adapter) = factory.EnumAdapters1(adapter_idx) {
                    let mut output_idx = 0u32;
                    while let Ok(output) = adapter.EnumOutputs(output_idx) {
                        if let Ok(desc) = output.GetDesc() {
                            if desc.AttachedToDesktop.as_bool() {
                                let r = desc.DesktopCoordinates;
                                let w = (r.right - r.left).max(0) as u32;
                                let h = (r.bottom - r.top).max(0) as u32;
                                if w > 0 && h > 0 {
                                    let idx = out.len() as u32;
                                    let name = utf16_to_string(&desc.DeviceName);
                                    out.push(MonitorTarget {
                                        info: MonitorInfo {
                                            index: idx,
                                            name,
                                            x: r.left,
                                            y: r.top,
                                            width: w,
                                            height: h,
                                            is_primary: r.left == 0 && r.top == 0,
                                        },
                                        adapter_idx,
                                        output_idx,
                                    });
                                }
                            }
                        }
                        output_idx += 1;
                    }
                    adapter_idx += 1;
                }
            }
        }

        if out.is_empty() {
            // Fallback via EnumDisplayMonitors
            unsafe extern "system" fn enum_proc(
                hmon: HMONITOR,
                _hdc: HDC,
                _rect: *mut RECT,
                data: LPARAM,
            ) -> BOOL {
                let vec = &mut *(data.0 as *mut Vec<MonitorTarget>);
                let mut mi = MONITORINFOEXW::default();
                mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
                if GetMonitorInfoW(hmon, &mut mi as *mut _ as *mut _).as_bool() {
                    let r = mi.monitorInfo.rcMonitor;
                    let w = (r.right - r.left).max(0) as u32;
                    let h = (r.bottom - r.top).max(0) as u32;
                    let idx = vec.len() as u32;
                    vec.push(MonitorTarget {
                        info: MonitorInfo {
                            index: idx,
                            name: utf16_to_string(&mi.szDevice),
                            x: r.left,
                            y: r.top,
                            width: w,
                            height: h,
                            is_primary: (mi.monitorInfo.dwFlags & 1) != 0,
                        },
                        adapter_idx: 0,
                        output_idx: idx,
                    });
                }
                BOOL(1)
            }
            unsafe {
                let _ = EnumDisplayMonitors(
                    HDC::default(),
                    None,
                    Some(enum_proc),
                    LPARAM(&mut out as *mut _ as isize),
                );
            }
        }

        if !out.is_empty() && !out.iter().any(|m| m.info.is_primary) {
            out[0].info.is_primary = true;
        }
        out
    }

    pub fn enumerate_monitors() -> Vec<MonitorInfo> {
        discover_monitors().into_iter().map(|t| t.info).collect()
    }

    struct DxgiState {
        _device: ID3D11Device,
        context: ID3D11DeviceContext,
        dupl: IDXGIOutputDuplication,
        staging: Option<ID3D11Texture2D>,
        width: u32,
        height: u32,
        origin_x: i32,
        origin_y: i32,
    }

    impl DxgiState {
        fn init(target: &MonitorTarget) -> Result<Self> {
            switch_to_input_desktop();
            unsafe {
                let factory = CreateDXGIFactory1::<IDXGIFactory1>()?;
                let adapter: IDXGIAdapter1 = factory.EnumAdapters1(target.adapter_idx)?;
                let output = adapter.EnumOutputs(target.output_idx)?;
                let desc: DXGI_OUTPUT_DESC = output.GetDesc()?;
                let r = desc.DesktopCoordinates;
                let width = (r.right - r.left).max(1) as u32;
                let height = (r.bottom - r.top).max(1) as u32;

                let adapter_base: IDXGIAdapter = adapter.cast()?;
                let levels = [D3D_FEATURE_LEVEL_11_0];
                let mut device = None;
                let mut context = None;
                D3D11CreateDevice(
                    &adapter_base,
                    D3D_DRIVER_TYPE_UNKNOWN,
                    None,
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    Some(&levels),
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    Some(&mut context),
                )?;
                let device = device.ok_or_else(|| anyhow!("D3D11CreateDevice returned null"))?;
                let context = context.ok_or_else(|| anyhow!("D3D11CreateDevice null context"))?;

                let output1: IDXGIOutput1 = output.cast()?;
                let dupl = output1.DuplicateOutput(&device)?;

                Ok(Self {
                    _device: device,
                    context,
                    dupl,
                    staging: None,
                    width,
                    height,
                    origin_x: r.left,
                    origin_y: r.top,
                })
            }
        }

        fn ensure_staging(&mut self, width: u32, height: u32) -> Result<&ID3D11Texture2D> {
            let need_new = self
                .staging
                .is_none()
                || self.width != width
                || self.height != height;
            if need_new {
                let desc = D3D11_TEXTURE2D_DESC {
                    Width: width,
                    Height: height,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Usage: D3D11_USAGE_STAGING,
                    BindFlags: 0,
                    CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                    MiscFlags: 0,
                };
                let mut tex = None;
                unsafe {
                    self._device.CreateTexture2D(&desc, None, Some(&mut tex))?;
                }
                self.staging = Some(tex.ok_or_else(|| anyhow!("CreateTexture2D returned null"))?);
                self.width = width;
                self.height = height;
            }
            Ok(self.staging.as_ref().unwrap())
        }

        fn capture(&mut self, timeout_ms: u32, out_bgra: &mut Vec<u8>) -> Result<Option<(u32, u32)>> {
            unsafe {
                let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
                let mut res = None;
                let hr = self
                    .dupl
                    .AcquireNextFrame(timeout_ms, &mut frame_info, &mut res);
                if let Err(err) = hr {
                    if err.code() == DXGI_ERROR_WAIT_TIMEOUT {
                        return Ok(None);
                    }
                    return Err(err.into());
                }

                let _res_guard = scopeguard::ReleaseGuard(self.dupl.clone());

                let resource = res.ok_or_else(|| anyhow!("AcquireNextFrame null resource"))?;
                let tex: ID3D11Texture2D = resource.cast()?;
                let mut desc = D3D11_TEXTURE2D_DESC::default();
                tex.GetDesc(&mut desc);
                let w = desc.Width;
                let h = desc.Height;

                // Ensure staging texture exists
                self.ensure_staging(w, h)?;
                let staging = self.staging.as_ref().unwrap();
                let dst_res: ID3D11Resource = staging.cast()?;
                let src_res: ID3D11Resource = tex.cast()?;
                self.context.CopyResource(&dst_res, &src_res);

                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                self.context
                    .Map(&dst_res, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;

                let row_bytes = (w as usize) * 4;
                out_bgra.resize(row_bytes * (h as usize), 0);
                let src_ptr = mapped.pData as *const u8;
                let pitch = mapped.RowPitch as usize;
                for y in 0..(h as usize) {
                    let src_row = std::slice::from_raw_parts(src_ptr.add(y * pitch), row_bytes);
                    let dst_row = &mut out_bgra[y * row_bytes..(y + 1) * row_bytes];
                    dst_row.copy_from_slice(src_row);
                }

                self.context.Unmap(&dst_res, 0);
                Ok(Some((w, h)))
            }
        }
    }

    mod scopeguard {
        use windows::Win32::Graphics::Dxgi::IDXGIOutputDuplication;
        pub struct ReleaseGuard(pub IDXGIOutputDuplication);
        impl Drop for ReleaseGuard {
            fn drop(&mut self) {
                unsafe {
                    let _ = self.0.ReleaseFrame();
                }
            }
        }
    }

    struct CursorCache {
        last_hcursor: isize,
        hotspot_x: i32,
        hotspot_y: i32,
        width: i32,
        height: i32,
        rgba_bgra: Vec<u8>,
    }

    impl Default for CursorCache {
        fn default() -> Self {
            Self {
                last_hcursor: 0,
                hotspot_x: 0,
                hotspot_y: 0,
                width: 0,
                height: 0,
                rgba_bgra: Vec::new(),
            }
        }
    }

    impl CursorCache {
        fn overlay_cursor(
            &mut self,
            bgra: &mut [u8],
            frame_w: u32,
            frame_h: u32,
            mon_x: i32,
            mon_y: i32,
        ) {
            unsafe {
                let mut ci = CURSORINFO {
                    cbSize: std::mem::size_of::<CURSORINFO>() as u32,
                    ..Default::default()
                };
                if GetCursorInfo(&mut ci).is_err() || (ci.flags.0 & CURSOR_SHOWING.0) == 0 {
                    return;
                }
                let cx = ci.ptScreenPos.x - mon_x;
                let cy = ci.ptScreenPos.y - mon_y;
                if cx < 0 || cy < 0 || cx >= frame_w as i32 || cy >= frame_h as i32 {
                    return;
                }

                let h_val = ci.hCursor.0 as isize;
                if h_val != self.last_hcursor {
                    self.refresh_cursor_bitmap(ci.hCursor);
                    self.last_hcursor = h_val;
                }

                if self.width <= 0 || self.height <= 0 || self.rgba_bgra.is_empty() {
                    // Simple fallback 10x10 crosshair/pointer dot
                    for dy in -1..=10 {
                        for dx in -1..=10 {
                            if dx == 0 && dy >= 0 && dy <= 9
                                || dy == 0 && dx >= 0 && dx <= 9
                                || dx == dy && dx >= 0 && dx <= 7
                            {
                                let px = cx + dx;
                                let py = cy + dy;
                                if px >= 0 && py >= 0 && px < frame_w as i32 && py < frame_h as i32 {
                                    let idx = ((py as u32 * frame_w + px as u32) * 4) as usize;
                                    bgra[idx] = 255;
                                    bgra[idx + 1] = 255;
                                    bgra[idx + 2] = 255;
                                    bgra[idx + 3] = 255;
                                }
                            }
                        }
                    }
                    return;
                }

                let start_x = cx - self.hotspot_x;
                let start_y = cy - self.hotspot_y;
                for y in 0..self.height {
                    let dy = start_y + y;
                    if dy < 0 || dy >= frame_h as i32 {
                        continue;
                    }
                    for x in 0..self.width {
                        let dx = start_x + x;
                        if dx < 0 || dx >= frame_w as i32 {
                            continue;
                        }
                        let s_idx = ((y * self.width + x) * 4) as usize;
                        let a = self.rgba_bgra[s_idx + 3] as u32;
                        if a == 0 {
                            continue;
                        }
                        let d_idx = ((dy as u32 * frame_w + dx as u32) * 4) as usize;
                        if a == 255 {
                            bgra[d_idx..d_idx + 4].copy_from_slice(&self.rgba_bgra[s_idx..s_idx + 4]);
                        } else {
                            let inv = 255 - a;
                            for c in 0..3 {
                                let v = (self.rgba_bgra[s_idx + c] as u32 * a
                                    + bgra[d_idx + c] as u32 * inv)
                                    / 255;
                                bgra[d_idx + c] = v as u8;
                            }
                            bgra[d_idx + 3] = 255;
                        }
                    }
                }
            }
        }

        unsafe fn refresh_cursor_bitmap(&mut self, hcursor: HCURSOR) {
            self.rgba_bgra.clear();
            self.width = 0;
            self.height = 0;

            let mut ii = ICONINFO::default();
            if GetIconInfo(HICON(hcursor.0), &mut ii).is_err() {
                return;
            }
            self.hotspot_x = ii.xHotspot as i32;
            self.hotspot_y = ii.yHotspot as i32;
            if !ii.hbmMask.is_invalid() {
                let _ = DeleteObject(ii.hbmMask);
            }
            if !ii.hbmColor.is_invalid() {
                let _ = DeleteObject(ii.hbmColor);
            }

            let w = 32i32;
            let h = 32i32;
            let screen_dc = GetDC(None);
            let mem_dc = CreateCompatibleDC(screen_dc);
            let bmp = CreateCompatibleBitmap(screen_dc, w, h);
            let old = SelectObject(mem_dc, bmp);

            // Render onto black + white backgrounds to infer alpha if GDI clears alpha on mono icons
            let mut bi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };

            let mut buf_black = vec![0u8; (w * h * 4) as usize];
            let _ = DrawIconEx(
                mem_dc,
                0,
                0,
                HICON(hcursor.0),
                w,
                h,
                0,
                None,
                DI_NORMAL,
            );
            let res = GetDIBits(
                mem_dc,
                bmp,
                0,
                h as u32,
                Some(buf_black.as_mut_ptr() as *mut c_void),
                &mut bi,
                DIB_RGB_COLORS,
            );

            SelectObject(mem_dc, old);
            let _ = DeleteObject(bmp);
            let _ = DeleteDC(mem_dc);
            let _ = ReleaseDC(None, screen_dc);

            if res > 0 {
                // Check if any pixel has alpha; for monochrome GDI cursors alpha may be 0 on non-black pixels
                let has_alpha = buf_black.chunks_exact(4).any(|px| px[3] != 0);
                if !has_alpha {
                    for px in buf_black.chunks_exact_mut(4) {
                        if px[0] != 0 || px[1] != 0 || px[2] != 0 {
                            px[3] = 255;
                        }
                    }
                }
                self.width = w;
                self.height = h;
                self.rgba_bgra = buf_black;
            }
        }
    }

    fn capture_gdi(target: &MonitorTarget, out_bgra: &mut Vec<u8>) -> Result<(u32, u32)> {
        switch_to_input_desktop();
        unsafe {
            let w = target.info.width;
            let h = target.info.height;
            let screen_dc = GetDC(None);
            if screen_dc.is_invalid() {
                bail!("GetDC failed");
            }
            let mem_dc = CreateCompatibleDC(screen_dc);
            let bmp = CreateCompatibleBitmap(screen_dc, w as i32, h as i32);
            let old = SelectObject(mem_dc, bmp);

            let blt_ok = BitBlt(
                mem_dc,
                0,
                0,
                w as i32,
                h as i32,
                screen_dc,
                target.info.x,
                target.info.y,
                SRCCOPY,
            );

            if blt_ok.is_ok() {
                let mut bi = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: w as i32,
                        biHeight: -(h as i32),
                        biPlanes: 1,
                        biBitCount: 32,
                        biCompression: BI_RGB.0,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                out_bgra.resize((w * h * 4) as usize, 0);
                let lines = GetDIBits(
                    mem_dc,
                    bmp,
                    0,
                    h,
                    Some(out_bgra.as_mut_ptr() as *mut c_void),
                    &mut bi,
                    DIB_RGB_COLORS,
                );
                SelectObject(mem_dc, old);
                let _ = DeleteObject(bmp);
                let _ = DeleteDC(mem_dc);
                let _ = ReleaseDC(None, screen_dc);
                if lines == 0 {
                    bail!("GetDIBits failed");
                }
                // Force opaque alpha
                for px in out_bgra.chunks_exact_mut(4) {
                    px[3] = 255;
                }
                Ok((w, h))
            } else {
                SelectObject(mem_dc, old);
                let _ = DeleteObject(bmp);
                let _ = DeleteDC(mem_dc);
                let _ = ReleaseDC(None, screen_dc);
                bail!("BitBlt failed");
            }
        }
    }

    pub struct ScreenCapturer {
        targets: Vec<MonitorTarget>,
        active_idx: usize,
        dxgi: Option<DxgiState>,
        gdi_fallback: bool,
        cursor: CursorCache,
        scratch_bgra: Vec<u8>,
        last_frame: Option<CapturedFrame>,
    }

    impl ScreenCapturer {
        pub fn new(monitor_index: u32) -> Result<Self> {
            let targets = discover_monitors();
            if targets.is_empty() {
                bail!("no display monitors found");
            }
            let idx = targets
                .iter()
                .position(|t| t.info.index == monitor_index)
                .unwrap_or(0);
            let mut cap = Self {
                targets,
                active_idx: idx,
                dxgi: None,
                gdi_fallback: false,
                cursor: CursorCache::default(),
                scratch_bgra: Vec::new(),
                last_frame: None,
            };
            cap.init_backend();
            Ok(cap)
        }

        pub fn select_monitor(&mut self, monitor_index: u32) {
            self.targets = discover_monitors();
            if let Some(pos) = self.targets.iter().position(|t| t.info.index == monitor_index) {
                self.active_idx = pos;
                self.dxgi = None;
                self.gdi_fallback = false;
                self.last_frame = None;
                self.init_backend();
            }
        }

        #[allow(dead_code)]
        pub fn monitors(&self) -> Vec<MonitorInfo> {
            self.targets.iter().map(|t| t.info.clone()).collect()
        }

        fn init_backend(&mut self) {
            if let Some(target) = self.targets.get(self.active_idx) {
                match DxgiState::init(target) {
                    Ok(dx) => {
                        self.dxgi = Some(dx);
                        self.gdi_fallback = false;
                    }
                    Err(e) => {
                        tracing::warn!("DXGI Desktop Duplication unavailable ({e:#}), using GDI BitBlt fallback");
                        self.dxgi = None;
                        self.gdi_fallback = true;
                    }
                }
            }
        }

        pub fn last_frame(&self) -> Option<&CapturedFrame> {
            self.last_frame.as_ref()
        }

        pub fn capture_frame(&mut self, timeout_ms: u32) -> Result<CaptureResult> {
            let target = self
                .targets
                .get(self.active_idx)
                .cloned()
                .ok_or_else(|| anyhow!("no active monitor"))?;

            if !self.gdi_fallback {
                if self.dxgi.is_none() {
                    self.init_backend();
                }
                if let Some(dx) = self.dxgi.as_mut() {
                    match dx.capture(timeout_ms, &mut self.scratch_bgra) {
                        Ok(Some((w, h))) => {
                            self.cursor.overlay_cursor(
                                &mut self.scratch_bgra,
                                w,
                                h,
                                dx.origin_x,
                                dx.origin_y,
                            );
                            let frame = CapturedFrame {
                                width: w,
                                height: h,
                                bgra: self.scratch_bgra.clone(),
                            };
                            self.last_frame = Some(frame.clone());
                            return Ok(CaptureResult::Frame(frame));
                        }
                        Ok(None) => return Ok(CaptureResult::Unchanged),
                        Err(err) => {
                            let is_lost = err
                                .downcast_ref::<windows::core::Error>()
                                .map(|e| e.code() == DXGI_ERROR_ACCESS_LOST)
                                .unwrap_or(false);
                            if is_lost {
                                self.dxgi = None;
                                self.targets = discover_monitors();
                                self.init_backend();
                            } else {
                                tracing::warn!("DXGI capture failed ({err:#}), switching to GDI fallback");
                                self.dxgi = None;
                                self.gdi_fallback = true;
                            }
                        }
                    }
                }
            }

            // GDI fallback path
            let (w, h) = capture_gdi(&target, &mut self.scratch_bgra)?;
            self.cursor.overlay_cursor(
                &mut self.scratch_bgra,
                w,
                h,
                target.info.x,
                target.info.y,
            );
            let frame = CapturedFrame {
                width: w,
                height: h,
                bgra: self.scratch_bgra.clone(),
            };
            self.last_frame = Some(frame.clone());
            Ok(CaptureResult::Frame(frame))
        }
    }
}

#[cfg(windows)]
pub use win_impl::{enumerate_monitors, ScreenCapturer};
#[allow(unused_imports)]
#[cfg(windows)]
pub use win_impl::switch_to_input_desktop;

#[cfg(target_os = "macos")]
pub use crate::macos::{enumerate_monitors, ScreenCapturer};

#[cfg(not(any(windows, target_os = "macos")))]
pub fn enumerate_monitors() -> Vec<MonitorInfo> {
    vec![MonitorInfo {
        index: 0,
        name: "Display 1".into(),
        x: 0,
        y: 0,
        width: 1280,
        height: 720,
        is_primary: true,
    }]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enumerate_monitors_does_not_panic() {
        let mons = enumerate_monitors();
        assert!(!mons.is_empty());
    }
}
