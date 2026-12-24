//! `copy X Y W H`: put the picture the brain cut from the frame on the
//! Windows clipboard as a bitmap (CF_DIB). The PNG is decoded with WIC, part
//! of Windows, like the frame JPEG encoder.

use windows::Win32::Foundation::GlobalFree;
use windows::Win32::Foundation::{HANDLE, HGLOBAL};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat24bppBGR, IWICImagingFactory, WICBitmapDitherTypeNone,
    WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::StructuredStorage::CreateStreamOnHGlobal;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, STREAM_SEEK_SET};
use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};

/// CF_DIB: a packed BITMAPINFOHEADER followed by BGR pixel rows.
const CF_DIB: u32 = 8;
/// Same limit as the macOS client: a full 1280 px frame as PNG is well under this.
const MAX_PNG: usize = 12 * 1024 * 1024;

fn b64(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let mut buf = 0u32;
    let mut bits = 0u32;
    for b in s.bytes() {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            b'\r' | b'\n' | b' ' | b'\t' => continue,
            _ => return None,
        } as u32;
        buf = (buf << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
            buf &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// Decode a PNG into a bottom-up 24-bit BITMAPINFOHEADER + rows buffer.
fn png_to_dib(png: &[u8]) -> Result<Vec<u8>, String> {
    // SAFETY: every pointer below is valid for its call; COM objects drop at the end.
    unsafe {
        let stream = CreateStreamOnHGlobal(HGLOBAL::default(), true).map_err(|e| format!("copy: stream: {e}"))?;
        stream
            .Write(png.as_ptr().cast(), png.len() as u32, None)
            .ok()
            .map_err(|e| format!("copy: write: {e}"))?;
        stream
            .Seek(0, STREAM_SEEK_SET, None)
            .map_err(|e| format!("copy: seek: {e}"))?;
        let factory: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
            .map_err(|e| format!("copy: factory: {e}"))?;
        let decoder = factory
            .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)
            .map_err(|e| format!("copy: png: {e}"))?;
        let frame = decoder.GetFrame(0).map_err(|e| format!("copy: frame: {e}"))?;
        let (mut w, mut h) = (0u32, 0u32);
        frame.GetSize(&mut w, &mut h).map_err(|e| format!("copy: size: {e}"))?;
        if w == 0 || h == 0 || w > 16_384 || h > 16_384 {
            return Err("bad_command: copy came without a picture".into());
        }
        let converter = factory
            .CreateFormatConverter()
            .map_err(|e| format!("copy: converter: {e}"))?;
        converter
            .Initialize(
                &frame,
                &GUID_WICPixelFormat24bppBGR,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .map_err(|e| format!("copy: convert: {e}"))?;
        let src_stride = w as usize * 3;
        let mut pixels = vec![0u8; src_stride * h as usize];
        converter
            .CopyPixels(std::ptr::null(), src_stride as u32, &mut pixels)
            .map_err(|e| format!("copy: pixels: {e}"))?;
        let dst_stride = (src_stride + 3) & !3;
        let mut dib = vec![0u8; 40 + dst_stride * h as usize];
        dib[0..4].copy_from_slice(&40u32.to_le_bytes());
        dib[4..8].copy_from_slice(&(w as i32).to_le_bytes());
        dib[8..12].copy_from_slice(&(h as i32).to_le_bytes());
        dib[12..14].copy_from_slice(&1u16.to_le_bytes());
        dib[14..16].copy_from_slice(&24u16.to_le_bytes());
        dib[20..24].copy_from_slice(&((dst_stride * h as usize) as u32).to_le_bytes());
        for row in 0..h as usize {
            let src = row * src_stride;
            let dst = 40 + (h as usize - 1 - row) * dst_stride;
            dib[dst..dst + src_stride].copy_from_slice(&pixels[src..src + src_stride]);
        }
        Ok(dib)
    }
}

/// Put a base64 PNG on the clipboard as a picture; returns "clipboard".
pub fn put_png(png_b64: &str) -> Result<&'static str, String> {
    let png = b64(png_b64)
        .filter(|p| p.len() <= MAX_PNG && p.starts_with(&[0x89, 0x50, 0x4E, 0x47]))
        .ok_or("bad_command: copy came without a picture")?;
    let dib = png_to_dib(&png)?;
    // SAFETY: clipboard calls with a buffer that outlives the call; on failure the memory is freed.
    unsafe {
        if OpenClipboard(None).is_err() {
            return Err("copy_failed: the clipboard is busy".into());
        }
        let _ = EmptyClipboard();
        match GlobalAlloc(GMEM_MOVEABLE, dib.len()) {
            Ok(h) => {
                let p = GlobalLock(h);
                if p.is_null() {
                    let _ = GlobalUnlock(h);
                    let _ = GlobalFree(Some(h));
                } else {
                    std::ptr::copy_nonoverlapping(dib.as_ptr(), p as *mut u8, dib.len());
                    let _ = GlobalUnlock(h);
                    if SetClipboardData(CF_DIB, Some(HANDLE(h.0))).is_err() {
                        let _ = GlobalFree(Some(h));
                    }
                }
            }
            Err(_) => {
                let _ = CloseClipboard();
                return Err("copy_failed: out of memory".into());
            }
        }
        let _ = CloseClipboard();
    }
    Ok("clipboard")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_becomes_a_bottom_up_dib() {
        // SAFETY: COM apartment for WIC in this test thread; a second init is fine.
        unsafe {
            let _ =
                windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        // 2x1 PNG, both pixels red.
        let png = b64("iVBORw0KGgoAAAANSUhEUgAAAAIAAAABCAIAAAB7QOjdAAAADElEQVR4nGP8zwACAAYIAQFazwZIAAAAAElFTkSuQmCC")
            .unwrap();
        let dib = png_to_dib(&png).unwrap();
        assert_eq!(&dib[0..4], &40u32.to_le_bytes());
        assert_eq!(i32::from_le_bytes(dib[4..8].try_into().unwrap()), 2);
        assert_eq!(i32::from_le_bytes(dib[8..12].try_into().unwrap()), 1);
        assert_eq!(dib.len(), 40 + 8);
        assert_eq!(&dib[40..48], &[0, 0, 255, 0, 0, 255, 0, 0]);
    }

    #[test]
    fn bad_pictures_are_refused() {
        assert!(put_png("").is_err());
        assert!(put_png("not base64!").is_err());
        assert!(put_png("AAAA").is_err()); // valid base64, not a PNG
    }
}
