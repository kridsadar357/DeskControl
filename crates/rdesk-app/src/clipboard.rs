use std::borrow::Cow;
use std::io::Cursor;
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc, Mutex,
};
use std::time::Duration;

use arboard::{Clipboard, ImageData};
use image::{ExtendedColorType, ImageEncoder, ImageFormat};
use rdesk_core::protocol::ClipboardPayload;
use sha2::{Digest, Sha256};

const MAX_CLIPBOARD_TEXT_BYTES: usize = 4 * 1024 * 1024;
const MAX_CLIPBOARD_PNG_BYTES: usize = 12 * 1024 * 1024;

/// Serializes all system-clipboard access in this process. Each host session runs its own
/// watcher thread; on macOS NSPasteboard is not safe to use from several threads at once
/// (concurrent sessions crashed in `-[NSPasteboard _updateTypeCacheIfNeeded]`).
static CLIPBOARD_LOCK: Mutex<()> = Mutex::new(());

fn clipboard_lock() -> std::sync::MutexGuard<'static, ()> {
    CLIPBOARD_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn hash_text(text: &str) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(b"txt:");
    h.update(text.as_bytes());
    h.finalize().into()
}

pub fn hash_rgba(width: usize, height: usize, rgba: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(b"img:");
    h.update((width as u64).to_le_bytes());
    h.update((height as u64).to_le_bytes());
    h.update(rgba);
    h.finalize().into()
}

pub fn encode_rgba_to_png(width: u32, height: u32, rgba: &[u8]) -> anyhow::Result<Vec<u8>> {
    let mut out = Vec::new();
    let encoder = image::codecs::png::PngEncoder::new(&mut out);
    encoder.write_image(rgba, width, height, ExtendedColorType::Rgba8)?;
    Ok(out)
}

pub fn decode_png_to_rgba(png_bytes: &[u8]) -> anyhow::Result<(u32, u32, Vec<u8>)> {
    let img = image::load(Cursor::new(png_bytes), ImageFormat::Png)?.to_rgba8();
    let (w, h) = img.dimensions();
    Ok((w, h, img.into_raw()))
}

#[derive(Clone)]
pub struct ClipboardSyncHandle {
    last_hash: Arc<Mutex<Option<[u8; 32]>>>,
    stop: Arc<AtomicBool>,
    seq: Arc<AtomicU64>,
}

impl ClipboardSyncHandle {
    pub fn start<F>(on_local_change: F) -> Self
    where
        F: Fn(ClipboardPayload) + Send + Sync + 'static,
    {
        let last_hash: Arc<Mutex<Option<[u8; 32]>>> = Arc::new(Mutex::new(None));
        let stop = Arc::new(AtomicBool::new(false));
        let seq = Arc::new(AtomicU64::new(1));

        let lh = Arc::clone(&last_hash);
        let st = Arc::clone(&stop);
        let sq = Arc::clone(&seq);

        std::thread::Builder::new()
            .name("rdesk-clipboard-watch".into())
            .spawn(move || {
                // Seed initial clipboard hash so connecting doesn't immediately overwrite peer clipboard
                let seed_guard = clipboard_lock();
                if let Ok(mut cb) = Clipboard::new() {
                    if let Ok(t) = cb.get_text() {
                        *lh.lock().unwrap() = Some(hash_text(&t));
                    } else if let Ok(img) = cb.get_image() {
                        *lh.lock().unwrap() = Some(hash_rgba(img.width, img.height, &img.bytes));
                    }
                }

                drop(seed_guard);

                while !st.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(450));
                    if st.load(Ordering::Relaxed) {
                        break;
                    }
                    let _clip_guard = clipboard_lock();
                    let Ok(mut cb) = Clipboard::new() else {
                        continue;
                    };
                    if let Ok(txt) = cb.get_text() {
                        if !txt.is_empty() && txt.len() <= MAX_CLIPBOARD_TEXT_BYTES {
                            let h = hash_text(&txt);
                            let mut guard = lh.lock().unwrap();
                            if *guard != Some(h) {
                                *guard = Some(h);
                                drop(guard);
                                let s = sq.fetch_add(1, Ordering::Relaxed);
                                on_local_change(ClipboardPayload::Text { seq: s, text: txt });
                            }
                            continue;
                        }
                    }
                    if let Ok(img) = cb.get_image() {
                        let h = hash_rgba(img.width, img.height, &img.bytes);
                        let changed = {
                            let mut guard = lh.lock().unwrap();
                            if *guard != Some(h) {
                                *guard = Some(h);
                                true
                            } else {
                                false
                            }
                        };
                        if changed {
                            if let Ok(png_bytes) =
                                encode_rgba_to_png(img.width as u32, img.height as u32, &img.bytes)
                            {
                                if png_bytes.len() <= MAX_CLIPBOARD_PNG_BYTES {
                                    let s = sq.fetch_add(1, Ordering::Relaxed);
                                    on_local_change(ClipboardPayload::ImagePng {
                                        seq: s,
                                        width: img.width as u32,
                                        height: img.height as u32,
                                        png_bytes,
                                    });
                                }
                            }
                        }
                    }
                }
            })
            .expect("spawn clipboard watcher");

        Self {
            last_hash,
            stop,
            seq,
        }
    }

    pub fn apply_remote(&self, payload: &ClipboardPayload) {
        match payload {
            ClipboardPayload::Text { text, .. } => {
                if text.len() > MAX_CLIPBOARD_TEXT_BYTES {
                    return;
                }
                let h = hash_text(text);
                *self.last_hash.lock().unwrap() = Some(h);
                let _clip_guard = clipboard_lock();
                if let Ok(mut cb) = Clipboard::new() {
                    let _ = cb.set_text(text.clone());
                }
            }
            ClipboardPayload::ImagePng { png_bytes, .. } => {
                if png_bytes.len() > MAX_CLIPBOARD_PNG_BYTES {
                    return;
                }
                if let Ok((w, h, rgba)) = decode_png_to_rgba(png_bytes) {
                    let digest = hash_rgba(w as usize, h as usize, &rgba);
                    *self.last_hash.lock().unwrap() = Some(digest);
                    let _clip_guard = clipboard_lock();
                    if let Ok(mut cb) = Clipboard::new() {
                        let _ = cb.set_image(ImageData {
                            width: w as usize,
                            height: h as usize,
                            bytes: Cow::Owned(rgba),
                        });
                    }
                }
            }
        }
        let _ = self.seq.load(Ordering::Relaxed);
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Drop for ClipboardSyncHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_clipboard_roundtrip_and_dedup_hash() {
        let rgba = vec![
            255, 0, 0, 255, // red
            0, 255, 0, 255, // green
            0, 0, 255, 255, // blue
            255, 255, 255, 255, // white
        ];
        let png = encode_rgba_to_png(2, 2, &rgba).unwrap();
        let (w, h, decoded) = decode_png_to_rgba(&png).unwrap();
        assert_eq!((w, h), (2, 2));
        assert_eq!(decoded, rgba);
        assert_eq!(hash_rgba(2, 2, &rgba), hash_rgba(2, 2, &decoded));
        assert_ne!(hash_text("abc"), hash_text("abcd"));
    }
}
