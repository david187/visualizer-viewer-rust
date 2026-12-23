//! Pixel transforms mirroring the original app's ImageFlow `Adjuster`/`Filter`
//! stages: digital zoom crop, rotate, mirror, and the accessibility filters.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum VideoFilter {
    None,
    BlackWhite,
    InvertedBlackWhite,
    RedOnBlack,
    YellowOnBlack,
    YellowOnBlue,
    WhiteOnBlue,
    Invert,
    GrayScale,
    Sepia,
}

impl VideoFilter {
    pub const ALL: [VideoFilter; 10] = [
        VideoFilter::None,
        VideoFilter::BlackWhite,
        VideoFilter::InvertedBlackWhite,
        VideoFilter::RedOnBlack,
        VideoFilter::YellowOnBlack,
        VideoFilter::YellowOnBlue,
        VideoFilter::WhiteOnBlue,
        VideoFilter::Invert,
        VideoFilter::GrayScale,
        VideoFilter::Sepia,
    ];

    pub fn label(self) -> &'static str {
        match self {
            VideoFilter::None => "Normal",
            VideoFilter::BlackWhite => "Black & White",
            VideoFilter::InvertedBlackWhite => "Inverted B&W",
            VideoFilter::RedOnBlack => "Red On Black",
            VideoFilter::YellowOnBlack => "Yellow On Black",
            VideoFilter::YellowOnBlue => "Yellow On Blue",
            VideoFilter::WhiteOnBlue => "White On Blue",
            VideoFilter::Invert => "Inverted Color",
            VideoFilter::GrayScale => "Grayscale",
            VideoFilter::Sepia => "Sepia",
        }
    }
}

fn luminance(r: u8, g: u8, b: u8) -> u8 {
    // ITU-R BT.601 luma, integer approximation.
    ((r as u32 * 299 + g as u32 * 587 + b as u32 * 114) / 1000) as u8
}

/// Apply a video filter in place to a packed RGB8 buffer.
pub fn apply_filter(rgb: &mut [u8], filter: VideoFilter) {
    if filter == VideoFilter::None {
        return;
    }
    for px in rgb.chunks_exact_mut(3) {
        let (r, g, b) = (px[0], px[1], px[2]);
        let y = luminance(r, g, b);
        let out: [u8; 3] = match filter {
            VideoFilter::None => [r, g, b],
            VideoFilter::GrayScale => [y, y, y],
            VideoFilter::BlackWhite => {
                if y >= 128 { [255, 255, 255] } else { [0, 0, 0] }
            }
            VideoFilter::InvertedBlackWhite => {
                if y >= 128 { [0, 0, 0] } else { [255, 255, 255] }
            }
            VideoFilter::RedOnBlack => [y, 0, 0],
            VideoFilter::YellowOnBlack => [y, y, 0],
            VideoFilter::YellowOnBlue => {
                if y >= 128 { [255, 255, 0] } else { [0, 0, 255] }
            }
            VideoFilter::WhiteOnBlue => {
                if y >= 128 { [255, 255, 255] } else { [0, 0, 255] }
            }
            VideoFilter::Invert => [255 - r, 255 - g, 255 - b],
            VideoFilter::Sepia => {
                let tr = (r as f32 * 0.393 + g as f32 * 0.769 + b as f32 * 0.189).min(255.0);
                let tg = (r as f32 * 0.349 + g as f32 * 0.686 + b as f32 * 0.168).min(255.0);
                let tb = (r as f32 * 0.272 + g as f32 * 0.534 + b as f32 * 0.131).min(255.0);
                [tr as u8, tg as u8, tb as u8]
            }
        };
        px.copy_from_slice(&out);
    }
}

/// Rotate by 0/90/180/270 degrees clockwise and optionally mirror.
/// Returns the new buffer and dimensions.
pub fn rotate_mirror(
    rgb: &[u8],
    width: u32,
    height: u32,
    rotate_deg: u16,
    mirror_h: bool,
    mirror_v: bool,
) -> (Vec<u8>, u32, u32) {
    let (w, h) = (width as usize, height as usize);
    if rgb.len() < w * h * 3 || (rotate_deg % 360 == 0 && !mirror_h && !mirror_v) {
        return (rgb.to_vec(), width, height);
    }
    let swap = rotate_deg % 180 == 90;
    let (nw, nh) = if swap { (h, w) } else { (w, h) };
    let mut out = vec![0u8; nw * nh * 3];
    for y in 0..h {
        for x in 0..w {
            // mirror first, then rotate clockwise
            let mx = if mirror_h { w - 1 - x } else { x };
            let my = if mirror_v { h - 1 - y } else { y };
            let (dx, dy) = match rotate_deg % 360 {
                90 => (h - 1 - my, mx),
                180 => (w - 1 - mx, h - 1 - my),
                270 => (my, w - 1 - mx),
                _ => (mx, my),
            };
            let src = (y * w + x) * 3;
            let dst = (dy * nw + dx) * 3;
            out[dst..dst + 3].copy_from_slice(&rgb[src..src + 3]);
        }
    }
    (out, nw as u32, nh as u32)
}

/// Normalized crop rectangle (u0, v0, u1, v1) for a digital-zoom factor and
/// a normalized pan centre. Centre is clamped so the crop stays in frame.
pub fn zoom_uv(zoom: f32, centre: (f32, f32)) -> (f32, f32, f32, f32) {
    let zoom = zoom.clamp(1.0, 20.0);
    let half = 0.5 / zoom;
    let cx = centre.0.clamp(half, 1.0 - half);
    let cy = centre.1.clamp(half, 1.0 - half);
    (cx - half, cy - half, cx + half, cy + half)
}

/// Crop a packed RGB8 buffer to the digital-zoom region (for snapshots).
pub fn crop_zoom(
    rgb: &[u8],
    width: u32,
    height: u32,
    zoom: f32,
    centre: (f32, f32),
) -> (Vec<u8>, u32, u32) {
    if zoom <= 1.001 {
        return (rgb.to_vec(), width, height);
    }
    let (u0, v0, u1, v1) = zoom_uv(zoom, centre);
    let x0 = (u0 * width as f32).floor() as u32;
    let y0 = (v0 * height as f32).floor() as u32;
    let x1 = ((u1 * width as f32).ceil() as u32).min(width);
    let y1 = ((v1 * height as f32).ceil() as u32).min(height);
    let (cw, ch) = (x1.saturating_sub(x0).max(1), y1.saturating_sub(y0).max(1));
    let mut out = Vec::with_capacity((cw * ch * 3) as usize);
    for y in y0..y0 + ch {
        let start = ((y * width + x0) * 3) as usize;
        out.extend_from_slice(&rgb[start..start + (cw * 3) as usize]);
    }
    (out, cw, ch)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zoom_uv_clamps_centre() {
        let (u0, v0, u1, v1) = zoom_uv(2.0, (0.0, 1.0));
        assert!((u0 - 0.0).abs() < 1e-6);
        assert!((u1 - 0.5).abs() < 1e-6);
        assert!((v0 - 0.5).abs() < 1e-6);
        assert!((v1 - 1.0).abs() < 1e-6);
    }

    #[test]
    fn rotate_90_swaps_dimensions() {
        // 2x1 image: red, green -> 1x2 after 90 CW: red on top, green below
        let rgb = vec![255, 0, 0, 0, 255, 0];
        let (out, w, h) = rotate_mirror(&rgb, 2, 1, 90, false, false);
        assert_eq!((w, h), (1, 2));
        assert_eq!(out, vec![255, 0, 0, 0, 255, 0]);
    }

    #[test]
    fn mirror_h_flips() {
        let rgb = vec![255, 0, 0, 0, 255, 0];
        let (out, w, h) = rotate_mirror(&rgb, 2, 1, 0, true, false);
        assert_eq!((w, h), (2, 1));
        assert_eq!(out, vec![0, 255, 0, 255, 0, 0]);
    }

    #[test]
    fn grayscale_filter() {
        let mut rgb = vec![255, 0, 0];
        apply_filter(&mut rgb, VideoFilter::GrayScale);
        assert_eq!(rgb, vec![76, 76, 76]);
    }

    #[test]
    fn crop_zoom_centre() {
        // 4x4, zoom 2 -> centre 2x2
        let mut rgb = vec![0u8; 4 * 4 * 3];
        for i in 0..16 {
            rgb[i * 3] = i as u8;
        }
        let (out, w, h) = crop_zoom(&rgb, 4, 4, 2.0, (0.5, 0.5));
        assert_eq!((w, h), (2, 2));
        let reds: Vec<u8> = out.chunks_exact(3).map(|p| p[0]).collect();
        assert_eq!(reds, vec![5, 6, 9, 10]);
    }
}
