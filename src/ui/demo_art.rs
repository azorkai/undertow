//! Test-only: original abstract cover art, generated from an album title. The screenshots in
//! `docs/screens` use it so they show real-looking covers without borrowing anyone's artwork.
//! The same title always gives the same picture.

use std::f32::consts::TAU;

type Rgb = [f32; 3];

/// Top colour, bottom colour and two accents.
const PALETTES: [[u32; 4]; 8] = [
    [0x2b1b4a, 0xe4572e, 0xf6c667, 0x1a1033],
    [0x0b3954, 0x087e8b, 0xf4e285, 0xff5a5f],
    [0x1f2d1f, 0x5b7c4f, 0xe9d8a6, 0xca6702],
    [0x2d1e3e, 0x9a4c95, 0xffd6a5, 0x7bdff2],
    [0xefe2c6, 0xd9a566, 0x2b3a67, 0xc8553d],
    [0xdfe9f3, 0x8fb8de, 0x1b2a49, 0xf26430],
    [0x141414, 0x3d1f1f, 0xff7b54, 0xffb26b],
    [0x0e2a2b, 0x2a9d8f, 0xe9c46a, 0xf4f1de],
];

const STYLES: u64 = 6;

fn hex(c: u32) -> Rgb {
    [
        ((c >> 16) & 255) as f32 / 255.0,
        ((c >> 8) & 255) as f32 / 255.0,
        (c & 255) as f32 / 255.0,
    ]
}

fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let t = t.clamp(0.0, 1.0);
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

/// `top` laid over `base` with coverage `c` (0..1).
fn over(base: Rgb, top: Rgb, c: f32) -> Rgb {
    mix(base, top, c)
}

/// Anti-aliased coverage from a signed distance in unit coordinates (negative = inside).
fn cov(d: f32, size: f32) -> f32 {
    (0.5 - d * size).clamp(0.0, 1.0)
}

fn fnv(seed: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in seed.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    // Spread the low bits so style and palette do not move together.
    h ^= h >> 33;
    h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
    h ^ (h >> 29)
}

/// Which look a title gets: `(style, palette)`.
pub fn look(seed: &str) -> (u64, usize) {
    let h = fnv(seed);
    (h % STYLES, ((h >> 12) % PALETTES.len() as u64) as usize)
}

fn unit(h: u64, shift: u32) -> f32 {
    ((h >> shift) & 0xffff) as f32 / 65535.0
}

fn len(x: f32, y: f32) -> f32 {
    (x * x + y * y).sqrt()
}

fn pixel(style: u64, pal: [Rgb; 4], h: u64, size: f32, u: f32, v: f32) -> Rgb {
    let [top, bottom, a, b] = pal;
    let sky = mix(top, bottom, v);
    match style {
        // A low sun cut by horizontal slits.
        0 => {
            let cy = 0.52 + 0.08 * unit(h, 20);
            let mut c = cov(len(u - 0.5, v - cy) - 0.28, size);
            if v > cy {
                let t = (v - cy) / 0.28;
                let f = ((v - cy) * 16.0).fract();
                let slit = (f - t * 0.7).clamp(0.0, 1.0);
                c *= 1.0 - (slit * size * 0.06).clamp(0.0, 1.0);
            }
            over(sky, a, c)
        }
        // Concentric rings around an off-centre point.
        1 => {
            let (cx, cy) = (0.3 + 0.4 * unit(h, 20), 0.3 + 0.4 * unit(h, 36));
            let r = len(u - cx, v - cy);
            let n = 7.0;
            let d = ((r * n).fract() - 0.5).abs() - 0.2;
            let fade = (1.1 - r).clamp(0.0, 1.0);
            let ring = cov(d / n, size) * fade;
            let base = over(sky, a, ring);
            over(base, b, cov(r - 0.07, size))
        }
        // Bauhaus: a 2x2 grid of simple shapes.
        2 => {
            let (cx, cy) = ((u * 2.0).floor(), (v * 2.0).floor());
            let (lx, ly) = (u * 2.0 - cx, v * 2.0 - cy);
            let cell = (h >> (((cx as u32) * 2 + cy as u32) * 4)) & 15;
            let bg = if (cx + cy) as i32 % 2 == 0 {
                top
            } else {
                bottom
            };
            let k = size / 2.0;
            match cell % 4 {
                0 => over(bg, a, cov(len(lx - 0.5, ly - 0.5) - 0.38, k)),
                1 => {
                    let (px, py) = (((cell >> 2) & 1) as f32, ((cell >> 3) & 1) as f32);
                    over(bg, b, cov(len(lx - px, ly - py) - 0.9, k))
                }
                2 => over(bg, a, cov(((lx - 0.5).abs() + (ly - 0.5).abs()) - 0.42, k)),
                _ => over(bg, b, cov(((lx + ly) - 1.0).abs() - 0.16, k)),
            }
        }
        // Horizon: a half sun over a striped sea.
        3 => {
            let horizon = 0.6;
            if v < horizon {
                let s = mix(top, bottom, v / horizon);
                over(s, a, cov(len(u - 0.5, v - horizon) - 0.26, size))
            } else {
                let dv = v - horizon;
                let sea = mix(bottom, top, (dv * 1.6).min(1.0));
                let f = (dv * 18.0).fract();
                let width = 0.26;
                let line = if f < 0.5 && (u - 0.5).abs() < width {
                    1.0
                } else {
                    0.0
                };
                over(sea, a, line * 0.9)
            }
        }
        // Layered waves.
        4 => {
            let phase = unit(h, 20) * TAU;
            let freq = 1.5 + 1.5 * unit(h, 36);
            let mut c = top;
            for i in 0..6 {
                let t = i as f32 / 5.0;
                let y = 0.22 + 0.13 * i as f32 + 0.045 * (u * TAU * freq + phase + t * 2.0).sin();
                let layer = mix(mix(bottom, a, t * 0.7), b, if i == 5 { 0.5 } else { 0.0 });
                c = over(c, layer, cov(y - v, size));
            }
            c
        }
        // Orbits around a planet.
        _ => {
            let dark = mix([0.04, 0.05, 0.07], bottom, 0.25 + 0.2 * (1.0 - v));
            let (x, y) = (u - 0.5, v - 0.5);
            let mut c = dark;
            for k in 0..3 {
                let ang = unit(h, 20 + k * 8) * TAU;
                let (s, co) = ang.sin_cos();
                let (rx, ry) = (x * co + y * s, (-x * s + y * co) * (1.6 + k as f32 * 0.5));
                let radius = 0.26 + 0.09 * k as f32;
                let d = (len(rx, ry) - radius).abs() * 0.75 - 0.0035;
                c = over(c, if k == 1 { b } else { a }, cov(d, size) * 0.85);
                let dot = len(
                    rx - radius * (ang + 1.0).cos(),
                    ry - radius * (ang + 1.0).sin(),
                );
                c = over(c, b, cov(dot * 0.7 - 0.018, size));
            }
            let planet = len(x, y);
            let shade = mix(a, b, ((x + y) * 1.6 + 0.5).clamp(0.0, 1.0));
            over(c, shade, cov(planet - 0.12, size))
        }
    }
}

/// A square PNG cover of `size` pixels for `seed` (the album title), look chosen from the title.
pub fn cover_png(seed: &str, size: u32) -> Vec<u8> {
    let (style, pal) = look(seed);
    cover_png_as(seed, style, pal, size)
}

/// Like [`cover_png`] with the look given: `style` 0..6 and `pal` 0..8 wrap around. The title
/// still shapes the details, so two albums with the same look differ.
pub fn cover_png_as(seed: &str, style: u64, pal: usize, size: u32) -> Vec<u8> {
    let h = fnv(seed);
    let (style, pal) = (style % STYLES, pal % PALETTES.len());
    let p = PALETTES[pal].map(hex);
    let s = size as f32;
    let mut img = image::RgbaImage::new(size, size);
    for (x, y, px) in img.enumerate_pixels_mut() {
        let (u, v) = ((x as f32 + 0.5) / s, (y as f32 + 0.5) / s);
        let c = pixel(style, p, h, s, u, v);
        // A soft vignette keeps the flat colours from looking like a stock fill.
        let vg = 1.0 - 0.22 * (len(u - 0.5, v - 0.5) * 1.4).powi(2);
        *px = image::Rgba([
            (c[0] * vg * 255.0).clamp(0.0, 255.0) as u8,
            (c[1] * vg * 255.0).clamp(0.0, 255.0) as u8,
            (c[2] * vg * 255.0).clamp(0.0, 255.0) as u8,
            255,
        ]);
    }
    let mut out = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .expect("encode png");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_title_same_picture_and_it_decodes() {
        let a = cover_png("Salt Meridian", 96);
        assert_eq!(a, cover_png("Salt Meridian", 96));
        assert_ne!(a, cover_png("Copper Weather", 96));
        let img = crate::images::decode_cover(&a, 256).unwrap();
        assert_eq!(img.resolution(), [96, 96]);
    }

    #[test]
    fn every_style_and_palette_renders() {
        for style in 0..STYLES {
            for pal in &PALETTES {
                let p = pal.map(hex);
                for (u, v) in [(0.1, 0.1), (0.5, 0.5), (0.9, 0.7)] {
                    let c = pixel(style, p, 0x1234_5678_9abc, 64.0, u, v);
                    assert!(c.iter().all(|x| x.is_finite()));
                }
            }
        }
    }
}
