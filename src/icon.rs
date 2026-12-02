//! The application icon, drawn from a few circles so no binary asset has to be shipped.
//! A rounded graphite tile with two open rings (an undertow) and a dot at the centre.

use std::f32::consts::PI;

fn sd_round_rect(x: f32, y: f32, half: f32, r: f32) -> f32 {
    let (qx, qy) = (x.abs() - half + r, y.abs() - half + r);
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r
}

/// Coverage (0..1) of an arc of a ring at distance `d` from the centre and angle `a` (radians).
fn arc(d: f32, a: f32, radius: f32, thick: f32, gap_from: f32, gap_to: f32, aa: f32) -> f32 {
    let ring = 1.0 - ((d - radius).abs() - thick / 2.0).clamp(-aa, aa) / aa * 0.5 - 0.5;
    let mut ang = a.rem_euclid(2.0 * PI);
    if ang < 0.0 {
        ang += 2.0 * PI;
    }
    let in_gap = ang >= gap_from && ang <= gap_to;
    if in_gap { 0.0 } else { ring.clamp(0.0, 1.0) }
}

/// RGBA, `size` x `size`.
pub fn rgba(size: u32) -> Vec<u8> {
    let bg = [0x15u8, 0x18, 0x1c];
    let fg = [0x35u8, 0xc2, 0xa1];
    let ss = 3;
    let mut out = vec![0u8; (size * size * 4) as usize];
    for py in 0..size {
        for px in 0..size {
            let (mut cov_tile, mut cov_mark) = (0.0f32, 0.0f32);
            for sy in 0..ss {
                for sx in 0..ss {
                    let x = ((px as f32 + (sx as f32 + 0.5) / ss as f32) / size as f32 - 0.5) * 2.0;
                    let y = ((py as f32 + (sy as f32 + 0.5) / ss as f32) / size as f32 - 0.5) * 2.0;
                    let aa = 2.0 / size as f32 / ss as f32;
                    let tile =
                        1.0 - (sd_round_rect(x, y, 0.94, 0.42) / aa).clamp(-1.0, 1.0) * 0.5 - 0.5;
                    let d = x.hypot(y);
                    let a = y.atan2(x);
                    let r1 = arc(d, a, 0.62, 0.15, 0.35, 1.25, aa);
                    let r2 = arc(d, a, 0.36, 0.15, 3.5, 4.4, aa);
                    let dot = 1.0 - ((d - 0.1) / aa).clamp(-1.0, 1.0) * 0.5 - 0.5;
                    cov_tile += tile.clamp(0.0, 1.0);
                    cov_mark += r1.max(r2).max(dot.clamp(0.0, 1.0));
                }
            }
            let n = (ss * ss) as f32;
            let (t, m) = (cov_tile / n, cov_mark / n);
            let i = ((py * size + px) * 4) as usize;
            for c in 0..3 {
                out[i + c] = (bg[c] as f32 * (1.0 - m) + fg[c] as f32 * m).round() as u8;
            }
            out[i + 3] = (t * 255.0).round() as u8;
        }
    }
    out
}

pub fn png(size: u32) -> Vec<u8> {
    let img = image::RgbaImage::from_raw(size, size, rgba(size)).expect("icon buffer size");
    let mut out = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .expect("encode icon");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corners_are_transparent_and_the_centre_is_the_mark() {
        let s = 128;
        let px = rgba(s);
        let at = |x: u32, y: u32| &px[((y * s + x) * 4) as usize..][..4];
        assert_eq!(at(0, 0)[3], 0, "outside the tile");
        let c = at(s / 2, s / 2);
        assert_eq!(c[3], 255);
        assert!(c[1] > 150, "teal dot at the centre: {c:?}");
        let bgp = at(s / 2 + s / 8, s / 2 + s / 8);
        assert!(bgp[1] < 80 || bgp[1] > 150, "{bgp:?}");
    }
}
