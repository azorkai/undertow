//! Transport and small icons drawn with the painter: crisp at any scale and no font dependency.

use egui::epaint::{Mesh, PathShape};
use egui::{Color32, Painter, Pos2, Rect, Shape, Stroke, pos2, vec2};

pub fn play(p: &Painter, r: Rect, c: Color32) {
    let (w, h) = (r.width() * 0.62, r.height() * 0.7);
    let o = r.center() + vec2(r.width() * 0.04, 0.0);
    p.add(Shape::convex_polygon(
        vec![
            pos2(o.x - w / 2.0, o.y - h / 2.0),
            pos2(o.x + w / 2.0, o.y),
            pos2(o.x - w / 2.0, o.y + h / 2.0),
        ],
        c,
        Stroke::NONE,
    ));
}

pub fn pause(p: &Painter, r: Rect, c: Color32) {
    let (w, h) = (r.width() * 0.2, r.height() * 0.62);
    let gap = r.width() * 0.16;
    for dx in [-(gap / 2.0 + w), gap / 2.0] {
        let x = r.center().x + dx;
        p.rect_filled(
            Rect::from_min_size(pos2(x, r.center().y - h / 2.0), vec2(w, h)),
            2.0,
            c,
        );
    }
}

/// Skip button: `forward` points right.
pub fn skip(p: &Painter, r: Rect, c: Color32, forward: bool) {
    let s = if forward { 1.0 } else { -1.0 };
    let (w, h) = (r.width() * 0.34, r.height() * 0.5);
    let cx = r.center().x - s * r.width() * 0.08;
    let cy = r.center().y;
    p.add(Shape::convex_polygon(
        vec![
            pos2(cx - s * w / 2.0, cy - h / 2.0),
            pos2(cx + s * w / 2.0, cy),
            pos2(cx - s * w / 2.0, cy + h / 2.0),
        ],
        c,
        Stroke::NONE,
    ));
    let bx = cx + s * (w / 2.0 + r.width() * 0.07);
    p.rect_filled(
        Rect::from_center_size(pos2(bx, cy), vec2(r.width() * 0.09, h)),
        1.5,
        c,
    );
}

pub fn heart_points(center: Pos2, size: f32) -> Vec<Pos2> {
    (0..48)
        .map(|i| {
            let t = i as f32 / 48.0 * std::f32::consts::TAU;
            let x = 16.0 * t.sin().powi(3);
            let y =
                13.0 * t.cos() - 5.0 * (2.0 * t).cos() - 2.0 * (3.0 * t).cos() - (4.0 * t).cos();
            pos2(
                center.x + x / 34.0 * size,
                center.y - y / 34.0 * size + size * 0.04,
            )
        })
        .collect()
}

pub fn heart(p: &Painter, r: Rect, c: Color32, filled: bool) {
    let size = r.width().min(r.height()) * 0.78;
    let pts = heart_points(r.center(), size);
    if filled {
        // Fan from the centre: the outline is star-shaped, so this fills it without artefacts.
        let mut mesh = Mesh::default();
        mesh.colored_vertex(r.center(), c);
        for pt in &pts {
            mesh.colored_vertex(*pt, c);
        }
        let n = pts.len() as u32;
        for i in 0..n {
            mesh.add_triangle(0, 1 + i, 1 + (i + 1) % n);
        }
        p.add(Shape::mesh(mesh));
    }
    p.add(PathShape::closed_line(pts, Stroke::new(1.6, c)));
}

pub fn chevron_left(p: &Painter, r: Rect, c: Color32) {
    let (w, h) = (r.width() * 0.22, r.height() * 0.3);
    let o = r.center();
    p.add(PathShape::line(
        vec![
            pos2(o.x + w / 2.0, o.y - h),
            pos2(o.x - w / 2.0, o.y),
            pos2(o.x + w / 2.0, o.y + h),
        ],
        Stroke::new(2.0, c),
    ));
}

pub fn speaker(p: &Painter, r: Rect, c: Color32, level: f32) {
    let o = r.center();
    let s = r.height() * 0.28;
    p.add(Shape::convex_polygon(
        vec![
            pos2(o.x - s * 1.5, o.y - s * 0.5),
            pos2(o.x - s * 0.6, o.y - s * 0.5),
            pos2(o.x + s * 0.4, o.y - s * 1.2),
            pos2(o.x + s * 0.4, o.y + s * 1.2),
            pos2(o.x - s * 0.6, o.y + s * 0.5),
            pos2(o.x - s * 1.5, o.y + s * 0.5),
        ],
        c,
        Stroke::NONE,
    ));
    for (i, k) in [0.9f32, 1.6].into_iter().enumerate() {
        if level < 0.05 + i as f32 * 0.45 {
            break;
        }
        let arc: Vec<Pos2> = (-5..=5)
            .map(|j| {
                let a = j as f32 / 5.0 * 0.9;
                pos2(o.x + s * 0.7 + k * s * a.cos() * 0.8, o.y + k * s * a.sin())
            })
            .collect();
        p.add(PathShape::line(arc, Stroke::new(1.4, c)));
    }
}

pub fn cross(p: &Painter, r: Rect, c: Color32) {
    let d = r.width().min(r.height()) * 0.2;
    let o = r.center();
    let s = Stroke::new(1.6, c);
    p.line_segment([pos2(o.x - d, o.y - d), pos2(o.x + d, o.y + d)], s);
    p.line_segment([pos2(o.x - d, o.y + d), pos2(o.x + d, o.y - d)], s);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heart_stays_inside_its_box() {
        let pts = heart_points(pos2(50.0, 50.0), 20.0);
        for p in pts {
            assert!(
                (p.x - 50.0).abs() <= 11.0 && (p.y - 50.0).abs() <= 11.0,
                "{p:?}"
            );
        }
    }
}
