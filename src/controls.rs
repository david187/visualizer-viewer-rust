//! Camera-control state shared between the capture thread and the UI.
//! Capability-driven model, like the original app:
//! every control carries min/max/step/default/current plus an auto flag.

use nokhwa::utils::{CameraFormat, ControlValueDescription, FrameFormat, KnownCameraControl};

#[derive(Clone, Debug)]
pub struct ControlState {
    pub kind: KnownCameraControl,
    pub name: String,
    pub min: i64,
    pub max: i64,
    pub step: i64,
    pub value: i64,
    pub default: i64,
    /// `Some(true)` = automatic (AF/AE/AWB), `Some(false)` = manual,
    /// `None` = the device/driver does not expose an auto flag.
    pub auto: Option<bool>,
    /// True when min/max were synthesised (driver reported a bare value).
    pub range_is_approx: bool,
}

impl ControlState {
    pub fn from_nokhwa(c: &nokhwa::utils::CameraControl) -> Option<Self> {
        let auto = c.flag().iter().find_map(|f| match f {
            nokhwa::utils::KnownCameraControlFlag::Automatic => Some(true),
            nokhwa::utils::KnownCameraControlFlag::Manual => Some(false),
            _ => None,
        });
        let (min, max, step, value, default, approx) = match c.description() {
            ControlValueDescription::IntegerRange {
                min,
                max,
                value,
                step,
                default,
            } => (*min, *max, (*step).max(1), *value, *default, false),
            ControlValueDescription::Integer {
                value,
                default,
                step,
            } => {
                // e.g. nokhwa's Windows backend reports Focus/Exposure as a
                // bare integer. UVC absolute focus is typically 0..=255;
                // the DirectShow layer (Windows) replaces this with the
                // real GetRange() values when available.
                let (lo, hi) = if (0..=255).contains(value) {
                    (0, 255)
                } else {
                    (value - 100, value + 100)
                };
                (lo, hi, (*step).max(1), *value, *default, true)
            }
            ControlValueDescription::Boolean { value, default } => {
                (0, 1, 1, i64::from(*value), i64::from(*default), false)
            }
            ControlValueDescription::Enum {
                value,
                possible,
                default,
            } => (
                *possible.iter().min().unwrap_or(&0),
                *possible.iter().max().unwrap_or(&0),
                1,
                *value,
                *default,
                false,
            ),
            _ => return None,
        };
        Some(Self {
            kind: c.control(),
            name: c.name().to_string(),
            min,
            max,
            step,
            value,
            default,
            auto,
            range_is_approx: approx,
        })
    }

    pub fn clamp_value(&self, v: i64) -> i64 {
        let v = v.clamp(self.min, self.max);
        if self.step > 1 {
            let snapped = self.min + ((v - self.min) / self.step) * self.step;
            snapped.clamp(self.min, self.max)
        } else {
            v
        }
    }
}

/// Controls shown in the main panel (focus/zoom get dedicated widgets;
/// the rest go into the image-adjustment section).
pub fn is_primary(kind: KnownCameraControl) -> bool {
    matches!(kind, KnownCameraControl::Focus | KnownCameraControl::Zoom)
}

/// Pick a sensible default format: prefer MJPEG (document cameras stream
/// their high resolutions as MJPEG), target ~1080p so preview decode stays
/// cheap, then higher fps. The user can switch format in the UI.
pub fn pick_default_format(formats: &[CameraFormat]) -> Option<CameraFormat> {
    fn score(f: &CameraFormat) -> (i64, i64, i64) {
        let res = f.resolution();
        let pixels = i64::from(res.width()) * i64::from(res.height());
        let target: i64 = 1920 * 1080;
        // Prefer at-or-below target; penalise exceeding it more heavily.
        let res_penalty = if pixels <= target {
            target - pixels
        } else {
            (pixels - target) * 4
        };
        let format_penalty = match f.format() {
            FrameFormat::MJPEG => 0,
            FrameFormat::YUYV => 1,
            FrameFormat::NV12 => 2,
            _ => 3,
        };
        (format_penalty, res_penalty, -i64::from(f.frame_rate()))
    }
    formats.iter().copied().min_by_key(score)
}

/// Document cameras from the preferred vendor (USB vendor ids
/// 0x1778 and 0x33f1) are listed first and auto-selected.
pub fn is_preferred_camera(_name: &str, misc: &str) -> bool {
    let m = misc.to_ascii_lowercase();
    m.contains("vid_1778") || m.contains("vid_33f1") || m.contains("1778")
}

#[cfg(test)]
mod tests {
    use super::*;
    use nokhwa::utils::Resolution;

    #[test]
    fn picks_mjpeg_1080p() {
        let formats = vec![
            CameraFormat::new(Resolution::new(3264, 2448), FrameFormat::MJPEG, 15),
            CameraFormat::new(Resolution::new(1920, 1080), FrameFormat::MJPEG, 30),
            CameraFormat::new(Resolution::new(1920, 1080), FrameFormat::YUYV, 30),
            CameraFormat::new(Resolution::new(640, 480), FrameFormat::MJPEG, 30),
        ];
        let picked = pick_default_format(&formats).unwrap();
        assert_eq!(picked.resolution(), Resolution::new(1920, 1080));
        assert_eq!(picked.format(), FrameFormat::MJPEG);
    }

    #[test]
    fn preferred_camera_detection() {
        assert!(is_preferred_camera("Document Camera", "vid_1778&pid_d021"));
        assert!(is_preferred_camera("USB Camera", "vid_33f1&pid_0001"));
        assert!(!is_preferred_camera("FaceTime HD Camera", ""));
    }
}
