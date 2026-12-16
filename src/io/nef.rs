//! Nikon RAW (NEF) import. The sensor data isn't developed: a NEF also holds
//! the finished JPEG the camera made of it, normally at full size, and that
//! is what we take. NEFs are TIFF files; the JPEGs hang off sub-directories.

/// The largest JPEG in a NEF.
pub struct Embedded<'a> {
    pub jpeg: &'a [u8],
    /// EXIF orientation (1..=8) of the photo; the JPEG itself is not turned.
    pub orientation: u8,
    /// Longest side of the sensor image, to tell when the JPEG is smaller.
    pub raw_side: u32,
}

struct Tiff<'a> {
    data: &'a [u8],
    le: bool,
}

impl Tiff<'_> {
    fn bytes<const N: usize>(&self, at: usize) -> Option<[u8; N]> {
        self.data.get(at..at.checked_add(N)?)?.try_into().ok()
    }
    fn u16(&self, at: usize) -> Option<u32> {
        let b = self.bytes(at)?;
        Some(if self.le { u16::from_le_bytes(b) } else { u16::from_be_bytes(b) } as u32)
    }
    fn u32(&self, at: usize) -> Option<u32> {
        let b = self.bytes(at)?;
        Some(if self.le { u32::from_le_bytes(b) } else { u32::from_be_bytes(b) })
    }
    /// Value `i` of a SHORT or LONG (or IFD) directory entry at `at`.
    fn value(&self, at: usize, i: usize) -> Option<u32> {
        let size = match self.u16(at + 2)? {
            3 => 2,
            4 | 13 => 4,
            _ => return None,
        };
        let count = self.u32(at + 4)? as usize;
        if i >= count {
            return None;
        }
        let start = if count.checked_mul(size)? <= 4 { at + 8 } else { self.u32(at + 8)? as usize };
        let p = start.checked_add(i * size)?;
        if size == 2 { self.u16(p) } else { self.u32(p) }
    }
}

/// Find the camera's JPEG. None: not a NEF, or one without any.
pub fn embedded(data: &[u8]) -> Option<Embedded<'_>> {
    let le = match data.get(..4)? {
        b"II*\0" => true,
        b"MM\0*" => false,
        _ => return None,
    };
    let t = Tiff { data, le };
    let first = t.u32(4)? as usize;
    let mut todo = vec![first];
    let mut seen = std::collections::HashSet::new();
    let (mut orientation, mut raw_side) = (1, 0);
    let mut best: Option<&[u8]> = None;
    while let Some(dir) = todo.pop() {
        // A damaged file could point anywhere, also in circles.
        if dir == 0 || seen.len() >= 64 || !seen.insert(dir) {
            continue;
        }
        let Some(n) = t.u16(dir) else { continue };
        let (mut at, mut len) = (None, None);
        for e in (0..n as usize).map(|i| dir + 2 + i * 12) {
            match t.u16(e) {
                Some(0x0100 | 0x0101) => raw_side = raw_side.max(t.value(e, 0).unwrap_or(0)),
                Some(0x0112) if dir == first => orientation = t.value(e, 0).filter(|o| (1..=8).contains(o)).unwrap_or(1) as u8,
                Some(0x014A) => todo.extend((0..16).map_while(|i| t.value(e, i)).map(|o| o as usize)),
                Some(0x0201) => at = t.value(e, 0),
                Some(0x0202) => len = t.value(e, 0),
                None => break,
                _ => {}
            }
        }
        todo.extend(t.u32(dir + 2 + n as usize * 12).map(|o| o as usize));
        if let (Some(at), Some(len)) = (at, len) {
            let jpeg = (at as usize).checked_add(len as usize).and_then(|end| data.get(at as usize..end));
            if let Some(j) = jpeg.filter(|j| j.starts_with(&[0xFF, 0xD8, 0xFF]) && best.is_none_or(|b| j.len() > b.len())) {
                best = Some(j);
            }
        }
    }
    Some(Embedded { jpeg: best?, orientation, raw_side })
}

/// The photo in a NEF as an upright JPEG, with a note for the user when it
/// is much smaller than the RAW image.
pub fn to_jpeg(data: &[u8]) -> Result<(Vec<u8>, Option<String>), String> {
    let e = embedded(data).ok_or("no camera JPEG inside this NEF")?;
    let jpeg = match e.orientation {
        1 => e.jpeg.to_vec(),
        o => mtzd_pixels::turn_jpeg(e.jpeg, o).ok_or("the camera JPEG inside this NEF is damaged")?,
    };
    let (w, h) = image::ImageReader::with_format(std::io::Cursor::new(&jpeg), image::ImageFormat::Jpeg).into_dimensions().map_err(|e| e.to_string())?;
    let small = (w.max(h) as f64) < e.raw_side as f64 * 0.9;
    Ok((jpeg, small.then(|| format!("This NEF only holds a smaller photo: imported at {w} × {h}"))))
}
