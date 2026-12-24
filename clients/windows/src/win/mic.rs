//! Push-to-talk microphone capture for the Windows window: winmm waveIn,
//! converted to PCM16 24 kHz mono chunks (what the brain's speech-to-text
//! takes). The UI thread drains chunks and sends them over the session.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use windows::Win32::Media::Audio::{
    CALLBACK_FUNCTION, HWAVEIN, WAVE_FORMAT_PCM, WAVE_MAPPER, WAVEFORMATEX, WAVEHDR, waveInAddBuffer, waveInClose,
    waveInOpen, waveInPrepareHeader, waveInReset, waveInStart, waveInStop, waveInUnprepareHeader,
};
use windows::core::PSTR;

const TARGET_RATE: u32 = 24_000;
const WIM_DATA: u32 = 0x3C0;
/// 20 ms per buffer: the waveform and the brain's early transcription see
/// speech promptly, and the device signals chunks 50 times a second.
pub const CHUNK_MS: u32 = 20;
const BUFFERS: usize = 3;

/// A WAVEHDR followed by its data buffer. Boxed in `Shared`, so both
/// addresses stay fixed while the waveIn callbacks use them.
#[repr(C)]
struct Buffer {
    hdr: WAVEHDR,
    _data: Vec<u8>,
}

struct Shared {
    rate: u32,
    running: AtomicBool,
    chunks: Mutex<Vec<Vec<u8>>>,
    // Boxed so each WAVEHDR keeps its address if the Vec is ever moved or grows.
    #[allow(clippy::vec_box)]
    bufs: Mutex<Vec<Box<Buffer>>>,
}

// SAFETY: the audio thread only touches Shared through the pointer given to
// waveInOpen: `running` and `chunks` are atomics/mutexes and `bufs` stays put
// until waveInClose, after the callbacks have stopped.
unsafe impl Send for Shared {}
unsafe impl Sync for Shared {}

impl Shared {
    fn push(&self, pcm: &[u8]) {
        let out = resample(pcm, self.rate, TARGET_RATE);
        if !out.is_empty() {
            self.chunks.lock().unwrap().push(out);
        }
    }

    fn take(&self) -> Vec<Vec<u8>> {
        std::mem::take(&mut *self.chunks.lock().unwrap())
    }
}

unsafe extern "system" fn wave_in_proc(hwi: HWAVEIN, msg: u32, inst: usize, param1: usize, _param2: usize) {
    if msg != WIM_DATA || inst == 0 || param1 == 0 {
        return;
    }
    // SAFETY: inst and param1 are the Shared and Buffer pointers passed at open/add.
    let shared = unsafe { &*(inst as *const Shared) };
    let buf = param1 as *mut Buffer;
    // SAFETY: the Buffer lives in shared.bufs until after waveInClose.
    let (ptr, recorded, capacity, running) = unsafe {
        let h = &(*buf).hdr;
        (
            h.lpData.0 as *const u8,
            h.dwBytesRecorded as usize,
            h.dwBufferLength as usize,
            shared.running.load(Ordering::Relaxed),
        )
    };
    if recorded > 0 && !ptr.is_null() {
        // SAFETY: the driver wrote `recorded` bytes into the buffer.
        let pcm = unsafe { std::slice::from_raw_parts(ptr, recorded.min(capacity)) };
        shared.push(pcm);
    }
    if running {
        // SAFETY: the buffer is prepared and owned by this queue.
        unsafe {
            (*buf).hdr.dwBytesRecorded = 0;
            let _ = waveInAddBuffer(hwi, &mut (*buf).hdr, std::mem::size_of::<WAVEHDR>() as u32);
        }
    }
}

pub struct Mic {
    hwi: Option<HWAVEIN>,
    shared: Arc<Shared>,
}

// The waveIn handle stays valid on whichever thread drains it; the device's
// callbacks run on the system's audio thread.
unsafe impl Send for Mic {}

impl Mic {
    /// Open the default microphone. Tries 24 kHz first (no conversion), then
    /// common device rates, which are converted to 24 kHz.
    pub fn start() -> Result<Mic, String> {
        let mut last_err = 0u32;
        for rate in [TARGET_RATE, 48_000, 44_100, 32_000, 16_000] {
            let shared = Arc::new(Shared {
                rate,
                running: AtomicBool::new(true),
                chunks: Mutex::new(Vec::new()),
                bufs: Mutex::new(Vec::new()),
            });
            let fmt = WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_PCM as u16,
                nChannels: 1,
                nSamplesPerSec: rate,
                nAvgBytesPerSec: rate * 2,
                nBlockAlign: 2,
                wBitsPerSample: 16,
                cbSize: 0,
            };
            let mut hwi = HWAVEIN::default();
            // SAFETY: fmt is a valid PCM16 mono format; callback and instance outlive the handle.
            let rc = unsafe {
                waveInOpen(
                    Some(&mut hwi),
                    WAVE_MAPPER,
                    &fmt,
                    Some(wave_in_proc as *const () as usize),
                    Some(Arc::as_ptr(&shared) as usize),
                    CALLBACK_FUNCTION,
                )
            };
            if rc != 0 {
                last_err = rc;
                continue;
            }
            let bytes = ((rate * CHUNK_MS / 1000) * 2) as usize;
            let mut bufs = Vec::with_capacity(BUFFERS);
            let mut ok = true;
            for _ in 0..BUFFERS {
                let mut data = vec![0u8; bytes];
                let ptr = data.as_mut_ptr();
                let mut b = Box::new(Buffer {
                    hdr: WAVEHDR {
                        lpData: PSTR(ptr),
                        dwBufferLength: bytes as u32,
                        ..Default::default()
                    },
                    _data: data,
                });
                // SAFETY: hwi is open and b.hdr is a live header.
                let rc = unsafe { waveInPrepareHeader(hwi, &mut b.hdr, std::mem::size_of::<WAVEHDR>() as u32) };
                if rc == 0 {
                    let rc = unsafe { waveInAddBuffer(hwi, &mut b.hdr, std::mem::size_of::<WAVEHDR>() as u32) };
                    if rc != 0 {
                        last_err = rc;
                        ok = false;
                    }
                } else {
                    last_err = rc;
                    ok = false;
                }
                bufs.push(b);
                if !ok {
                    break;
                }
            }
            // Keep the buffers alive in Shared before the callbacks can fire.
            *shared.bufs.lock().unwrap() = bufs;
            let started = ok && unsafe { waveInStart(hwi) } == 0;
            if !started {
                shared.running.store(false, Ordering::Relaxed);
                let mut mic = Mic { hwi: Some(hwi), shared };
                mic.close();
                continue;
            }
            return Ok(Mic { hwi: Some(hwi), shared });
        }
        Err(format!(
            "Microphone unavailable (error {last_err}). Check Settings > Privacy & security > Microphone."
        ))
    }

    /// Chunks captured since the last call, as PCM16 24 kHz mono.
    pub fn drain(&self) -> Vec<Vec<u8>> {
        self.shared.take()
    }

    /// Stop recording and return the last chunks.
    pub fn stop(mut self) -> Vec<Vec<u8>> {
        self.close();
        self.shared.take()
    }

    fn close(&mut self) {
        let Some(hwi) = self.hwi.take() else { return };
        self.shared.running.store(false, Ordering::Relaxed);
        // SAFETY: the handle is open; buffers are released before close.
        unsafe {
            let _ = waveInStop(hwi);
            let _ = waveInReset(hwi);
            let mut bufs = self.shared.bufs.lock().unwrap();
            for b in bufs.iter_mut() {
                let _ = waveInUnprepareHeader(hwi, &mut b.hdr, std::mem::size_of::<WAVEHDR>() as u32);
            }
            let _ = waveInClose(hwi);
        }
    }
}

impl Drop for Mic {
    fn drop(&mut self) {
        self.close();
    }
}

/// PCM16 mono from `from` Hz to `to` Hz by linear interpolation.
fn resample(pcm: &[u8], from: u32, to: u32) -> Vec<u8> {
    let n = pcm.len() / 2;
    if from == to || n == 0 {
        return pcm[..n * 2].to_vec();
    }
    let out_n = ((n as u64 * to as u64) / from as u64) as usize;
    let mut out = Vec::with_capacity(out_n * 2);
    let sample = |i: usize| -> f32 {
        let at = i.min(n - 1);
        i16::from_le_bytes([pcm[at * 2], pcm[at * 2 + 1]]) as f32
    };
    for j in 0..out_n {
        let pos = j as f64 * from as f64 / to as f64;
        let i0 = pos.floor() as usize;
        let frac = (pos - i0 as f64) as f32;
        let v = sample(i0) + (sample(i0 + 1) - sample(i0)) * frac;
        out.extend_from_slice(&(v.round().clamp(-32768.0, 32767.0) as i16).to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunks_are_short_enough_for_a_live_waveform() {
        // 20 ms per chunk with one spare buffer queued: the UI sees speech
        // quickly and the brain still gets a whole chunk when it drains.
        assert_eq!(CHUNK_MS, 20);
        const { assert!(BUFFERS >= 3) };
    }

    #[test]
    fn resampling_to_24k_halves_48k_and_keeps_pcm16_shape() {
        // 48 kHz sine-ish ramp, 10 ms: 480 samples -> 240 at 24 kHz.
        let pcm: Vec<u8> = (0..480i32)
            .flat_map(|i| ((i * 100 - 24000) as i16).to_le_bytes())
            .collect();
        let out = resample(&pcm, 48_000, 24_000);
        assert_eq!(out.len(), 240 * 2);
        let same = resample(&[1, 0, 2, 0], 24_000, 24_000);
        assert_eq!(same, vec![1, 0, 2, 0]);
        assert!(resample(&[], 48_000, 24_000).is_empty());
    }
}
