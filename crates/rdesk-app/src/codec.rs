use anyhow::{anyhow, bail, Result};
use openh264::decoder::Decoder as OhDecoder;
use openh264::encoder::{
    BitRate, Encoder as OhEncoder, EncoderConfig, FrameRate, IntraFramePeriod, Profile,
    RateControlMode, UsageType, VuiConfig,
};
use openh264::formats::{BgraSliceU8, YUVBuffer, YUVSource};
use openh264::OpenH264API;
use rdesk_core::protocol::VideoCodec;

#[derive(Debug, Clone)]
pub struct EncodedVideoChunk {
    pub codec: VideoCodec,
    pub width: u32,
    pub height: u32,
    pub is_keyframe: bool,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct DecodedRgbaFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

fn ensure_even_bgra(src: &[u8], w: u32, h: u32) -> (u32, u32, Vec<u8>) {
    let ew = (w & !1).max(2);
    let eh = (h & !1).max(2);
    if ew == w && eh == h {
        return (ew, eh, src.to_vec());
    }
    let mut out = vec![0u8; (ew * eh * 4) as usize];
    let src_stride = (w * 4) as usize;
    let dst_stride = (ew * 4) as usize;
    for y in 0..eh as usize {
        let s = &src[y * src_stride..y * src_stride + dst_stride];
        let d = &mut out[y * dst_stride..(y + 1) * dst_stride];
        d.copy_from_slice(s);
    }
    (ew, eh, out)
}

#[cfg(windows)]
fn bgra_to_nv12(bgra: &[u8], w: usize, h: usize) -> Vec<u8> {
    let y_size = w * h;
    let mut nv12 = vec![0u8; y_size + y_size / 2];
    let (y_plane, uv_plane) = nv12.split_at_mut(y_size);

    for row in 0..h {
        let row_bgra = &bgra[row * w * 4..(row + 1) * w * 4];
        let row_y = &mut y_plane[row * w..(row + 1) * w];
        for col in 0..w {
            let p = col * 4;
            let b = row_bgra[p] as i32;
            let g = row_bgra[p + 1] as i32;
            let r = row_bgra[p + 2] as i32;
            // BT.601 studio-swing YUV for Media Foundation NV12 compatibility
            let y = ((66 * r + 129 * g + 25 * b + 128) >> 8) + 16;
            row_y[col] = y.clamp(0, 255) as u8;
        }
    }

    for row in (0..h).step_by(2) {
        let r0 = &bgra[row * w * 4..(row + 1) * w * 4];
        let r1 = &bgra[(row + 1) * w * 4..(row + 2) * w * 4];
        let uv_row = &mut uv_plane[(row / 2) * w..(row / 2 + 1) * w];
        for col in (0..w).step_by(2) {
            let p0 = col * 4;
            let p1 = (col + 1) * 4;
            let b = (r0[p0] as i32 + r0[p1] as i32 + r1[p0] as i32 + r1[p1] as i32) >> 2;
            let g = (r0[p0 + 1] as i32 + r0[p1 + 1] as i32 + r1[p0 + 1] as i32 + r1[p1 + 1] as i32) >> 2;
            let r = (r0[p0 + 2] as i32 + r0[p1 + 2] as i32 + r1[p0 + 2] as i32 + r1[p1 + 2] as i32) >> 2;
            let u = ((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128;
            let v = ((112 * r - 94 * g - 18 * b + 128) >> 8) + 128;
            uv_row[col] = u.clamp(0, 255) as u8;
            uv_row[col + 1] = v.clamp(0, 255) as u8;
        }
    }

    nv12
}

#[cfg(windows)]
mod mf_hw {
    use super::*;
    use std::ptr;
    use windows::core::{Interface, VARIANT};
    use windows::Win32::Media::MediaFoundation::{
        eAVEncCommonRateControlMode_CBR, eAVEncH264VProfile_Base, CODECAPI_AVEncCommonMeanBitRate,
        CODECAPI_AVEncCommonRateControlMode, CODECAPI_AVEncMPVDefaultBPictureCount,
        CODECAPI_AVEncMPVGOPSize, CODECAPI_AVEncVideoForceKeyFrame, CODECAPI_AVLowLatencyMode,
        ICodecAPI, IMFActivate, IMFMediaEventGenerator, IMFMediaType, IMFSample,
        IMFTransform, METransformHaveOutput, METransformNeedInput, MFCreateMediaType,
        MFCreateMemoryBuffer, MFCreateSample, MFStartup, MFTEnumEx, MFVideoFormat_H264,
        MFVideoFormat_NV12, MFVideoInterlace_Progressive, MFT_CATEGORY_VIDEO_ENCODER,
        MFT_ENUM_FLAG_ASYNCMFT, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER,
        MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
        MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFT_REGISTER_TYPE_INFO,
        MFSTARTUP_NOSOCKET, MF_EVENT_FLAG_NONE, MF_MT_AVG_BITRATE, MF_MT_DEFAULT_STRIDE,
        MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE,
        MF_MT_MPEG2_PROFILE, MF_MT_SUBTYPE, MF_TRANSFORM_ASYNC, MF_TRANSFORM_ASYNC_UNLOCK,
        MF_VERSION, MFMediaType_Video,
    };
    use windows::Win32::System::Com::{
        CoInitializeEx, CoTaskMemFree, COINIT_MULTITHREADED,
    };

    fn pack_u32_pair(hi: u32, lo: u32) -> u64 {
        ((hi as u64) << 32) | (lo as u64)
    }

    pub struct MfH264Encoder {
        transform: IMFTransform,
        codec_api: Option<ICodecAPI>,
        event_gen: Option<IMFMediaEventGenerator>,
        is_async: bool,
        provides_samples: bool,
        fps: u32,
        bitrate_kbps: u32,
        frame_index: u64,
    }

    impl MfH264Encoder {
        pub fn try_new(width: u32, height: u32, fps: u32, bitrate_kbps: u32) -> Result<Self> {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET)?;

                let in_info = MFT_REGISTER_TYPE_INFO {
                    guidMajorType: MFMediaType_Video,
                    guidSubtype: MFVideoFormat_NV12,
                };
                let out_info = MFT_REGISTER_TYPE_INFO {
                    guidMajorType: MFMediaType_Video,
                    guidSubtype: MFVideoFormat_H264,
                };
                let flags = MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_ASYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER;
                let mut activates_ptr: *mut Option<IMFActivate> = ptr::null_mut();
                let mut count: u32 = 0;

                MFTEnumEx(
                    MFT_CATEGORY_VIDEO_ENCODER,
                    flags,
                    Some(&in_info),
                    Some(&out_info),
                    &mut activates_ptr,
                    &mut count,
                )?;

                if count == 0 || activates_ptr.is_null() {
                    bail!("no hardware H.264 MFT available");
                }

                let mut chosen: Option<IMFTransform> = None;
                for i in 0..(count as usize) {
                    let act_slot = &mut *activates_ptr.add(i);
                    if chosen.is_none() {
                        if let Some(act) = act_slot.as_ref() {
                            if let Ok(mft) = act.ActivateObject::<IMFTransform>() {
                                chosen = Some(mft);
                            }
                        }
                    }
                    ptr::drop_in_place(act_slot);
                }
                CoTaskMemFree(Some(activates_ptr as *const _));

                let transform = chosen.ok_or_else(|| anyhow!("failed activating hardware H.264 MFT"))?;
                let mut is_async = false;
                if let Ok(attrs) = transform.GetAttributes() {
                    if attrs.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0 {
                        attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
                        is_async = true;
                    }
                }

                let codec_api = transform.cast::<ICodecAPI>().ok();
                if let Some(api) = &codec_api {
                    let _ = api.SetValue(&CODECAPI_AVLowLatencyMode, &VARIANT::from(true));
                    let _ = api.SetValue(
                        &CODECAPI_AVEncCommonRateControlMode,
                        &VARIANT::from(eAVEncCommonRateControlMode_CBR.0 as u32),
                    );
                    let _ = api.SetValue(
                        &CODECAPI_AVEncCommonMeanBitRate,
                        &VARIANT::from(bitrate_kbps * 1000),
                    );
                    let _ = api.SetValue(&CODECAPI_AVEncMPVDefaultBPictureCount, &VARIANT::from(0u32));
                    let _ = api.SetValue(&CODECAPI_AVEncMPVGOPSize, &VARIANT::from((fps * 2).max(30)));
                }

                // Output type: H.264 Baseline
                let out_mt: IMFMediaType = MFCreateMediaType()?;
                out_mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
                out_mt.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
                out_mt.SetUINT32(&MF_MT_AVG_BITRATE, bitrate_kbps * 1000)?;
                out_mt.SetUINT64(&MF_MT_FRAME_SIZE, pack_u32_pair(width, height))?;
                out_mt.SetUINT64(&MF_MT_FRAME_RATE, pack_u32_pair(fps.max(1), 1))?;
                out_mt.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
                out_mt.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_Base.0 as u32)?;
                transform.SetOutputType(0, &out_mt, 0)?;

                // Input type: NV12
                let in_mt: IMFMediaType = MFCreateMediaType()?;
                in_mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
                in_mt.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
                in_mt.SetUINT64(&MF_MT_FRAME_SIZE, pack_u32_pair(width, height))?;
                in_mt.SetUINT64(&MF_MT_FRAME_RATE, pack_u32_pair(fps.max(1), 1))?;
                in_mt.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
                in_mt.SetUINT32(&MF_MT_DEFAULT_STRIDE, width)?;
                transform.SetInputType(0, &in_mt, 0)?;

                let out_stream_info = transform.GetOutputStreamInfo(0)?;
                let provides_samples =
                    (out_stream_info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32)) != 0;

                let event_gen = if is_async {
                    Some(transform.cast::<IMFMediaEventGenerator>()?)
                } else {
                    None
                };

                transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
                transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;

                Ok(Self {
                    transform,
                    codec_api,
                    event_gen,
                    is_async,
                    provides_samples,
                    fps: fps.max(1),
                    bitrate_kbps,
                    frame_index: 0,
                })
            }
        }

        pub fn force_keyframe(&self) {
            if let Some(api) = &self.codec_api {
                unsafe {
                    let _ = api.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &VARIANT::from(1u32));
                }
            }
        }

        pub fn set_bitrate_kbps(&mut self, bitrate_kbps: u32) {
            self.bitrate_kbps = bitrate_kbps;
            if let Some(api) = &self.codec_api {
                unsafe {
                    let _ = api.SetValue(
                        &CODECAPI_AVEncCommonMeanBitRate,
                        &VARIANT::from(bitrate_kbps * 1000),
                    );
                }
            }
        }

        pub fn encode_nv12(&mut self, nv12: &[u8]) -> Result<Vec<u8>> {
            unsafe {
                if self.is_async {
                    if let Some(eg) = &self.event_gen {
                        for _ in 0..8 {
                            let ev = eg.GetEvent(MF_EVENT_FLAG_NONE)?;
                            let etype = ev.GetType()?;
                            if etype == METransformNeedInput.0 as u32 {
                                break;
                            }
                            if etype == METransformHaveOutput.0 as u32 {
                                let _ = self.drain_output();
                            }
                        }
                    }
                }

                let sample: IMFSample = MFCreateSample()?;
                let buf = MFCreateMemoryBuffer(nv12.len() as u32)?;
                let mut ptr_dst: *mut u8 = ptr::null_mut();
                buf.Lock(&mut ptr_dst, None, None)?;
                std::ptr::copy_nonoverlapping(nv12.as_ptr(), ptr_dst, nv12.len());
                buf.Unlock()?;
                buf.SetCurrentLength(nv12.len() as u32)?;
                sample.AddBuffer(&buf)?;

                let dur_100ns = (10_000_000u64 / self.fps as u64) as i64;
                sample.SetSampleTime(self.frame_index as i64 * dur_100ns)?;
                sample.SetSampleDuration(dur_100ns)?;
                self.frame_index += 1;

                self.transform.ProcessInput(0, &sample, 0)?;

                if self.is_async {
                    if let Some(eg) = &self.event_gen {
                        for _ in 0..16 {
                            let ev = eg.GetEvent(MF_EVENT_FLAG_NONE)?;
                            let etype = ev.GetType()?;
                            if etype == METransformHaveOutput.0 as u32 {
                                return self.drain_output();
                            }
                        }
                    }
                    Ok(Vec::new())
                } else {
                    self.drain_output()
                }
            }
        }

        unsafe fn drain_output(&self) -> Result<Vec<u8>> {
            let mut out_bytes = Vec::new();
            let mut status: u32 = 0;

            let out_sample = if self.provides_samples {
                None
            } else {
                let s: IMFSample = MFCreateSample()?;
                let info = self.transform.GetOutputStreamInfo(0)?;
                let b = MFCreateMemoryBuffer(info.cbSize.max(512 * 1024))?;
                s.AddBuffer(&b)?;
                Some(s)
            };

            let mut odb = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: std::mem::ManuallyDrop::new(out_sample),
                dwStatus: 0,
                pEvents: std::mem::ManuallyDrop::new(None),
            }];

            let res = self.transform.ProcessOutput(0, &mut odb, &mut status);
            let sample_opt = std::mem::ManuallyDrop::take(&mut odb[0].pSample);
            let _events_opt = std::mem::ManuallyDrop::take(&mut odb[0].pEvents);

            if res.is_ok() {
                if let Some(sample) = sample_opt {
                    let buf = sample.ConvertToContiguousBuffer()?;
                    let mut p: *mut u8 = ptr::null_mut();
                    let mut cur_len: u32 = 0;
                    buf.Lock(&mut p, None, Some(&mut cur_len))?;
                    let slice = std::slice::from_raw_parts(p, cur_len as usize);
                    out_bytes.extend_from_slice(slice);
                    buf.Unlock()?;
                }
            }
            Ok(out_bytes)
        }
    }
}

fn contains_idr_nal(annex_b: &[u8]) -> bool {
    for nal in openh264::nal_units(annex_b) {
        let stripped = if nal.starts_with(&[0, 0, 0, 1]) {
            &nal[4..]
        } else if nal.starts_with(&[0, 0, 1]) {
            &nal[3..]
        } else {
            nal
        };
        if let Some(&first) = stripped.first() {
            let nal_type = first & 0x1F;
            if nal_type == 5 || nal_type == 7 {
                return true;
            }
        }
    }
    false
}

enum EncoderBackend {
    #[cfg(windows)]
    MediaFoundationHw(mf_hw::MfH264Encoder),
    #[cfg(target_os = "macos")]
    VideoToolbox(crate::vt_encoder::VtH264Encoder),
    OpenH264(OhEncoder),
}

pub struct VideoEncoder {
    backend: EncoderBackend,
    width: u32,
    height: u32,
    fps: u32,
    bitrate_kbps: u32,
    force_next_idr: bool,
    prefer_hw: bool,
}

impl VideoEncoder {
    pub fn new(width: u32, height: u32, fps: u32, bitrate_kbps: u32) -> Result<Self> {
        let ew = (width & !1).max(2);
        let eh = (height & !1).max(2);
        let backend = Self::create_backend(ew, eh, fps, bitrate_kbps, true)?;
        Ok(Self {
            backend,
            width: ew,
            height: eh,
            fps: fps.max(1),
            bitrate_kbps: bitrate_kbps.max(200),
            force_next_idr: true,
            prefer_hw: true,
        })
    }

    fn create_backend(
        width: u32,
        height: u32,
        fps: u32,
        bitrate_kbps: u32,
        prefer_hw: bool,
    ) -> Result<EncoderBackend> {
        #[cfg(windows)]
        if prefer_hw {
            if let Ok(mf) = mf_hw::MfH264Encoder::try_new(width, height, fps, bitrate_kbps) {
                tracing::info!("using Media Foundation hardware H.264 encoder ({width}x{height})");
                return Ok(EncoderBackend::MediaFoundationHw(mf));
            }
        }
        #[cfg(target_os = "macos")]
        if prefer_hw {
            match crate::vt_encoder::VtH264Encoder::try_new(width, height, fps, bitrate_kbps) {
                Ok(vt) => {
                    tracing::info!("using VideoToolbox hardware H.264 encoder ({width}x{height})");
                    return Ok(EncoderBackend::VideoToolbox(vt));
                }
                Err(e) => tracing::warn!("VideoToolbox unavailable ({e:#}); using OpenH264"),
            }
        }
        let cfg = EncoderConfig::new()
            .usage_type(UsageType::ScreenContentRealTime)
            .profile(Profile::Baseline)
            .rate_control_mode(RateControlMode::Bitrate)
            .bitrate(BitRate::from_bps(bitrate_kbps.saturating_mul(1000)))
            .max_frame_rate(FrameRate::from_hz(fps.max(1) as f32))
            .intra_frame_period(IntraFramePeriod::from_num_frames((fps * 2).max(30)))
            .adaptive_quantization(false)
            .background_detection(false)
            .vui(VuiConfig::srgb())
            .debug(false);
        let enc = OhEncoder::with_api_config(OpenH264API::from_source(), cfg)
            .map_err(|e| anyhow!("OpenH264 init failed: {e}"))?;
        tracing::info!("using OpenH264 software H.264 encoder ({width}x{height})");
        Ok(EncoderBackend::OpenH264(enc))
    }

    pub fn backend_name(&self) -> &'static str {
        match self.backend {
            #[cfg(windows)]
            EncoderBackend::MediaFoundationHw(_) => "H.264 HW (MF)",
            #[cfg(target_os = "macos")]
            EncoderBackend::VideoToolbox(_) => "H.264 HW (VideoToolbox)",
            EncoderBackend::OpenH264(_) => "H.264 SW (OpenH264)",
        }
    }

    pub fn force_keyframe(&mut self) {
        self.force_next_idr = true;
    }

    pub fn update_rate(&mut self, fps: u32, bitrate_kbps: u32) {
        let fps = fps.clamp(5, 60);
        let kbps = bitrate_kbps.clamp(300, 15_000);
        if (kbps as i32 - self.bitrate_kbps as i32).abs() < 150 && fps == self.fps {
            return;
        }
        self.fps = fps;
        self.bitrate_kbps = kbps;
        match &mut self.backend {
            #[cfg(windows)]
            EncoderBackend::MediaFoundationHw(mf) => mf.set_bitrate_kbps(kbps),
            #[cfg(target_os = "macos")]
            EncoderBackend::VideoToolbox(vt) => vt.set_rate(fps, kbps),
            EncoderBackend::OpenH264(_) => {
                if let Ok(b) = Self::create_backend(self.width, self.height, fps, kbps, false) {
                    self.backend = b;
                    self.force_next_idr = true;
                }
            }
        }
    }

    pub fn encode_bgra(&mut self, bgra: &[u8], width: u32, height: u32) -> Result<Option<EncodedVideoChunk>> {
        let (ew, eh, aligned_bgra) = ensure_even_bgra(bgra, width, height);
        if ew != self.width || eh != self.height {
            self.width = ew;
            self.height = eh;
            self.backend = Self::create_backend(ew, eh, self.fps, self.bitrate_kbps, self.prefer_hw)?;
            self.force_next_idr = true;
        }

        #[cfg(windows)]
        if let EncoderBackend::MediaFoundationHw(mf) = &mut self.backend {
            if self.force_next_idr {
                mf.force_keyframe();
            }
            let nv12 = bgra_to_nv12(&aligned_bgra, ew as usize, eh as usize);
            match mf.encode_nv12(&nv12) {
                Ok(data) if !data.is_empty() => {
                    let is_kf = self.force_next_idr || contains_idr_nal(&data);
                    self.force_next_idr = false;
                    return Ok(Some(EncodedVideoChunk {
                        codec: VideoCodec::H264AnnexB,
                        width: ew,
                        height: eh,
                        is_keyframe: is_kf,
                        data,
                    }));
                }
                Ok(_) => return Ok(None),
                Err(e) => {
                    tracing::warn!("Media Foundation HW encode failed ({e:#}), falling back to OpenH264");
                    self.prefer_hw = false;
                    self.backend = Self::create_backend(ew, eh, self.fps, self.bitrate_kbps, false)?;
                    self.force_next_idr = true;
                }
            }
        }

        #[cfg(target_os = "macos")]
        if let EncoderBackend::VideoToolbox(vt) = &mut self.backend {
            match vt.encode_bgra(&aligned_bgra, self.force_next_idr) {
                Ok(Some((data, kf))) => {
                    self.force_next_idr = false;
                    return Ok(Some(EncodedVideoChunk {
                        codec: VideoCodec::H264AnnexB,
                        width: ew,
                        height: eh,
                        is_keyframe: kf,
                        data,
                    }));
                }
                Ok(None) => return Ok(None),
                Err(e) => {
                    tracing::warn!("VideoToolbox encode failed ({e:#}), falling back to OpenH264");
                    self.prefer_hw = false;
                    self.backend = Self::create_backend(ew, eh, self.fps, self.bitrate_kbps, false)?;
                    self.force_next_idr = true;
                }
            }
        }

        let EncoderBackend::OpenH264(enc) = &mut self.backend else {
            unreachable!();
        };

        if self.force_next_idr {
            enc.force_intra_frame();
        }
        let rgb_src = BgraSliceU8::new(&aligned_bgra, (ew as usize, eh as usize));
        let yuv = YUVBuffer::from_rgb_source(rgb_src);
        let bitstream = enc.encode(&yuv).map_err(|e| anyhow!("OpenH264 encode: {e}"))?;
        let data = bitstream.to_vec();
        if data.is_empty() {
            return Ok(None);
        }
        let is_kf = self.force_next_idr || contains_idr_nal(&data);
        self.force_next_idr = false;

        Ok(Some(EncodedVideoChunk {
            codec: VideoCodec::H264AnnexB,
            width: ew,
            height: eh,
            is_keyframe: is_kf,
            data,
        }))
    }
}

pub struct VideoDecoder {
    h264: OhDecoder,
}

impl VideoDecoder {
    pub fn new() -> Result<Self> {
        let h264 = OhDecoder::new().map_err(|e| anyhow!("OpenH264 decoder init: {e}"))?;
        Ok(Self { h264 })
    }

    pub fn decode(
        &mut self,
        codec: VideoCodec,
        width: u32,
        height: u32,
        data: &[u8],
    ) -> Result<Option<DecodedRgbaFrame>> {
        match codec {
            VideoCodec::H264AnnexB | VideoCodec::Vp8 => {
                let mut latest: Option<DecodedRgbaFrame> = None;
                for nal in openh264::nal_units(data) {
                    if let Ok(Some(yuv)) = self.h264.decode(nal) {
                        let (w, h) = yuv.dimensions();
                        let mut rgba = vec![0u8; yuv.rgba8_len()];
                        yuv.write_rgba8(&mut rgba);
                        latest = Some(DecodedRgbaFrame {
                            width: w as u32,
                            height: h as u32,
                            rgba,
                        });
                    }
                }
                if latest.is_none() {
                    if let Ok(Some(yuv)) = self.h264.decode(data) {
                        let (w, h) = yuv.dimensions();
                        let mut rgba = vec![0u8; yuv.rgba8_len()];
                        yuv.write_rgba8(&mut rgba);
                        latest = Some(DecodedRgbaFrame {
                            width: w as u32,
                            height: h as u32,
                            rgba,
                        });
                    }
                }
                Ok(latest)
            }
            VideoCodec::BgraZstd => {
                let bgra = zstd::decode_all(data)?;
                let mut rgba = bgra;
                for px in rgba.chunks_exact_mut(4) {
                    px.swap(0, 2);
                    px[3] = 255;
                }
                Ok(Some(DecodedRgbaFrame {
                    width,
                    height,
                    rgba,
                }))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn openh264_roundtrip_synthetic_screen() {
        let w = 640u32;
        let h = 360u32;
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let idx = ((y * w + x) * 4) as usize;
                bgra[idx] = ((x * 2) % 255) as u8;
                bgra[idx + 1] = ((y * 2) % 255) as u8;
                bgra[idx + 2] = 200;
                bgra[idx + 3] = 255;
            }
        }

        let mut enc = VideoEncoder {
            backend: VideoEncoder::create_backend(w, h, 30, 1500, false).unwrap(),
            width: w,
            height: h,
            fps: 30,
            bitrate_kbps: 1500,
            force_next_idr: true,
            prefer_hw: false,
        };
        let mut dec = VideoDecoder::new().unwrap();

        let chunk = enc.encode_bgra(&bgra, w, h).unwrap().unwrap();
        assert!(chunk.is_keyframe);
        let decoded = dec
            .decode(chunk.codec, chunk.width, chunk.height, &chunk.data)
            .unwrap()
            .unwrap();
        assert_eq!(decoded.width, w);
        assert_eq!(decoded.height, h);
        assert_eq!(decoded.rgba.len(), (w * h * 4) as usize);
    }

    #[test]
    fn auto_encoder_selects_hw_or_sw_and_decodes() {
        let w = 640u32;
        let h = 360u32;
        let bgra = vec![128u8; (w * h * 4) as usize];
        let mut enc = VideoEncoder::new(w, h, 30, 1500).unwrap();
        let _name = enc.backend_name();
        let mut dec = VideoDecoder::new().unwrap();
        if let Some(chunk) = enc.encode_bgra(&bgra, w, h).unwrap() {
            let _ = dec.decode(chunk.codec, chunk.width, chunk.height, &chunk.data);
        }
    }
}
