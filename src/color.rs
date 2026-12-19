//! Доминирующий цвет обложки для фона экрана «Сейчас играет».

use image::RgbaImage;
use image::imageops::{FilterType, resize};

/// Цвет, если на обложке нет подходящих пикселей.
pub const FALLBACK: [u8; 3] = [0x2a, 0x2a, 0x33];

/// Уменьшает до 16×16, отбрасывает слишком тёмные, слишком светлые
/// и ненасыщенные пиксели, усредняет остальное.
pub fn dominant_color(img: &RgbaImage) -> [u8; 3] {
    let small = resize(img, 16, 16, FilterType::Triangle);
    let (mut sum, mut n) = ([0u32; 3], 0u32);
    for p in small.pixels() {
        let [r, g, b, a] = p.0;
        if a < 128 {
            continue;
        }
        let (rf, gf, bf) = (r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0);
        let max = rf.max(gf).max(bf);
        let min = rf.min(gf).min(bf);
        let l = (max + min) / 2.0;
        let s = if max == min { 0.0 } else { (max - min) / (1.0 - (2.0 * l - 1.0).abs()) };
        if !(0.08..=0.92).contains(&l) || s < 0.15 {
            continue;
        }
        sum[0] += r as u32;
        sum[1] += g as u32;
        sum[2] += b as u32;
        n += 1;
    }
    if n == 0 {
        return FALLBACK;
    }
    [(sum[0] / n) as u8, (sum[1] / n) as u8, (sum[2] / n) as u8]
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgba, RgbaImage};

    #[test]
    fn dominant_color_red_image() {
        let mut img = RgbaImage::from_pixel(64, 64, Rgba([200, 30, 40, 255]));
        for x in 0..64 {
            img.put_pixel(x, 0, Rgba([0, 0, 0, 255]));
        }
        let [r, g, b] = dominant_color(&img);
        assert!(r > 150 && g < 80 && b < 80, "{r},{g},{b}");
    }

    #[test]
    fn dominant_color_black_white_fallback() {
        let mut img = RgbaImage::from_pixel(32, 32, Rgba([0, 0, 0, 255]));
        for y in 0..16 {
            for x in 0..32 {
                img.put_pixel(x, y, Rgba([255, 255, 255, 255]));
            }
        }
        assert_eq!(dominant_color(&img), [0x2a, 0x2a, 0x33]);
    }

    #[test]
    fn dominant_color_ignores_gray() {
        let mut img = RgbaImage::from_pixel(32, 32, Rgba([128, 128, 128, 255]));
        for x in 0..8 {
            for y in 0..32 {
                img.put_pixel(x, y, Rgba([30, 90, 220, 255]));
            }
        }
        let [r, _, b] = dominant_color(&img);
        assert!(b > 150 && r < 80, "серые пиксели без насыщенности отброшены");
    }
}
