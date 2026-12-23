//! Annotation layer: pen / line / rectangle / circle shapes stored
//! in full-image UV coordinates (0..1), so they track digital
//! zoom/pan. Rasterised into the annotated snapshot copy; the
//! clean snapshot never contains them.

#[derive(Clone, Debug)]
pub enum Shape {
    Pen(Vec<(f32, f32)>),
    Line((f32, f32), (f32, f32)),
    Rect((f32, f32), (f32, f32)),
    /// Ellipse inscribed in the bounding box.
    Circle((f32, f32), (f32, f32)),
}

#[derive(Clone, Debug)]
pub struct Stroke {
    pub shape: Shape,
    pub color: [u8; 3],
    /// Width in pixels at full image width.
    pub width: f32,
}

impl Shape {
    /// Points used for eraser hit-testing (sampled along the shape).
    pub fn hit_points(&self) -> Vec<(f32, f32)> {
        match self {
            Shape::Pen(pts) => pts.clone(),
            Shape::Line(a, b) => sample_line(*a, *b, 32),
            Shape::Rect(a, b) => {
                let (x0, x1) = (a.0.min(b.0), a.0.max(b.0));
                let (y0, y1) = (a.1.min(b.1), a.1.max(b.1));
                let mut v = sample_line((x0, y0), (x1, y0), 16);
                v.extend(sample_line((x1, y0), (x1, y1), 16));
                v.extend(sample_line((x1, y1), (x0, y1), 16));
                v.extend(sample_line((x0, y1), (x0, y0), 16));
                v
            }
            Shape::Circle(a, b) => {
                let (cx, cy) = ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0);
                let (rx, ry) = ((b.0 - a.0).abs() / 2.0, (b.1 - a.1).abs() / 2.0);
                (0..48)
                    .map(|i| {
                        let t = i as f32 / 48.0 * std::f32::consts::TAU;
                        (cx + rx * t.cos(), cy + ry * t.sin())
                    })
                    .collect()
            }
        }
    }
}

fn sample_line(a: (f32, f32), b: (f32, f32), n: usize) -> Vec<(f32, f32)> {
    (0..=n)
        .map(|i| {
            let t = i as f32 / n as f32;
            (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t)
        })
        .collect()
}

/// Draw all strokes into an RGB buffer that shows the crop window
/// (u0,v0)-(u1,v1) of the full image.
pub fn rasterize(
    rgb: &mut [u8],
    w: u32,
    h: u32,
    crop: (f32, f32, f32, f32),
    strokes: &[Stroke],
) {
    let (u0, v0, u1, v1) = crop;
    let to_px = |p: (f32, f32)| -> (f32, f32) {
        (
            (p.0 - u0) / (u1 - u0) * w as f32,
            (p.1 - v0) / (v1 - v0) * h as f32,
        )
    };
    // Stroke width scales with how much of the full width is shown.
    let width_scale = 1.0 / (u1 - u0);
    for stroke in strokes {
        let pts = stroke.shape.hit_points();
        let radius = (stroke.width * width_scale / 2.0).max(0.5);
        for seg in pts.windows(2) {
            draw_segment(rgb, w, h, to_px(seg[0]), to_px(seg[1]), radius, stroke.color);
        }
        if pts.len() == 1 {
            draw_segment(rgb, w, h, to_px(pts[0]), to_px(pts[0]), radius, stroke.color);
        }
    }
}

fn draw_segment(
    rgb: &mut [u8],
    w: u32,
    h: u32,
    a: (f32, f32),
    b: (f32, f32),
    radius: f32,
    color: [u8; 3],
) {
    let min_x = ((a.0.min(b.0) - radius - 1.0).floor() as i32).max(0);
    let max_x = ((a.0.max(b.0) + radius + 1.0).ceil() as i32).min(w as i32 - 1);
    let min_y = ((a.1.min(b.1) - radius - 1.0).floor() as i32).max(0);
    let max_y = ((a.1.max(b.1) + radius + 1.0).ceil() as i32).min(h as i32 - 1);
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len2 = dx * dx + dy * dy;
    for y in min_y..=max_y {
        for x in min_x..=max_x {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            let t = if len2 > 0.0 {
                (((px - a.0) * dx + (py - a.1) * dy) / len2).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let (cx, cy) = (a.0 + dx * t, a.1 + dy * t);
            if (px - cx).powi(2) + (py - cy).powi(2) <= radius * radius {
                let i = ((y as u32 * w + x as u32) * 3) as usize;
                if i + 2 < rgb.len() {
                    rgb[i..i + 3].copy_from_slice(&color);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rasterize_line_paints_pixels() {
        let mut rgb = vec![0u8; 100 * 100 * 3];
        let strokes = vec![Stroke {
            shape: Shape::Line((0.1, 0.5), (0.9, 0.5)),
            color: [255, 0, 0],
            width: 4.0,
        }];
        rasterize(&mut rgb, 100, 100, (0.0, 0.0, 1.0, 1.0), &strokes);
        let centre = ((50 * 100 + 50) * 3) as usize;
        assert_eq!(&rgb[centre..centre + 3], &[255, 0, 0]);
        let corner = 0;
        assert_eq!(&rgb[corner..corner + 3], &[0, 0, 0]);
    }

    #[test]
    fn rasterize_respects_crop() {
        // Shape at full-image centre; crop shows only top-left quarter,
        // so nothing should be painted.
        let mut rgb = vec![0u8; 100 * 100 * 3];
        let strokes = vec![Stroke {
            shape: Shape::Circle((0.4, 0.4), (0.6, 0.6)),
            color: [0, 255, 0],
            width: 4.0,
        }];
        rasterize(&mut rgb, 100, 100, (0.0, 0.0, 0.25, 0.25), &strokes);
        assert!(rgb.iter().all(|&b| b == 0));
    }
}
