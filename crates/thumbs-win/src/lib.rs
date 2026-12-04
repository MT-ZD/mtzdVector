//! Windows Explorer thumbnails for `.mvec` documents: an in-process COM
//! thumbnail handler (`IThumbnailProvider`) that shows the `preview.png`
//! every saved document carries. The installer registers it
//! (`packaging/windows/mtzd-vector.iss`).
//!
//! The decoding is plain Rust (`preview`, `fit`), so it is tested on every
//! platform; the COM part only builds on Windows.

use std::io::{Cursor, Read};

/// The handler's class id (also in the installer).
pub const CLSID: u128 = 0x2710e8bf_394d_46a2_a573_d96beb7c17ef;

/// Largest document read (Explorer hands over the whole file).
#[cfg_attr(not(windows), allow(dead_code))]
const MAX_FILE: usize = 512 << 20;

/// The `preview.png` inside a document, decoded. None for documents without
/// one (plain JSON from the first format version, autosaves).
pub fn preview(file: &[u8]) -> Option<image::RgbaImage> {
    let mut zip = zip::ZipArchive::new(Cursor::new(file)).ok()?;
    let mut entry = zip.by_name("preview.png").ok()?;
    let mut png = Vec::with_capacity(entry.size() as usize);
    entry.read_to_end(&mut png).ok()?;
    Some(image::load_from_memory_with_format(&png, image::ImageFormat::Png).ok()?.to_rgba8())
}

/// `img` scaled down so its longer side is at most `cx` (Explorer scales
/// smaller ones up itself).
pub fn fit(img: image::RgbaImage, cx: u32) -> image::RgbaImage {
    let (w, h) = img.dimensions();
    if w.max(h) <= cx || cx == 0 {
        return img;
    }
    let k = cx as f64 / w.max(h) as f64;
    let (nw, nh) = (((w as f64 * k).round() as u32).max(1), ((h as f64 * k).round() as u32).max(1));
    image::imageops::resize(&img, nw, nh, image::imageops::FilterType::Triangle)
}

/// Premultiplied BGRA rows, top to bottom (a 32-bit DIB with alpha).
pub fn to_pbgra(img: &image::RgbaImage) -> Vec<u8> {
    img.pixels()
        .flat_map(|p| {
            let [r, g, b, a] = p.0;
            let m = |c: u8| ((c as u16 * a as u16 + 127) / 255) as u8;
            [m(b), m(g), m(r), a]
        })
        .collect()
}

#[cfg(windows)]
mod com {
    use std::cell::RefCell;
    use std::ffi::c_void;

    use windows::Win32::Foundation::{CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_FAIL, E_POINTER, S_FALSE};
    use windows::Win32::Graphics::Gdi::{BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateDIBSection, DIB_RGB_COLORS, HBITMAP};
    use windows::Win32::System::Com::{IClassFactory, IClassFactory_Impl, IStream};
    use windows::Win32::UI::Shell::PropertiesSystem::{IInitializeWithStream, IInitializeWithStream_Impl};
    use windows::Win32::UI::Shell::{IThumbnailProvider, IThumbnailProvider_Impl, WTS_ALPHATYPE, WTSAT_ARGB};
    use windows_core::{BOOL, GUID, HRESULT, IUnknown, Interface, Ref, Result, implement};

    use super::{MAX_FILE, fit, preview, to_pbgra};

    pub const CLSID: GUID = GUID::from_u128(super::CLSID);

    /// One thumbnail: Explorer hands over the file, then asks for a size.
    #[implement(IInitializeWithStream, IThumbnailProvider)]
    #[derive(Default)]
    pub struct Provider {
        file: RefCell<Option<Vec<u8>>>,
    }

    impl IInitializeWithStream_Impl for Provider_Impl {
        fn Initialize(&self, pstream: Ref<IStream>, _grfmode: u32) -> Result<()> {
            let stream = pstream.ok()?;
            let mut file = Vec::new();
            let mut chunk = vec![0u8; 1 << 16];
            loop {
                let mut n = 0u32;
                unsafe { stream.Read(chunk.as_mut_ptr().cast(), chunk.len() as u32, Some(&mut n)) }.ok()?;
                if n == 0 {
                    break;
                }
                file.extend_from_slice(&chunk[..n as usize]);
                if file.len() > MAX_FILE {
                    return Err(E_FAIL.into());
                }
            }
            *self.file.borrow_mut() = Some(file);
            Ok(())
        }
    }

    impl IThumbnailProvider_Impl for Provider_Impl {
        fn GetThumbnail(&self, cx: u32, phbmp: *mut HBITMAP, pdwalpha: *mut WTS_ALPHATYPE) -> Result<()> {
            if phbmp.is_null() || pdwalpha.is_null() {
                return Err(E_POINTER.into());
            }
            let file = self.file.borrow();
            let img = file.as_deref().and_then(preview).ok_or(windows_core::Error::from(E_FAIL))?;
            let img = fit(img, cx);
            let (w, h) = img.dimensions();
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w as i32,
                    // Negative: rows top to bottom.
                    biHeight: -(h as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut c_void = std::ptr::null_mut();
            let bmp = unsafe { CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0) }?;
            if bits.is_null() {
                return Err(E_FAIL.into());
            }
            let px = to_pbgra(&img);
            unsafe {
                std::ptr::copy_nonoverlapping(px.as_ptr(), bits.cast::<u8>(), px.len());
                *phbmp = bmp;
                *pdwalpha = WTSAT_ARGB;
            }
            Ok(())
        }
    }

    #[implement(IClassFactory)]
    struct Factory;

    impl IClassFactory_Impl for Factory_Impl {
        fn CreateInstance(&self, punkouter: Ref<IUnknown>, riid: *const GUID, ppvobject: *mut *mut c_void) -> Result<()> {
            if !punkouter.is_null() {
                return Err(CLASS_E_NOAGGREGATION.into());
            }
            let unk: IUnknown = Provider::default().into();
            unsafe { unk.query(riid, ppvobject) }.ok()
        }

        fn LockServer(&self, _flock: BOOL) -> Result<()> {
            Ok(())
        }
    }

    /// COM entry point: the class factory for our class id.
    #[unsafe(no_mangle)]
    unsafe extern "system" fn DllGetClassObject(rclsid: *const GUID, riid: *const GUID, ppv: *mut *mut c_void) -> HRESULT {
        if ppv.is_null() || rclsid.is_null() {
            return E_POINTER;
        }
        unsafe { *ppv = std::ptr::null_mut() };
        if unsafe { *rclsid } != CLSID {
            return CLASS_E_CLASSNOTAVAILABLE;
        }
        let factory: IClassFactory = Factory.into();
        unsafe { factory.query(riid, ppv) }
    }

    /// Stay loaded (the thumbnail host process is short-lived anyway).
    #[unsafe(no_mangle)]
    extern "system" fn DllCanUnloadNow() -> HRESULT {
        S_FALSE
    }

    #[cfg(test)]
    mod tests {
        use windows::Win32::Graphics::Gdi::{BITMAP, DeleteObject, GetObjectW, HGDIOBJ};
        use windows::Win32::UI::Shell::SHCreateMemStream;

        use super::*;

        /// Through COM, as Explorer does: class factory, stream, thumbnail.
        #[test]
        fn explorer_gets_a_thumbnail() {
            let file = crate::tests::document_with_preview(400, 200);
            let mut factory: Option<IClassFactory> = None;
            let hr = unsafe { DllGetClassObject(&CLSID, &IClassFactory::IID, (&mut factory as *mut Option<IClassFactory>).cast()) };
            assert!(hr.is_ok(), "{hr:?}");
            let init: IInitializeWithStream = unsafe { factory.unwrap().CreateInstance(None) }.unwrap();
            let stream = unsafe { SHCreateMemStream(Some(&file)) }.unwrap();
            unsafe { init.Initialize(&stream, 0) }.unwrap();
            let thumbs: IThumbnailProvider = init.cast().unwrap();
            let (mut bmp, mut alpha) = (HBITMAP::default(), WTS_ALPHATYPE::default());
            unsafe { thumbs.GetThumbnail(100, &mut bmp, &mut alpha) }.unwrap();
            let mut info = BITMAP::default();
            let n = unsafe { GetObjectW(HGDIOBJ(bmp.0), size_of::<BITMAP>() as i32, Some((&mut info as *mut BITMAP).cast())) };
            assert!(n > 0);
            assert_eq!((info.bmWidth, info.bmHeight, alpha), (100, 50, WTSAT_ARGB));
            unsafe {
                let _ = DeleteObject(HGDIOBJ(bmp.0));
            }
            // Other classes and files without a preview are refused.
            let other = GUID::from_u128(1);
            let mut none: Option<IClassFactory> = None;
            let hr = unsafe { DllGetClassObject(&other, &IClassFactory::IID, (&mut none as *mut Option<IClassFactory>).cast()) };
            assert_eq!(hr, CLASS_E_CLASSNOTAVAILABLE);
            let init: IInitializeWithStream = Provider::default().into();
            let stream = unsafe { SHCreateMemStream(Some(br#"{"artboards":[]}"#)) }.unwrap();
            unsafe { init.Initialize(&stream, 0) }.unwrap();
            let thumbs: IThumbnailProvider = init.cast().unwrap();
            assert!(unsafe { thumbs.GetThumbnail(100, &mut bmp, &mut alpha) }.is_err());
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::io::Write;

    use super::*;

    /// A document zip like the app writes, with a `w`×`h` red preview.
    pub fn document_with_preview(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(w, h, image::Rgba([255, 0, 0, 128]));
        let mut png = Vec::new();
        image::DynamicImage::ImageRgba8(img).write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        let mut out = Vec::new();
        let mut zip = zip::ZipWriter::new(Cursor::new(&mut out));
        let stored = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        zip.start_file("mimetype", stored).unwrap();
        zip.write_all(b"application/x-mtzdvector").unwrap();
        zip.start_file("document.json", zip::write::SimpleFileOptions::default()).unwrap();
        zip.write_all(b"{}").unwrap();
        zip.start_file("preview.png", stored).unwrap();
        zip.write_all(&png).unwrap();
        zip.finish().unwrap();
        out
    }

    #[test]
    fn reads_and_fits_the_preview() {
        let img = preview(&document_with_preview(400, 200)).unwrap();
        assert_eq!(img.dimensions(), (400, 200));
        assert_eq!(fit(img.clone(), 100).dimensions(), (100, 50));
        assert_eq!(fit(img.clone(), 1024).dimensions(), (400, 200), "never scaled up");
        // Half-transparent red: premultiplied BGRA.
        assert_eq!(&to_pbgra(&img)[..4], &[0, 0, 128, 128]);
        assert!(preview(br#"{"artboards":[]}"#).is_none(), "format 1 has no preview");
        assert!(preview(b"").is_none());
    }
}
