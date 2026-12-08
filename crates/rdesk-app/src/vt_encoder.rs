//! macOS hardware H.264 encoder (VideoToolbox) via raw FFI.
//!
//! Real-time, Baseline profile, no frame reordering; output is converted from AVCC to
//! Annex-B with SPS/PPS prepended on every keyframe, matching the OpenH264 backend.

#![allow(non_upper_case_globals, non_snake_case)]

use std::ffi::c_void;
use std::sync::Mutex;

use anyhow::{anyhow, bail, Result};

type OSStatus = i32;
type CFTypeRef = *const c_void;
type CFStringRef = *const c_void;
type CFDictionaryRef = *const c_void;
type CFArrayRef = *const c_void;
type CFBooleanRef = *const c_void;
type VTCompressionSessionRef = *mut c_void;
type CVPixelBufferRef = *mut c_void;
type CVPixelBufferPoolRef = *mut c_void;
type CMSampleBufferRef = *mut c_void;
type CMFormatDescriptionRef = *mut c_void;
type CMBlockBufferRef = *mut c_void;

#[repr(C)]
#[derive(Clone, Copy)]
struct CMTime {
    value: i64,
    timescale: i32,
    flags: u32,
    epoch: i64,
}
const kCMTimeFlags_Valid: u32 = 1;
const INVALID_TIME: CMTime = CMTime { value: 0, timescale: 0, flags: 0, epoch: 0 };

type VTOutputCallback = extern "C" fn(*mut c_void, *mut c_void, OSStatus, u32, CMSampleBufferRef);

#[link(name = "VideoToolbox", kind = "framework")]
extern "C" {
    fn VTCompressionSessionCreate(
        allocator: *const c_void,
        width: i32,
        height: i32,
        codec_type: u32,
        encoder_specification: CFDictionaryRef,
        source_image_buffer_attributes: CFDictionaryRef,
        compressed_data_allocator: *const c_void,
        output_callback: VTOutputCallback,
        output_callback_ref_con: *mut c_void,
        session_out: *mut VTCompressionSessionRef,
    ) -> OSStatus;
    fn VTSessionSetProperty(session: *mut c_void, key: CFStringRef, value: CFTypeRef) -> OSStatus;
    fn VTCompressionSessionPrepareToEncodeFrames(session: VTCompressionSessionRef) -> OSStatus;
    fn VTCompressionSessionGetPixelBufferPool(session: VTCompressionSessionRef) -> CVPixelBufferPoolRef;
    fn VTCompressionSessionEncodeFrame(
        session: VTCompressionSessionRef,
        image_buffer: CVPixelBufferRef,
        pts: CMTime,
        duration: CMTime,
        frame_properties: CFDictionaryRef,
        source_frame_ref_con: *mut c_void,
        info_flags_out: *mut u32,
    ) -> OSStatus;
    fn VTCompressionSessionCompleteFrames(session: VTCompressionSessionRef, until: CMTime) -> OSStatus;
    fn VTCompressionSessionInvalidate(session: VTCompressionSessionRef);

    static kVTCompressionPropertyKey_RealTime: CFStringRef;
    static kVTCompressionPropertyKey_AllowFrameReordering: CFStringRef;
    static kVTCompressionPropertyKey_ProfileLevel: CFStringRef;
    static kVTCompressionPropertyKey_AverageBitRate: CFStringRef;
    static kVTCompressionPropertyKey_ExpectedFrameRate: CFStringRef;
    static kVTCompressionPropertyKey_MaxKeyFrameInterval: CFStringRef;
    static kVTProfileLevel_H264_Baseline_AutoLevel: CFStringRef;
    static kVTEncodeFrameOptionKey_ForceKeyFrame: CFStringRef;
    static kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder: CFStringRef;
}

#[link(name = "CoreVideo", kind = "framework")]
extern "C" {
    fn CVPixelBufferPoolCreatePixelBuffer(
        allocator: *const c_void,
        pool: CVPixelBufferPoolRef,
        out: *mut CVPixelBufferRef,
    ) -> i32;
    fn CVPixelBufferLockBaseAddress(pb: CVPixelBufferRef, flags: u64) -> i32;
    fn CVPixelBufferUnlockBaseAddress(pb: CVPixelBufferRef, flags: u64) -> i32;
    fn CVPixelBufferGetBaseAddress(pb: CVPixelBufferRef) -> *mut u8;
    fn CVPixelBufferGetBytesPerRow(pb: CVPixelBufferRef) -> usize;
    fn CVPixelBufferGetHeight(pb: CVPixelBufferRef) -> usize;

    static kCVPixelBufferPixelFormatTypeKey: CFStringRef;
    static kCVPixelBufferWidthKey: CFStringRef;
    static kCVPixelBufferHeightKey: CFStringRef;
    static kCVPixelBufferIOSurfacePropertiesKey: CFStringRef;
}

#[link(name = "CoreMedia", kind = "framework")]
extern "C" {
    fn CMSampleBufferDataIsReady(sb: CMSampleBufferRef) -> bool;
    fn CMSampleBufferGetSampleAttachmentsArray(sb: CMSampleBufferRef, create: bool) -> CFArrayRef;
    fn CMSampleBufferGetFormatDescription(sb: CMSampleBufferRef) -> CMFormatDescriptionRef;
    fn CMSampleBufferGetDataBuffer(sb: CMSampleBufferRef) -> CMBlockBufferRef;
    fn CMBlockBufferGetDataLength(bb: CMBlockBufferRef) -> usize;
    fn CMBlockBufferCopyDataBytes(bb: CMBlockBufferRef, offset: usize, len: usize, dst: *mut u8) -> OSStatus;
    fn CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
        desc: CMFormatDescriptionRef,
        index: usize,
        ptr_out: *mut *const u8,
        size_out: *mut usize,
        count_out: *mut usize,
        nal_header_len_out: *mut i32,
    ) -> OSStatus;

    static kCMSampleAttachmentKey_NotSync: CFStringRef;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFRelease(cf: CFTypeRef);
    fn CFNumberCreate(allocator: *const c_void, the_type: isize, value_ptr: *const c_void) -> CFTypeRef;
    fn CFDictionaryCreate(
        allocator: *const c_void,
        keys: *const *const c_void,
        values: *const *const c_void,
        num: isize,
        key_callbacks: *const c_void,
        value_callbacks: *const c_void,
    ) -> CFDictionaryRef;
    fn CFDictionaryGetValue(dict: CFDictionaryRef, key: *const c_void) -> *const c_void;
    fn CFArrayGetCount(arr: CFArrayRef) -> isize;
    fn CFArrayGetValueAtIndex(arr: CFArrayRef, idx: isize) -> *const c_void;
    fn CFBooleanGetValue(b: CFBooleanRef) -> bool;
    static kCFTypeDictionaryKeyCallBacks: c_void;
    static kCFTypeDictionaryValueCallBacks: c_void;
    static kCFBooleanTrue: CFBooleanRef;
    static kCFBooleanFalse: CFBooleanRef;
}

const kCFNumberSInt32Type: isize = 3;
const kCMVideoCodecType_H264: u32 = u32::from_be_bytes(*b"avc1");
const kCVPixelFormatType_32BGRA: u32 = u32::from_be_bytes(*b"BGRA");

/// Owned CoreFoundation object released on drop.
struct Cf(CFTypeRef);
impl Drop for Cf {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CFRelease(self.0) }
        }
    }
}

fn cf_i32(v: i32) -> Cf {
    Cf(unsafe { CFNumberCreate(std::ptr::null(), kCFNumberSInt32Type, &v as *const i32 as *const c_void) })
}

fn cf_dict(pairs: &[(CFStringRef, CFTypeRef)]) -> Cf {
    let keys: Vec<*const c_void> = pairs.iter().map(|p| p.0).collect();
    let vals: Vec<*const c_void> = pairs.iter().map(|p| p.1).collect();
    Cf(unsafe {
        CFDictionaryCreate(
            std::ptr::null(),
            keys.as_ptr(),
            vals.as_ptr(),
            pairs.len() as isize,
            &kCFTypeDictionaryKeyCallBacks as *const c_void,
            &kCFTypeDictionaryValueCallBacks as *const c_void,
        )
    })
}

#[derive(Default)]
struct Output {
    data: Vec<u8>,
    keyframe: bool,
    error: Option<OSStatus>,
}

pub struct VtH264Encoder {
    session: VTCompressionSessionRef,
    output: Box<Mutex<Output>>,
    width: u32,
    height: u32,
    fps: u32,
    frame_index: i64,
}

// The session is only used from the capture/encode thread that owns the encoder.
unsafe impl Send for VtH264Encoder {}

extern "C" fn on_encoded(
    refcon: *mut c_void,
    _frame_refcon: *mut c_void,
    status: OSStatus,
    _flags: u32,
    sb: CMSampleBufferRef,
) {
    let out = unsafe { &*(refcon as *const Mutex<Output>) };
    let mut out = out.lock().unwrap();
    if status != 0 {
        out.error = Some(status);
        return;
    }
    if sb.is_null() || !unsafe { CMSampleBufferDataIsReady(sb) } {
        return; // frame dropped by the encoder
    }
    unsafe {
        // Keyframe unless the sample is marked NotSync.
        let mut keyframe = true;
        let atts = CMSampleBufferGetSampleAttachmentsArray(sb, false);
        if !atts.is_null() && CFArrayGetCount(atts) > 0 {
            let dict = CFArrayGetValueAtIndex(atts, 0);
            let not_sync = CFDictionaryGetValue(dict, kCMSampleAttachmentKey_NotSync);
            if !not_sync.is_null() && CFBooleanGetValue(not_sync) {
                keyframe = false;
            }
        }

        const START: [u8; 4] = [0, 0, 0, 1];
        if keyframe {
            let fmt = CMSampleBufferGetFormatDescription(sb);
            let mut count = 0usize;
            let mut nal_len = 0i32;
            let mut p: *const u8 = std::ptr::null();
            let mut sz = 0usize;
            if CMVideoFormatDescriptionGetH264ParameterSetAtIndex(fmt, 0, &mut p, &mut sz, &mut count, &mut nal_len) == 0 {
                for i in 0..count {
                    if CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                        fmt, i, &mut p, &mut sz, std::ptr::null_mut(), std::ptr::null_mut(),
                    ) == 0
                    {
                        out.data.extend_from_slice(&START);
                        out.data.extend_from_slice(std::slice::from_raw_parts(p, sz));
                    }
                }
            }
        }

        let bb = CMSampleBufferGetDataBuffer(sb);
        let len = CMBlockBufferGetDataLength(bb);
        let mut avcc = vec![0u8; len];
        if CMBlockBufferCopyDataBytes(bb, 0, len, avcc.as_mut_ptr()) != 0 {
            out.error = Some(-1);
            return;
        }
        // AVCC (4-byte big-endian lengths) → Annex-B start codes.
        let mut i = 0usize;
        while i + 4 <= avcc.len() {
            let n = u32::from_be_bytes([avcc[i], avcc[i + 1], avcc[i + 2], avcc[i + 3]]) as usize;
            i += 4;
            if i + n > avcc.len() {
                break;
            }
            out.data.extend_from_slice(&START);
            out.data.extend_from_slice(&avcc[i..i + n]);
            i += n;
        }
        out.keyframe |= keyframe;
    }
}

impl VtH264Encoder {
    pub fn try_new(width: u32, height: u32, fps: u32, bitrate_kbps: u32) -> Result<Self> {
        let output: Box<Mutex<Output>> = Box::default();
        let mut session: VTCompressionSessionRef = std::ptr::null_mut();
        unsafe {
            let spec = cf_dict(&[(kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder, kCFBooleanTrue)]);
            let fmt = cf_i32(kCVPixelFormatType_32BGRA as i32);
            let w = cf_i32(width as i32);
            let h = cf_i32(height as i32);
            let iosurface = cf_dict(&[]);
            let attrs = cf_dict(&[
                (kCVPixelBufferPixelFormatTypeKey, fmt.0),
                (kCVPixelBufferWidthKey, w.0),
                (kCVPixelBufferHeightKey, h.0),
                (kCVPixelBufferIOSurfacePropertiesKey, iosurface.0),
            ]);
            let st = VTCompressionSessionCreate(
                std::ptr::null(),
                width as i32,
                height as i32,
                kCMVideoCodecType_H264,
                spec.0,
                attrs.0,
                std::ptr::null(),
                on_encoded,
                &*output as *const Mutex<Output> as *mut c_void,
                &mut session,
            );
            if st != 0 || session.is_null() {
                bail!("VTCompressionSessionCreate failed ({st})");
            }
        }
        let mut enc = Self { session, output, width, height, fps: fps.max(1), frame_index: 0 };
        unsafe {
            let s = enc.session;
            VTSessionSetProperty(s, kVTCompressionPropertyKey_RealTime, kCFBooleanTrue);
            VTSessionSetProperty(s, kVTCompressionPropertyKey_AllowFrameReordering, kCFBooleanFalse);
            VTSessionSetProperty(s, kVTCompressionPropertyKey_ProfileLevel, kVTProfileLevel_H264_Baseline_AutoLevel);
            // Keyframes are mostly requested on demand; keep a long safety interval.
            let gop = cf_i32((enc.fps * 10) as i32);
            VTSessionSetProperty(s, kVTCompressionPropertyKey_MaxKeyFrameInterval, gop.0);
            let st = VTCompressionSessionPrepareToEncodeFrames(s);
            if st != 0 {
                bail!("VTCompressionSessionPrepareToEncodeFrames failed ({st})");
            }
        }
        enc.set_rate(fps, bitrate_kbps);
        Ok(enc)
    }

    pub fn set_rate(&mut self, fps: u32, bitrate_kbps: u32) {
        self.fps = fps.max(1);
        unsafe {
            let br = cf_i32((bitrate_kbps.max(200) * 1000) as i32);
            VTSessionSetProperty(self.session, kVTCompressionPropertyKey_AverageBitRate, br.0);
            let f = cf_i32(self.fps as i32);
            VTSessionSetProperty(self.session, kVTCompressionPropertyKey_ExpectedFrameRate, f.0);
        }
    }

    /// Encodes one tightly packed BGRA frame; returns (annexb, is_keyframe), or None if dropped.
    pub fn encode_bgra(&mut self, bgra: &[u8], force_keyframe: bool) -> Result<Option<(Vec<u8>, bool)>> {
        let (w, h) = (self.width as usize, self.height as usize);
        if bgra.len() < w * h * 4 {
            bail!("frame buffer too small");
        }
        unsafe {
            let pool = VTCompressionSessionGetPixelBufferPool(self.session);
            if pool.is_null() {
                bail!("VideoToolbox pixel buffer pool unavailable");
            }
            let mut pb: CVPixelBufferRef = std::ptr::null_mut();
            if CVPixelBufferPoolCreatePixelBuffer(std::ptr::null(), pool, &mut pb) != 0 || pb.is_null() {
                bail!("CVPixelBufferPoolCreatePixelBuffer failed");
            }
            let _pb_guard = Cf(pb as CFTypeRef);
            CVPixelBufferLockBaseAddress(pb, 0);
            let base = CVPixelBufferGetBaseAddress(pb);
            let stride = CVPixelBufferGetBytesPerRow(pb);
            let rows = CVPixelBufferGetHeight(pb).min(h);
            for y in 0..rows {
                std::ptr::copy_nonoverlapping(bgra.as_ptr().add(y * w * 4), base.add(y * stride), w * 4);
            }
            CVPixelBufferUnlockBaseAddress(pb, 0);

            *self.output.lock().unwrap() = Output::default();
            let pts = CMTime { value: self.frame_index, timescale: self.fps as i32, flags: kCMTimeFlags_Valid, epoch: 0 };
            self.frame_index += 1;
            let props = if force_keyframe {
                Some(cf_dict(&[(kVTEncodeFrameOptionKey_ForceKeyFrame, kCFBooleanTrue)]))
            } else {
                None
            };
            let st = VTCompressionSessionEncodeFrame(
                self.session,
                pb,
                pts,
                INVALID_TIME,
                props.as_ref().map_or(std::ptr::null(), |d| d.0),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
            if st != 0 {
                bail!("VTCompressionSessionEncodeFrame failed ({st})");
            }
            // Flush synchronously: real-time, no reordering → exactly this frame comes out.
            VTCompressionSessionCompleteFrames(self.session, INVALID_TIME);
        }
        let out = std::mem::take(&mut *self.output.lock().unwrap());
        if let Some(e) = out.error {
            return Err(anyhow!("VideoToolbox encode callback error ({e})"));
        }
        if out.data.is_empty() {
            return Ok(None);
        }
        Ok(Some((out.data, out.keyframe)))
    }
}

impl Drop for VtH264Encoder {
    fn drop(&mut self) {
        unsafe {
            VTCompressionSessionInvalidate(self.session);
            CFRelease(self.session as CFTypeRef);
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::codec::{VideoDecoder, VideoEncoder};

    /// VideoToolbox output must decode with OpenH264 (what Windows viewers use).
    #[test]
    fn videotoolbox_output_decodes_with_openh264() {
        let (w, h) = (640u32, 360u32);
        let mut enc = VideoEncoder::new(w, h, 30, 2000).unwrap();
        assert_eq!(enc.backend_name(), "H.264 HW (VideoToolbox)");
        let mut dec = VideoDecoder::new().unwrap();
        let mut decoded = 0;
        let mut saw_keyframe = false;
        for i in 0..10u32 {
            let mut bgra = vec![0u8; (w * h * 4) as usize];
            for (p, px) in bgra.chunks_exact_mut(4).enumerate() {
                let x = (p as u32 % w + i * 7) as u8;
                px.copy_from_slice(&[x, (p as u32 / w) as u8, 128, 255]);
            }
            if let Some(chunk) = enc.encode_bgra(&bgra, w, h).unwrap() {
                saw_keyframe |= chunk.is_keyframe;
                if dec.decode(chunk.codec, chunk.width, chunk.height, &chunk.data).unwrap().is_some() {
                    decoded += 1;
                }
            }
        }
        assert!(saw_keyframe, "first frame must be a keyframe");
        assert!(decoded >= 8, "decoded only {decoded}/10 frames");
    }
}
