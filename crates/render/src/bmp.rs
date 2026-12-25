//! Windows bitmaps turned into PNG, for the pictures other programs keep that way in their files.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;

/// The most pixels of a bitmap read (4 bytes each while it is).
const MOST: u64 = 1 << 24;

/// The base64 PNG of the base64 bitmap `b64`: uncompressed, of 24 or 32 bits a pixel. `None` for
/// anything else.
pub fn png_of_bmp(b64: &str) -> Option<String> {
    let bytes = b64.trim().starts_with("Qk").then(|| STANDARD.decode(b64.trim()).ok())??;
    let mut png = std::io::Cursor::new(Vec::new());
    read(&bytes)?.write_to(&mut png, image::ImageFormat::Png).ok()?;
    Some(STANDARD.encode(png.into_inner()))
}

fn read(bytes: &[u8]) -> Option<image::RgbaImage> {
    let short = |at: usize| Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?));
    let long = |at: usize| Some(i32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?));
    // Its header is the 40-byte one or an extension of it, and its pixels are as they are.
    if bytes.get(..2)? != b"BM" || long(14)? < 40 || long(30)? != 0 {
        return None;
    }
    let from = usize::try_from(long(10)?).ok()?;
    let (w, h) = (u32::try_from(long(18)?).ok()?, long(22)?);
    let rows = h.unsigned_abs();
    let each = match short(28)? {
        24 => 3usize,
        32 => 4,
        _ => return None,
    };
    if w == 0 || rows == 0 || u64::from(w) * u64::from(rows) > MOST {
        return None;
    }
    // Rows take whole words, the lowest first unless the height is negative.
    let pitch = (w as usize * each).div_ceil(4) * 4;
    let pixels = bytes.get(from..)?;
    if pixels.len() < pitch * (rows as usize - 1) + w as usize * each {
        return None;
    }
    // A fourth byte is no transparency where every one is 0.
    let clear = each == 4 && pixels.iter().skip(3).step_by(4).take(w as usize * rows as usize).any(|a| *a != 0);
    let mut out = image::RgbaImage::new(w, rows);
    for (x, y, p) in out.enumerate_pixels_mut() {
        let row = if h > 0 { rows - 1 - y } else { y };
        let at = row as usize * pitch + x as usize * each;
        let [b, g, r] = pixels.get(at..at + 3)?.try_into().ok()?;
        let a = if clear { *pixels.get(at + 3)? } else { 255 };
        *p = image::Rgba([r, g, b, a]);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bitmap(bits: u16, h: i32, pixels: &[u8]) -> Vec<u8> {
        let mut b = b"BM\0\0\0\0\0\0\0\0\x36\0\0\0\x28\0\0\0\x02\0\0\0".to_vec();
        b.extend(h.to_le_bytes());
        b.extend([1, 0]);
        b.extend(bits.to_le_bytes());
        b.extend([0; 24]);
        b.extend(pixels);
        b
    }

    #[test]
    fn a_bitmap_comes_out_upright_in_its_colours() {
        let two = [1, 2, 3, 4, 5, 6, 0, 0, 7, 8, 9, 10, 11, 12, 0, 0];
        let up = read(&bitmap(24, 2, &two)).unwrap();
        assert_eq!((up.get_pixel(0, 0).0, up.get_pixel(1, 1).0), ([9, 8, 7, 255], [6, 5, 4, 255]));
        assert_eq!(read(&bitmap(24, -2, &two)).unwrap().get_pixel(0, 0).0, [3, 2, 1, 255]);
        assert_eq!(read(&bitmap(32, 1, &[1, 2, 3, 0, 4, 5, 6, 0])).unwrap().get_pixel(0, 0).0, [3, 2, 1, 255]);
        assert_eq!(read(&bitmap(32, 1, &[1, 2, 3, 0, 4, 5, 6, 9])).unwrap().get_pixel(0, 0).0, [3, 2, 1, 0]);
        let png = png_of_bmp(&STANDARD.encode(bitmap(24, 2, &two))).unwrap();
        assert_eq!(crate::picture_size(&png), Some((2, 2)));
    }

    #[test]
    fn a_damaged_bitmap_is_none() {
        let whole = bitmap(24, 2, &[0; 16]);
        for cut in 0..whole.len() - 2 {
            assert!(read(&whole[..cut]).is_none(), "{cut}");
        }
        assert!(read(&bitmap(24, i32::MIN, &[0; 16])).is_none() && read(&bitmap(8, 2, &[0; 16])).is_none());
        assert!(png_of_bmp("Qk==").is_none() && png_of_bmp("not one").is_none());
    }
}
