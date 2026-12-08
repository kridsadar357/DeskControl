use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::Duration;

use rdesk_core::protocol::AudioPacket;

#[cfg(windows)]
mod win_impl {
    use super::*;
    use std::ptr;
    use std::sync::mpsc as std_mpsc;
    use windows::Win32::Media::Audio::{
        eConsole, eRender, IAudioCaptureClient, IAudioClient, IAudioRenderClient,
        IMMDeviceEnumerator, MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_SILENT,
        AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
        AUDCLNT_STREAMFLAGS_LOOPBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, WAVEFORMATEX,
    };
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, COINIT_MULTITHREADED,
    };

    const TARGET_SAMPLE_RATE: u32 = 48_000;
    const TARGET_CHANNELS: u16 = 2;
    const TARGET_BITS: u16 = 16;

    fn pcm16_format() -> WAVEFORMATEX {
        let block_align = TARGET_CHANNELS * (TARGET_BITS / 8);
        WAVEFORMATEX {
            wFormatTag: 1, // WAVE_FORMAT_PCM
            nChannels: TARGET_CHANNELS,
            nSamplesPerSec: TARGET_SAMPLE_RATE,
            nAvgBytesPerSec: TARGET_SAMPLE_RATE * block_align as u32,
            nBlockAlign: block_align,
            wBitsPerSample: TARGET_BITS,
            cbSize: 0,
        }
    }

    pub struct HostAudioCapture {
        enabled: Arc<AtomicBool>,
        stop: Arc<AtomicBool>,
    }

    impl HostAudioCapture {
        pub fn start<F>(initial_enabled: bool, on_packet: F) -> Self
        where
            F: Fn(AudioPacket) + Send + Sync + 'static,
        {
            let enabled = Arc::new(AtomicBool::new(initial_enabled));
            let stop = Arc::new(AtomicBool::new(false));
            let en = Arc::clone(&enabled);
            let st = Arc::clone(&stop);

            std::thread::Builder::new()
                .name("rdesk-audio-cap".into())
                .spawn(move || {
                    run_loopback_capture(en, st, on_packet);
                })
                .expect("spawn audio capture thread");

            Self { enabled, stop }
        }

        pub fn set_enabled(&self, val: bool) {
            self.enabled.store(val, Ordering::Relaxed);
        }

        pub fn stop(&self) {
            self.stop.store(true, Ordering::Relaxed);
        }
    }

    impl Drop for HostAudioCapture {
        fn drop(&mut self) {
            self.stop();
        }
    }

    fn run_loopback_capture<F>(enabled: Arc<AtomicBool>, stop: Arc<AtomicBool>, on_packet: F)
    where
        F: Fn(AudioPacket) + Send + Sync,
    {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let Ok(enumerator) =
                CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL)
            else {
                tracing::warn!("WASAPI IMMDeviceEnumerator failed");
                return;
            };
            let Ok(device) = enumerator.GetDefaultAudioEndpoint(eRender, eConsole) else {
                tracing::warn!("No default audio render device for loopback");
                return;
            };
            let Ok(client) = device.Activate::<IAudioClient>(CLSCTX_ALL, None) else {
                tracing::warn!("WASAPI Activate IAudioClient failed");
                return;
            };
            let fmt = pcm16_format();
            // 100ms buffer in 100ns units
            let hns_buf: i64 = 1_000_000;
            let flags = AUDCLNT_STREAMFLAGS_LOOPBACK
                | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            if let Err(e) = client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                flags,
                hns_buf,
                0,
                &fmt,
                None,
            ) {
                tracing::warn!("WASAPI loopback Initialize failed: {e:#}");
                return;
            }
            let Ok(cap_client) = client.GetService::<IAudioCaptureClient>() else {
                return;
            };
            if client.Start().is_err() {
                return;
            }

            let frame_bytes = fmt.nBlockAlign as usize;
            let mut accum: Vec<u8> = Vec::with_capacity(4800 * frame_bytes);

            while !stop.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(20));
                if !enabled.load(Ordering::Relaxed) {
                    // Drain packets silently while paused so buffer doesn't stall
                    while let Ok(pkt_frames) = cap_client.GetNextPacketSize() {
                        if pkt_frames == 0 {
                            break;
                        }
                        let mut data_ptr: *mut u8 = ptr::null_mut();
                        let mut num_frames = 0u32;
                        let mut bflags = 0u32;
                        if cap_client
                            .GetBuffer(&mut data_ptr, &mut num_frames, &mut bflags, None, None)
                            .is_ok()
                        {
                            let _ = cap_client.ReleaseBuffer(num_frames);
                        } else {
                            break;
                        }
                    }
                    accum.clear();
                    continue;
                }

                while let Ok(pkt_frames) = cap_client.GetNextPacketSize() {
                    if pkt_frames == 0 {
                        break;
                    }
                    let mut data_ptr: *mut u8 = ptr::null_mut();
                    let mut num_frames = 0u32;
                    let mut bflags = 0u32;
                    if cap_client
                        .GetBuffer(&mut data_ptr, &mut num_frames, &mut bflags, None, None)
                        .is_err()
                    {
                        break;
                    }
                    let byte_len = num_frames as usize * frame_bytes;
                    if (bflags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)) == 0 && !data_ptr.is_null() {
                        let slice = std::slice::from_raw_parts(data_ptr, byte_len);
                        // Skip pure digital zero chunks to save bandwidth when desktop is silent
                        if slice.iter().any(|&b| b != 0) {
                            accum.extend_from_slice(slice);
                        }
                    }
                    let _ = cap_client.ReleaseBuffer(num_frames);

                    // Emit ~40ms packets (1920 frames * 4 bytes = 7680 bytes)
                    if accum.len() >= 1920 * frame_bytes {
                        if let Ok(comp) = zstd::encode_all(accum.as_slice(), 3) {
                            on_packet(AudioPacket {
                                sample_rate: TARGET_SAMPLE_RATE,
                                channels: TARGET_CHANNELS,
                                timestamp_ms: chrono::Utc::now().timestamp_millis() as u64,
                                data_zstd: comp,
                            });
                        }
                        accum.clear();
                    }
                }
            }

            let _ = client.Stop();
            let _ = CoTaskMemFree;
        }
    }

    pub struct ViewerAudioPlayer {
        tx: std_mpsc::SyncSender<AudioPacket>,
        stop: Arc<AtomicBool>,
    }

    impl ViewerAudioPlayer {
        pub fn start() -> Self {
            let (tx, rx) = std_mpsc::sync_channel::<AudioPacket>(32);
            let stop = Arc::new(AtomicBool::new(false));
            let st = Arc::clone(&stop);
            std::thread::Builder::new()
                .name("rdesk-audio-play".into())
                .spawn(move || {
                    run_audio_playback(rx, st);
                })
                .expect("spawn audio player thread");
            Self { tx, stop }
        }

        pub fn enqueue(&self, pkt: AudioPacket) {
            let _ = self.tx.try_send(pkt);
        }

        pub fn stop(&self) {
            self.stop.store(true, Ordering::Relaxed);
        }
    }

    impl Drop for ViewerAudioPlayer {
        fn drop(&mut self) {
            self.stop();
        }
    }

    fn run_audio_playback(rx: std_mpsc::Receiver<AudioPacket>, stop: Arc<AtomicBool>) {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let Ok(enumerator) =
                CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL)
            else {
                return;
            };
            let Ok(device) = enumerator.GetDefaultAudioEndpoint(eRender, eConsole) else {
                return;
            };
            let Ok(client) = device.Activate::<IAudioClient>(CLSCTX_ALL, None) else {
                return;
            };
            let fmt = pcm16_format();
            let flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            if client
                .Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 2_000_000, 0, &fmt, None)
                .is_err()
            {
                return;
            }
            let Ok(buf_frames) = client.GetBufferSize() else {
                return;
            };
            let Ok(render) = client.GetService::<IAudioRenderClient>() else {
                return;
            };
            if client.Start().is_err() {
                return;
            }

            let frame_bytes = fmt.nBlockAlign as usize;
            while !stop.load(Ordering::Relaxed) {
                let Ok(pkt) = rx.recv_timeout(Duration::from_millis(50)) else {
                    continue;
                };
                if pkt.sample_rate != TARGET_SAMPLE_RATE || pkt.channels != TARGET_CHANNELS {
                    continue;
                }
                let Ok(pcm) = zstd::decode_all(pkt.data_zstd.as_slice()) else {
                    continue;
                };
                let mut offset = 0usize;
                while offset < pcm.len() && !stop.load(Ordering::Relaxed) {
                    let padding = client.GetCurrentPadding().unwrap_or(0);
                    let avail = buf_frames.saturating_sub(padding);
                    if avail == 0 {
                        std::thread::sleep(Duration::from_millis(8));
                        continue;
                    }
                    let remaining_frames = (pcm.len() - offset) / frame_bytes;
                    if remaining_frames == 0 {
                        break;
                    }
                    let to_write = avail.min(remaining_frames as u32);
                    if let Ok(dst_ptr) = render.GetBuffer(to_write) {
                        let byte_count = to_write as usize * frame_bytes;
                        std::ptr::copy_nonoverlapping(
                            pcm[offset..offset + byte_count].as_ptr(),
                            dst_ptr,
                            byte_count,
                        );
                        let _ = render.ReleaseBuffer(to_write, 0);
                        offset += byte_count;
                    } else {
                        break;
                    }
                }
            }

            let _ = client.Stop();
        }
    }
}

#[cfg(not(windows))]
mod win_impl {
    use super::*;
    pub struct HostAudioCapture;
    impl HostAudioCapture {
        pub fn start<F>(_initial_enabled: bool, _on_packet: F) -> Self
        where
            F: Fn(AudioPacket) + Send + Sync + 'static,
        {
            Self
        }
        pub fn set_enabled(&self, _val: bool) {}
        pub fn stop(&self) {}
    }
    pub struct ViewerAudioPlayer;
    impl ViewerAudioPlayer {
        pub fn start() -> Self {
            Self
        }
        pub fn enqueue(&self, _pkt: AudioPacket) {}
        pub fn stop(&self) {}
    }
}

pub use win_impl::{HostAudioCapture, ViewerAudioPlayer};
