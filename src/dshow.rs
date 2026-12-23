//! Windows DirectShow camera-control layer.
//!
//! The original app drives focus, zoom,
//! exposure, white balance and the VideoProcAmp adjustments through
//! `IAMCameraControl` / `IAMVideoProcAmp` obtained from the capture
//! filter, *including* the Auto/Manual flag. nokhwa's Media Foundation
//! backend can read those properties but its setter preserves the current
//! flag, so it cannot switch autofocus on/off. This module talks to the
//! same DirectShow interfaces directly so AF/AE/AWB toggling and manual
//! focus behave like the original.
//!
//! The capture filter is matched to the nokhwa camera by enumeration
//! index (Media Foundation and DirectShow enumerate the same video-input
//! category; order matches on typical systems). If DirectShow is
//! unavailable the caller falls back to nokhwa's setter.

#![cfg(windows)]

use crate::controls::ControlState;
use nokhwa::utils::KnownCameraControl;
use windows::core::{Interface, GUID};
use windows::Win32::Media::DirectShow::{
    CameraControl_Exposure, CameraControl_Flags_Auto, CameraControl_Flags_Manual,
    CameraControl_Focus, CameraControl_Iris, CameraControl_Pan,
    CameraControl_Tilt, CameraControl_Zoom, IBaseFilter, ICreateDevEnum, IAMCameraControl,
    IAMVideoProcAmp, VideoProcAmp_BacklightCompensation, VideoProcAmp_Brightness,
    VideoProcAmp_Contrast, VideoProcAmp_Flags_Auto, VideoProcAmp_Flags_Manual, VideoProcAmp_Gain,
    VideoProcAmp_Gamma, VideoProcAmp_Hue, VideoProcAmp_Saturation, VideoProcAmp_Sharpness,
    VideoProcAmp_WhiteBalance,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};

// CLSID_SystemDeviceEnum / CLSID_VideoInputDeviceCategory are not exported
// by the windows crate bindings, so spell the well-known GUIDs out.
const CLSID_SYSTEM_DEVICE_ENUM: GUID = GUID::from_u128(0x62be5d10_60eb_11d0_bd3b_00a0c911ce86);
const CLSID_VIDEO_INPUT_DEVICE_CATEGORY: GUID =
    GUID::from_u128(0x860bb310_5d01_11d0_bd3b_00a0c911ce86);

enum Target {
    CameraControl(i32),
    VideoProcAmp(i32),
}

fn target(kind: KnownCameraControl) -> Option<Target> {
    use KnownCameraControl::*;
    Some(match kind {
        Pan => Target::CameraControl(CameraControl_Pan.0),
        Tilt => Target::CameraControl(CameraControl_Tilt.0),
        Zoom => Target::CameraControl(CameraControl_Zoom.0),
        Exposure => Target::CameraControl(CameraControl_Exposure.0),
        Iris => Target::CameraControl(CameraControl_Iris.0),
        Focus => Target::CameraControl(CameraControl_Focus.0),
        Brightness => Target::VideoProcAmp(VideoProcAmp_Brightness.0),
        Contrast => Target::VideoProcAmp(VideoProcAmp_Contrast.0),
        Hue => Target::VideoProcAmp(VideoProcAmp_Hue.0),
        Saturation => Target::VideoProcAmp(VideoProcAmp_Saturation.0),
        Sharpness => Target::VideoProcAmp(VideoProcAmp_Sharpness.0),
        Gamma => Target::VideoProcAmp(VideoProcAmp_Gamma.0),
        WhiteBalance => Target::VideoProcAmp(VideoProcAmp_WhiteBalance.0),
        BacklightComp => Target::VideoProcAmp(VideoProcAmp_BacklightCompensation.0),
        Gain => Target::VideoProcAmp(VideoProcAmp_Gain.0),
        _ => return None,
    })
}

pub struct DShowControls {
    cam: Option<IAMCameraControl>,
    amp: Option<IAMVideoProcAmp>,
}

// The COM interfaces are created and used only on the capture thread;
// they never cross threads, but the struct must be movable into it.
unsafe impl Send for DShowControls {}

impl DShowControls {
    /// Open the DirectShow capture filter at `index` in the video-input
    /// device category.
    pub fn open(index: u32) -> Result<Self, String> {
        unsafe {
            // Apartment may already be initialised by Media Foundation;
            // RPC_E_CHANGED_MODE is fine, we just need COM usable here.
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let dev_enum: ICreateDevEnum =
                CoCreateInstance(&CLSID_SYSTEM_DEVICE_ENUM, None, CLSCTX_INPROC_SERVER)
                    .map_err(|e| format!("CoCreateInstance(SystemDeviceEnum): {e}"))?;
            let mut enum_moniker = None;
            dev_enum
                .CreateClassEnumerator(
                    &CLSID_VIDEO_INPUT_DEVICE_CATEGORY,
                    &mut enum_moniker,
                    0,
                )
                .map_err(|e| format!("CreateClassEnumerator: {e}"))?;
            let enum_moniker = enum_moniker.ok_or("no video input devices (DirectShow)")?;

            let mut chosen = None;
            let mut last = None;
            let mut i = 0u32;
            loop {
                let mut monikers: [Option<windows::Win32::System::Com::IMoniker>; 1] = [None];
                let hr = enum_moniker.Next(&mut monikers, None);
                if hr.is_err() || monikers[0].is_none() {
                    break;
                }
                let moniker = monikers[0].take().unwrap();
                if i == index {
                    chosen = Some(moniker);
                    break;
                }
                last = Some(moniker);
                i += 1;
            }
            // If the index is past the end (enumeration order/count differs
            // from Media Foundation), fall back to the last device rather
            // than failing outright.
            let moniker = chosen.or(last).ok_or("no DirectShow moniker")?;
            let filter: IBaseFilter = moniker
                .BindToObject(None, None)
                .map_err(|e| format!("BindToObject(IBaseFilter): {e}"))?;
            Ok(Self {
                cam: filter.cast::<IAMCameraControl>().ok(),
                amp: filter.cast::<IAMVideoProcAmp>().ok(),
            })
        }
    }

    fn read(&self, kind: KnownCameraControl) -> Option<ControlState> {
        let (min, max, step, default, caps, value, flags) = unsafe {
            let (mut min, mut max, mut step, mut default, mut caps) = (0, 0, 0, 0, 0);
            let (mut value, mut flags) = (0, 0);
            match target(kind)? {
                Target::CameraControl(prop) => {
                    let cam = self.cam.as_ref()?;
                    cam.GetRange(prop, &mut min, &mut max, &mut step, &mut default, &mut caps)
                        .ok()?;
                    cam.Get(prop, &mut value, &mut flags).ok()?;
                }
                Target::VideoProcAmp(prop) => {
                    let amp = self.amp.as_ref()?;
                    amp.GetRange(prop, &mut min, &mut max, &mut step, &mut default, &mut caps)
                        .ok()?;
                    amp.Get(prop, &mut value, &mut flags).ok()?;
                }
            }
            (min, max, step, default, caps, value, flags)
        };
        if max <= min {
            return None;
        }
        let auto = if caps & CameraControl_Flags_Auto.0 != 0 {
            Some(flags & CameraControl_Flags_Auto.0 != 0)
        } else {
            None
        };
        Some(ControlState {
            kind,
            name: format!("{kind}"),
            min: i64::from(min),
            max: i64::from(max),
            step: i64::from(step).max(1),
            value: i64::from(value),
            default: i64::from(default),
            auto,
            range_is_approx: false,
        })
    }

    pub fn read_all(&self) -> Vec<ControlState> {
        [
            KnownCameraControl::Focus,
            KnownCameraControl::Zoom,
            KnownCameraControl::Exposure,
            KnownCameraControl::WhiteBalance,
            KnownCameraControl::Brightness,
            KnownCameraControl::Contrast,
            KnownCameraControl::Hue,
            KnownCameraControl::Saturation,
            KnownCameraControl::Sharpness,
            KnownCameraControl::Gamma,
            KnownCameraControl::Gain,
            KnownCameraControl::BacklightComp,
            KnownCameraControl::Pan,
            KnownCameraControl::Tilt,
            KnownCameraControl::Iris,
        ]
        .into_iter()
        .filter_map(|k| self.read(k))
        .collect()
    }

    /// Set a control. `auto = Some(true)` enables automatic mode (the
    /// value is ignored by the driver), `Some(false)` forces manual.
    pub fn set(
        &self,
        kind: KnownCameraControl,
        value: i64,
        auto: Option<bool>,
    ) -> Result<ControlState, String> {
        let current = self
            .read(kind)
            .ok_or_else(|| format!("{kind} not supported by DirectShow filter"))?;
        let want_auto = auto.unwrap_or(current.auto.unwrap_or(false));
        let value = current.clamp_value(value) as i32;
        unsafe {
            match target(kind).ok_or("unmapped control")? {
                Target::CameraControl(prop) => {
                    let cam = self.cam.as_ref().ok_or("no IAMCameraControl")?;
                    let flags = if want_auto {
                        CameraControl_Flags_Auto.0
                    } else {
                        CameraControl_Flags_Manual.0
                    };
                    cam.Set(prop, value, flags)
                        .map_err(|e| format!("IAMCameraControl::Set({kind}): {e}"))?;
                }
                Target::VideoProcAmp(prop) => {
                    let amp = self.amp.as_ref().ok_or("no IAMVideoProcAmp")?;
                    let flags = if want_auto {
                        VideoProcAmp_Flags_Auto.0
                    } else {
                        VideoProcAmp_Flags_Manual.0
                    };
                    amp.Set(prop, value, flags)
                        .map_err(|e| format!("IAMVideoProcAmp::Set({kind}): {e}"))?;
                }
            }
        }
        self.read(kind)
            .ok_or_else(|| format!("{kind} read-back failed"))
    }
}
