//! The EdgeDrop icon, drawn in code. The same art is used for the .exe icon (build.rs), the
//! tray icon and the shortcut icons, rendered at whatever size each one needs, so there are no
//! image files to keep in sync.
//!
//! This file is also compiled into build.rs, so it must not depend on anything outside std.

#![allow(dead_code)]

/// Straight-alpha BGRA pixels, top row first, `size` x `size`.
pub fn icon_bgra(size: u32) -> Vec<u8> {
    const SS: u32 = 4; // 4x4 supersampling for smooth edges
    let n = size as f32;
    let mut out = vec![0u8; (size * size * 4) as usize];
    for py in 0..size {
        for px in 0..size {
            let (mut r, mut g, mut b, mut hits) = (0f32, 0f32, 0f32, 0f32);
            for sy in 0..SS {
                for sx in 0..SS {
                    let x = (px as f32 + (sx as f32 + 0.5) / SS as f32) / n;
                    let y = (py as f32 + (sy as f32 + 0.5) / SS as f32) / n;
                    if let Some(c) = sample(x, y) {
                        r += c.0;
                        g += c.1;
                        b += c.2;
                        hits += 1.0;
                    }
                }
            }
            if hits > 0.0 {
                let i = ((py * size + px) * 4) as usize;
                out[i] = (b / hits).round() as u8;
                out[i + 1] = (g / hits).round() as u8;
                out[i + 2] = (r / hits).round() as u8;
                out[i + 3] = (hits / (SS * SS) as f32 * 255.0).round() as u8;
            }
        }
    }
    out
}

fn in_round_rect(x: f32, y: f32, l: f32, t: f32, r: f32, b: f32, rad: f32) -> bool {
    if x < l || x > r || y < t || y > b {
        return false;
    }
    let cx = x.clamp(l + rad, r - rad);
    let cy = y.clamp(t + rad, b - rad);
    (x - cx).powi(2) + (y - cy).powi(2) <= rad * rad
}

/// Colour at a point in unit coordinates, or None where the icon is transparent.
fn sample(x: f32, y: f32) -> Option<(f32, f32, f32)> {
    // Rounded dark tile with a soft vertical gradient.
    if !in_round_rect(x, y, 0.04, 0.04, 0.96, 0.96, 0.22) {
        return None;
    }
    // The screen-edge strip, in EdgeDrop blue.
    if in_round_rect(x, y, 0.70, 0.18, 0.83, 0.82, 0.065) {
        return Some((59.0, 130.0, 246.0));
    }
    // An arrow flying into the strip.
    let shaft = (0.17..=0.46).contains(&x) && (y - 0.5).abs() <= 0.055;
    let head = (0.40..=0.62).contains(&x) && (y - 0.5).abs() <= 0.19 * (0.62 - x) / 0.22;
    if shaft || head {
        return Some((244.0, 244.0, 246.0));
    }
    let t = ((y - 0.04) / 0.92).clamp(0.0, 1.0);
    Some((46.0 - 18.0 * t, 46.0 - 18.0 * t, 54.0 - 20.0 * t))
}

/// A Windows .ico file holding the icon at each of `sizes` (32-bit BMP entries, sizes <= 255).
pub fn ico_file(sizes: &[u32]) -> Vec<u8> {
    let mut images: Vec<Vec<u8>> = Vec::new();
    for &s in sizes {
        let px = icon_bgra(s);
        let mask_row = s.div_ceil(32) * 4;
        let mut img = Vec::new();
        // BITMAPINFOHEADER; the height covers the colour rows and the AND mask rows.
        for v in [40u32, s, s * 2] {
            img.extend_from_slice(&v.to_le_bytes());
        }
        img.extend_from_slice(&1u16.to_le_bytes());
        img.extend_from_slice(&32u16.to_le_bytes());
        for v in [0u32, s * s * 4 + mask_row * s, 0, 0, 0, 0] {
            img.extend_from_slice(&v.to_le_bytes());
        }
        for row in (0..s).rev() {
            let a = (row * s * 4) as usize;
            img.extend_from_slice(&px[a..a + (s * 4) as usize]);
        }
        img.extend(std::iter::repeat_n(0u8, (mask_row * s) as usize));
        images.push(img);
    }
    let mut out = Vec::new();
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&(sizes.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * sizes.len() as u32;
    for (s, img) in sizes.iter().zip(&images) {
        out.push(*s as u8);
        out.push(*s as u8);
        out.push(0);
        out.push(0);
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&32u16.to_le_bytes());
        out.extend_from_slice(&(img.len() as u32).to_le_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        offset += img.len() as u32;
    }
    for img in images {
        out.extend_from_slice(&img);
    }
    out
}

pub const ICO_SIZES: &[u32] = &[16, 20, 24, 32, 40, 48, 64];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_has_transparent_corners_and_opaque_centre() {
        let s = 32;
        let px = icon_bgra(s);
        assert_eq!(px[3], 0, "top-left corner is transparent");
        let mid = ((16 * s + 16) * 4) as usize;
        assert_eq!(px[mid + 3], 255);
    }

    #[test]
    fn ico_directory_is_consistent() {
        let ico = ico_file(&[16, 32]);
        assert_eq!(&ico[..6], &[0, 0, 1, 0, 2, 0]);
        let len0 = u32::from_le_bytes(ico[14..18].try_into().unwrap()) as usize;
        let off0 = u32::from_le_bytes(ico[18..22].try_into().unwrap()) as usize;
        let len1 = u32::from_le_bytes(ico[30..34].try_into().unwrap()) as usize;
        let off1 = u32::from_le_bytes(ico[34..38].try_into().unwrap()) as usize;
        assert_eq!(off0, 6 + 32);
        assert_eq!(off1, off0 + len0);
        assert_eq!(off1 + len1, ico.len());
    }
}
