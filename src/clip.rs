//! Clipboard: "Send clipboard" reads files, text or a picture (e.g. a Win+Shift+S screenshot,
//! saved as PNG), and text that arrives from another device is put on this PC's clipboard.

use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use windows::Win32::Foundation::{GENERIC_WRITE, HANDLE, HGLOBAL, HWND};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatPng, GUID_WICPixelFormat32bppBGRA, IWICBitmapFrameEncode, IWICImagingFactory,
    WICBitmapEncoderNoCache,
};
use windows::Win32::System::Com::StructuredStorage::IPropertyBag2;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard, SetClipboardData};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::{CF_DIB, CF_HDROP, CF_UNICODETEXT};
use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};
use windows::core::HSTRING;

use crate::util::{R, err};

pub enum Clip {
    Files(Vec<PathBuf>),
    Text(String),
    /// A picture, already saved as a PNG in the temp folder.
    Image(PathBuf),
    Empty,
}

/// Short description for the menu: "Send clipboard (3 files)".
pub fn describe() -> Option<&'static str> {
    unsafe {
        if IsClipboardFormatAvailable(CF_HDROP.0 as u32).is_ok() {
            Some("files")
        } else if IsClipboardFormatAvailable(CF_DIB.0 as u32).is_ok() {
            Some("picture")
        } else if IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32).is_ok() {
            Some("text")
        } else {
            None
        }
    }
}

struct Open;
impl Open {
    fn new(owner: HWND) -> R<Open> {
        // Another program may hold the clipboard for a moment.
        for _ in 0..10 {
            if unsafe { OpenClipboard(Some(owner)) }.is_ok() {
                return Ok(Open);
            }
            thread::sleep(Duration::from_millis(30));
        }
        Err("The clipboard is busy".into())
    }
}
impl Drop for Open {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

/// Bytes of a clipboard handle, locked for the duration of `f`.
fn with_global<T>(h: HANDLE, f: impl FnOnce(&[u8]) -> T) -> Option<T> {
    unsafe {
        let g = HGLOBAL(h.0);
        let p = GlobalLock(g) as *const u8;
        if p.is_null() {
            return None;
        }
        let out = f(std::slice::from_raw_parts(p, GlobalSize(g)));
        let _ = GlobalUnlock(g);
        Some(out)
    }
}

pub fn read(owner: HWND) -> R<Clip> {
    let _open = Open::new(owner)?;
    unsafe {
        if let Ok(h) = GetClipboardData(CF_HDROP.0 as u32) {
            let hdrop = HDROP(h.0);
            let n = DragQueryFileW(hdrop, u32::MAX, None);
            let mut out = Vec::new();
            for i in 0..n {
                let len = DragQueryFileW(hdrop, i, None) as usize;
                let mut buf = vec![0u16; len + 1];
                DragQueryFileW(hdrop, i, Some(&mut buf));
                out.push(PathBuf::from(String::from_utf16_lossy(&buf[..len])));
            }
            if !out.is_empty() {
                return Ok(Clip::Files(out));
            }
        }
        if let Ok(h) = GetClipboardData(CF_DIB.0 as u32) {
            let png = with_global(h, dib_to_png).ok_or("Can't read the picture")??;
            return Ok(Clip::Image(png));
        }
        if let Ok(h) = GetClipboardData(CF_UNICODETEXT.0 as u32) {
            let text = with_global(h, |b| {
                let w: Vec<u16> = b.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&c| c != 0).collect();
                String::from_utf16_lossy(&w)
            })
            .unwrap_or_default();
            if !text.is_empty() {
                return Ok(Clip::Text(text));
            }
        }
    }
    Ok(Clip::Empty)
}

pub fn set_text(owner: HWND, text: &str) -> R<()> {
    let w: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let _open = Open::new(owner)?;
    unsafe {
        EmptyClipboard().map_err(err)?;
        let g = GlobalAlloc(GMEM_MOVEABLE, w.len() * 2).map_err(err)?;
        let p = GlobalLock(g) as *mut u16;
        if p.is_null() {
            return Err("out of memory".into());
        }
        std::ptr::copy_nonoverlapping(w.as_ptr(), p, w.len());
        let _ = GlobalUnlock(g);
        // On success the clipboard owns the memory.
        SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(g.0))).map_err(err)?;
    }
    Ok(())
}

/// "Screenshot 2026-12-10 171503.png" in %TEMP%\EdgeDrop.
fn temp_png_path() -> PathBuf {
    let dir = std::env::temp_dir().join("EdgeDrop");
    let _ = std::fs::create_dir_all(&dir);
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    dir.join(format!(
        "Screenshot {:04}-{:02}-{:02} {:02}{:02}{:02}.png",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
    ))
}

/// Remove screenshots from earlier "Send clipboard"s (called at startup).
pub fn clean_temp() {
    let dir = std::env::temp_dir().join("EdgeDrop");
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for e in rd.flatten() {
            let old = e.metadata().and_then(|m| m.modified()).map(|t| t.elapsed().unwrap_or_default() > Duration::from_secs(86_400)).unwrap_or(false);
            if old {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}

/// Packed DIB (BITMAPINFOHEADER + pixels) to 32-bit BGRA rows, top row first.
pub fn dib_to_bgra(b: &[u8]) -> R<(u32, u32, Vec<u8>)> {
    let rd = |o: usize, n: usize| b.get(o..o + n).ok_or("truncated picture");
    let u32_at = |o: usize| -> R<u32> { Ok(u32::from_le_bytes(rd(o, 4)?.try_into().unwrap())) };
    let hsize = u32_at(0)? as usize;
    let w = u32_at(4)? as i32;
    let h = u32_at(8)? as i32;
    let bpp = u16::from_le_bytes(rd(14, 2)?.try_into().unwrap());
    let comp = u32_at(16)?;
    let used = u32_at(32)? as usize;
    if w <= 0 || h == 0 || w > 30_000 || h.abs() > 30_000 {
        return Err("bad picture size".into());
    }
    if !(bpp == 24 || bpp == 32) || !(comp == 0 || comp == 3) {
        return Err("this kind of picture can't be sent (copy it as a file instead)".into());
    }
    let masks = if comp == 3 && hsize == 40 { 12 } else { 0 };
    let off = hsize + masks + used * 4;
    let (w, top_down, h) = (w as usize, h < 0, h.unsigned_abs() as usize);
    let stride = (w * bpp as usize / 8).div_ceil(4) * 4;
    let src = rd(off, stride * h)?;
    let mut out = vec![0u8; w * h * 4];
    for y in 0..h {
        let sy = if top_down { y } else { h - 1 - y };
        let row = &src[sy * stride..];
        for x in 0..w {
            let (bb, gg, rr) = match bpp {
                24 => (row[x * 3], row[x * 3 + 1], row[x * 3 + 2]),
                _ => (row[x * 4], row[x * 4 + 1], row[x * 4 + 2]),
            };
            let o = (y * w + x) * 4;
            out[o..o + 4].copy_from_slice(&[bb, gg, rr, 255]);
        }
    }
    Ok((w as u32, h as u32, out))
}

fn dib_to_png(b: &[u8]) -> R<PathBuf> {
    let (w, h, px) = dib_to_bgra(b)?;
    let p = temp_png_path();
    save_png(&p, w, h, &px)?;
    Ok(p)
}

/// Write 32-bit BGRA pixels (top row first) as a PNG with Windows Imaging Component.
/// COM must be initialised on the calling thread.
pub fn save_png(path: &Path, w: u32, h: u32, bgra: &[u8]) -> R<()> {
    unsafe {
        let factory: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).map_err(err)?;
        let stream = factory.CreateStream().map_err(err)?;
        stream.InitializeFromFilename(&HSTRING::from(path.as_os_str()), GENERIC_WRITE.0).map_err(err)?;
        let enc = factory.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null()).map_err(err)?;
        enc.Initialize(&stream, WICBitmapEncoderNoCache).map_err(err)?;
        let mut frame: Option<IWICBitmapFrameEncode> = None;
        let mut bag: Option<IPropertyBag2> = None;
        enc.CreateNewFrame(&mut frame, &mut bag).map_err(err)?;
        let frame = frame.ok_or("PNG encoder failed")?;
        frame.Initialize(bag.as_ref()).map_err(err)?;
        frame.SetSize(w, h).map_err(err)?;
        let mut fmt = GUID_WICPixelFormat32bppBGRA;
        frame.SetPixelFormat(&mut fmt).map_err(err)?;
        frame.WritePixels(h, w * 4, bgra).map_err(err)?;
        frame.Commit().map_err(err)?;
        enc.Commit().map_err(err)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dib(w: i32, h: i32, bpp: u16, rows: &[&[u8]]) -> Vec<u8> {
        let mut b = Vec::new();
        for v in [40u32, w as u32, h as u32] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        b.extend_from_slice(&1u16.to_le_bytes());
        b.extend_from_slice(&bpp.to_le_bytes());
        b.extend_from_slice(&[0u8; 24]);
        for r in rows {
            b.extend_from_slice(r);
        }
        b
    }

    #[test]
    fn bottom_up_24bit_dib_is_flipped_and_padded_rows_skipped() {
        // 1x2 picture, bottom-up: first stored row is the bottom (blue), then top (red). Rows pad to 4 bytes.
        let d = dib(1, 2, 24, &[&[255, 0, 0, 0], &[0, 0, 255, 0]]);
        let (w, h, px) = dib_to_bgra(&d).unwrap();
        assert_eq!((w, h), (1, 2));
        assert_eq!(&px[..4], &[0, 0, 255, 255], "top pixel is red (BGRA)");
        assert_eq!(&px[4..], &[255, 0, 0, 255], "bottom pixel is blue");
    }

    #[test]
    fn rejects_palette_pictures_and_garbage() {
        assert!(dib_to_bgra(&dib(1, 1, 8, &[&[0, 0, 0, 0]])).is_err());
        assert!(dib_to_bgra(&[1, 2, 3]).is_err());
        assert!(dib_to_bgra(&dib(4, 4, 32, &[&[0; 8]])).is_err(), "truncated pixel data");
    }
}
