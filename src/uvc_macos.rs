//! macOS UVC camera control via IOKit.
//!
//! macOS has no public UVC control API (no IAMCameraControl equivalent),
//! and AVFoundation exposes almost no camera controls. The vendor apps
//! therefore talk UVC directly: capture through AVFoundation, control
//! through IOKit USB class requests. This module does the same.
//!
//! Transfers go through `IOUSBDeviceInterface300::DeviceRequest` on the
//! default control pipe, which does not require opening/claiming the
//! device or the VideoControl interface — important because the system
//! UVCAssistant holds that interface while AVFoundation is streaming.
//! Requests are addressed by `wIndex = (entity << 8) | interface`.
//!
//! The descriptor parser is platform-independent and unit-tested; the
//! IOKit FFI is macOS-only and, as of writing, not yet verified on a
//! real Mac (no Mac in the build environment).

use crate::controls::ControlState;
use nokhwa::utils::KnownCameraControl;

/// Entities resolved from the configuration descriptor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UvcEntities {
    pub interface_number: u8,
    pub camera_terminal: Option<u8>,
    pub processing_unit: Option<u8>,
}

/// Walk a USB configuration descriptor and locate the VideoControl
/// interface plus its Camera Input Terminal and Processing Unit IDs.
pub fn parse_config_descriptor(desc: &[u8]) -> Option<UvcEntities> {
    let mut entities = UvcEntities::default();
    let mut in_vc_interface = false;
    let mut found_vc = false;
    let mut i = 0usize;
    while i + 2 <= desc.len() {
        let len = desc[i] as usize;
        let dtype = desc[i + 1];
        if len < 2 || i + len > desc.len() {
            break;
        }
        let d = &desc[i..i + len];
        match dtype {
            // Interface descriptor: class 0x0E (Video), subclass 0x01
            // (VideoControl).
            0x04 if len >= 9 => {
                in_vc_interface = d[5] == 0x0E && d[6] == 0x01;
                if in_vc_interface {
                    entities.interface_number = d[2];
                    found_vc = true;
                }
            }
            // Class-specific VideoControl descriptors.
            0x24 if in_vc_interface && len >= 3 => {
                match d[2] {
                    // Input Terminal: bTerminalID at 3, wTerminalType
                    // at 4..6; 0x0201 = camera sensor.
                    0x02 if len >= 8 => {
                        let term_type = u16::from_le_bytes([d[4], d[5]]);
                        if term_type == 0x0201 {
                            entities.camera_terminal = Some(d[3]);
                        }
                    }
                    // Processing Unit: bUnitID at 3.
                    0x05 if len >= 4 => {
                        entities.processing_unit = Some(d[3]);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        i += len;
    }
    if found_vc {
        Some(entities)
    } else {
        None
    }
}

// UVC class-specific request codes.
const SET_CUR: u8 = 0x01;
const GET_CUR: u8 = 0x81;
const GET_MIN: u8 = 0x82;
const GET_MAX: u8 = 0x83;
const GET_RES: u8 = 0x84;
const GET_DEF: u8 = 0x87;

#[derive(Clone, Copy)]
enum Entity {
    CameraTerminal,
    ProcessingUnit,
}

#[derive(Clone, Copy)]
struct ControlSpec {
    kind: KnownCameraControl,
    name: &'static str,
    entity: Entity,
    selector: u8,
    /// Payload length in bytes.
    len: usize,
    signed: bool,
    /// Selector of the companion auto flag on the same entity, if any.
    auto_selector: Option<u8>,
}

/// Standard UVC controls (UVC 1.5 spec, Camera Terminal / Processing
/// Unit selectors). Pan/Tilt share one 8-byte selector and are left
/// out for now; Iris is rarely present on document cameras.
const SPECS: &[ControlSpec] = &[
    ControlSpec { kind: KnownCameraControl::Focus, name: "Focus", entity: Entity::CameraTerminal, selector: 0x06, len: 2, signed: false, auto_selector: Some(0x08) },
    ControlSpec { kind: KnownCameraControl::Zoom, name: "Zoom", entity: Entity::CameraTerminal, selector: 0x0B, len: 2, signed: false, auto_selector: None },
    ControlSpec { kind: KnownCameraControl::Exposure, name: "Exposure", entity: Entity::CameraTerminal, selector: 0x04, len: 4, signed: false, auto_selector: Some(0x02) },
    ControlSpec { kind: KnownCameraControl::Brightness, name: "Brightness", entity: Entity::ProcessingUnit, selector: 0x02, len: 2, signed: true, auto_selector: None },
    ControlSpec { kind: KnownCameraControl::Contrast, name: "Contrast", entity: Entity::ProcessingUnit, selector: 0x03, len: 2, signed: false, auto_selector: None },
    ControlSpec { kind: KnownCameraControl::Hue, name: "Hue", entity: Entity::ProcessingUnit, selector: 0x06, len: 2, signed: true, auto_selector: None },
    ControlSpec { kind: KnownCameraControl::Saturation, name: "Saturation", entity: Entity::ProcessingUnit, selector: 0x07, len: 2, signed: false, auto_selector: None },
    ControlSpec { kind: KnownCameraControl::Sharpness, name: "Sharpness", entity: Entity::ProcessingUnit, selector: 0x08, len: 2, signed: false, auto_selector: None },
    ControlSpec { kind: KnownCameraControl::Gamma, name: "Gamma", entity: Entity::ProcessingUnit, selector: 0x09, len: 2, signed: false, auto_selector: None },
    ControlSpec { kind: KnownCameraControl::WhiteBalance, name: "White Balance", entity: Entity::ProcessingUnit, selector: 0x0A, len: 2, signed: false, auto_selector: Some(0x0B) },
    ControlSpec { kind: KnownCameraControl::Gain, name: "Gain", entity: Entity::ProcessingUnit, selector: 0x04, len: 2, signed: false, auto_selector: None },
    ControlSpec { kind: KnownCameraControl::BacklightComp, name: "Backlight Compensation", entity: Entity::ProcessingUnit, selector: 0x01, len: 2, signed: false, auto_selector: None },
];

fn decode(bytes: &[u8], signed: bool) -> i64 {
    let mut v: i64 = 0;
    for (i, b) in bytes.iter().enumerate() {
        v |= i64::from(*b) << (8 * i);
    }
    if signed && !bytes.is_empty() {
        let bits = bytes.len() * 8;
        if v & (1 << (bits - 1)) != 0 {
            v -= 1 << bits;
        }
    }
    v
}

fn encode(value: i64, len: usize) -> Vec<u8> {
    (0..len).map(|i| (value >> (8 * i)) as u8).collect()
}

#[cfg(target_os = "macos")]
mod ffi {
    #![allow(non_snake_case)]
    use std::ffi::{c_char, c_void};

    pub type IOReturn = i32;
    pub type io_object_t = u32;
    pub type io_iterator_t = u32;
    pub type io_service_t = u32;
    pub type CFTypeRef = *const c_void;
    pub type CFDictionaryRef = *const c_void;
    pub type CFMutableDictionaryRef = *mut c_void;
    pub type CFStringRef = *const c_void;
    pub type CFUUIDRef = *const c_void;

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct CFUUIDBytes {
        pub bytes: [u8; 16],
    }

    #[repr(C)]
    pub struct IOUSBDevRequest {
        pub bmRequestType: u8,
        pub bRequest: u8,
        pub wValue: u16,
        pub wIndex: u16,
        pub wLength: u16,
        pub pData: *mut c_void,
        pub wLenDone: u32,
    }

    /// IUNKNOWN_C_GUTS prefix shared by all CFPlugIn interfaces.
    #[repr(C)]
    pub struct IUnknownVTbl {
        pub _reserved: *mut c_void,
        pub QueryInterface:
            unsafe extern "C" fn(*mut c_void, CFUUIDBytes, *mut *mut c_void) -> i32,
        pub AddRef: unsafe extern "C" fn(*mut c_void) -> u32,
        pub Release: unsafe extern "C" fn(*mut c_void) -> u32,
    }

    /// IOUSBDeviceStruct300 vtable, declared up to DeviceRequest;
    /// every preceding slot is present so offsets match IOUSBLib.h.
    #[repr(C)]
    pub struct IOUSBDeviceVTbl {
        pub iunknown: IUnknownVTbl,
        pub CreateDeviceAsyncEventSource: *mut c_void,
        pub GetDeviceAsyncEventSource: *mut c_void,
        pub CreateDeviceAsyncPort: *mut c_void,
        pub GetDeviceAsyncPort: *mut c_void,
        pub USBDeviceOpen: *mut c_void,
        pub USBDeviceClose: *mut c_void,
        pub GetDeviceClass: *mut c_void,
        pub GetDeviceSubClass: *mut c_void,
        pub GetDeviceProtocol: *mut c_void,
        pub GetDeviceVendor:
            unsafe extern "C" fn(*mut c_void, *mut u16) -> IOReturn,
        pub GetDeviceProduct:
            unsafe extern "C" fn(*mut c_void, *mut u16) -> IOReturn,
        pub GetDeviceReleaseNumber: *mut c_void,
        pub GetDeviceAddress: *mut c_void,
        pub GetDeviceBusPowerAvailable: *mut c_void,
        pub GetDeviceSpeed: *mut c_void,
        pub GetNumberOfConfigurations: *mut c_void,
        pub GetLocationID: *mut c_void,
        pub GetConfigurationDescriptorPtr:
            unsafe extern "C" fn(*mut c_void, u8, *mut *const u8) -> IOReturn,
        pub GetConfiguration: *mut c_void,
        pub SetConfiguration: *mut c_void,
        pub GetBusFrameNumber: *mut c_void,
        pub ResetDevice: *mut c_void,
        pub DeviceRequest:
            unsafe extern "C" fn(*mut c_void, *mut IOUSBDevRequest) -> IOReturn,
    }

    #[link(name = "IOKit", kind = "framework")]
    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        pub fn IOServiceMatching(name: *const c_char) -> CFMutableDictionaryRef;
        pub fn IOServiceGetMatchingServices(
            main_port: u32,
            matching: CFDictionaryRef,
            existing: *mut io_iterator_t,
        ) -> IOReturn;
        pub fn IOIteratorNext(iterator: io_iterator_t) -> io_object_t;
        pub fn IOObjectRelease(object: io_object_t) -> IOReturn;
        pub fn IOCreatePlugInInterfaceForService(
            service: io_service_t,
            plugin_type: CFUUIDRef,
            interface_type: CFUUIDRef,
            the_interface: *mut *mut *mut IUnknownVTbl,
            the_score: *mut i32,
        ) -> IOReturn;
        pub fn CFUUIDGetConstantUUIDWithBytes(
            alloc: CFTypeRef,
            b0: u8, b1: u8, b2: u8, b3: u8, b4: u8, b5: u8, b6: u8, b7: u8,
            b8: u8, b9: u8, b10: u8, b11: u8, b12: u8, b13: u8, b14: u8, b15: u8,
        ) -> CFUUIDRef;
        pub fn CFUUIDGetUUIDBytes(uuid: CFUUIDRef) -> CFUUIDBytes;
        pub fn CFRelease(cf: CFTypeRef);
    }

    pub fn uuid(bytes: [u8; 16]) -> CFUUIDRef {
        unsafe {
            CFUUIDGetConstantUUIDWithBytes(
                std::ptr::null(),
                bytes[0], bytes[1], bytes[2], bytes[3],
                bytes[4], bytes[5], bytes[6], bytes[7],
                bytes[8], bytes[9], bytes[10], bytes[11],
                bytes[12], bytes[13], bytes[14], bytes[15],
            )
        }
    }

    // UUIDs from IOUSBLib.h / IOCFPlugIn.h.
    pub const K_IOCF_PLUGIN_INTERFACE_ID: [u8; 16] = [
        0xC2, 0x44, 0xE8, 0x58, 0x10, 0x9C, 0x11, 0xD4,
        0x91, 0xD4, 0x00, 0x50, 0xE4, 0xC6, 0x42, 0x6F,
    ];
    pub const K_IOUSB_DEVICE_USER_CLIENT_TYPE_ID: [u8; 16] = [
        0x9D, 0xC7, 0xB7, 0x80, 0x9E, 0xC0, 0x11, 0xD4,
        0xA5, 0x4F, 0x00, 0x0A, 0x27, 0x05, 0x28, 0x61,
    ];
    pub const K_IOUSB_DEVICE_INTERFACE_ID_300: [u8; 16] = [
        0x39, 0x61, 0x04, 0xF7, 0x94, 0x3D, 0x48, 0x93,
        0x90, 0xF1, 0x69, 0xBD, 0x6C, 0xF5, 0xC2, 0xEB,
    ];
}

#[cfg(target_os = "macos")]
pub struct UvcMacosControls {
    /// IOUSBDeviceInterface300** (COM-style double pointer).
    dev: *mut *mut ffi::IOUSBDeviceVTbl,
    entities: UvcEntities,
    pub vendor_id: u16,
    pub product_id: u16,
}

// The capture thread owns the session; Apple documents device-interface
// calls as thread-safe, and we never share the pointer elsewhere.
#[cfg(target_os = "macos")]
unsafe impl Send for UvcMacosControls {}

#[cfg(target_os = "macos")]
impl Drop for UvcMacosControls {
    fn drop(&mut self) {
        unsafe {
            if !self.dev.is_null() {
                let vtbl = &**self.dev;
                (vtbl.iunknown.Release)(self.dev.cast());
            }
        }
    }
}

#[cfg(target_os = "macos")]
impl UvcMacosControls {
    /// Find a UVC camera (preferred document-camera vendors first) and
    /// resolve its VideoControl entities. Does not open/claim the
    /// device; DeviceRequest works without it.
    pub fn open() -> Result<Self, String> {
        use ffi::*;
        use std::ffi::CString;
        use std::ptr;

        unsafe {
            let class = CString::new("IOUSBDevice").unwrap();
            let matching = IOServiceMatching(class.as_ptr());
            if matching.is_null() {
                return Err("IOServiceMatching(IOUSBDevice) failed".into());
            }
            let mut iter: io_iterator_t = 0;
            // kIOMainPortDefault = 0. IOServiceGetMatchingServices
            // consumes the matching dictionary.
            let kr = IOServiceGetMatchingServices(0, matching, &mut iter);
            if kr != 0 {
                return Err(format!("IOServiceGetMatchingServices: IOReturn {kr:#x}"));
            }

            let mut candidates: Vec<UvcMacosControls> = Vec::new();
            loop {
                let service = IOIteratorNext(iter);
                if service == 0 {
                    break;
                }
                match Self::from_service(service) {
                    Ok(c) => candidates.push(c),
                    Err(_) => {}
                }
                IOObjectRelease(service);
            }
            IOObjectRelease(iter);

            if candidates.is_empty() {
                return Err("no UVC camera found via IOKit".into());
            }
            candidates.sort_by_key(|c| {
                !matches!(c.vendor_id, 0x1778 | 0x33F1)
            });
            Ok(candidates.into_iter().next().unwrap())
        }
    }

    unsafe fn from_service(service: ffi::io_service_t) -> Result<Self, String> {
        use ffi::*;
        use std::ptr;

        let mut plugin: *mut *mut IUnknownVTbl = ptr::null_mut();
        let mut score: i32 = 0;
        let kr = IOCreatePlugInInterfaceForService(
            service,
            uuid(K_IOUSB_DEVICE_USER_CLIENT_TYPE_ID),
            uuid(K_IOCF_PLUGIN_INTERFACE_ID),
            &mut plugin,
            &mut score,
        );
        if kr != 0 || plugin.is_null() {
            return Err(format!("IOCreatePlugInInterfaceForService: {kr:#x}"));
        }
        let mut dev: *mut *mut IOUSBDeviceVTbl = ptr::null_mut();
        let hr = ((**plugin).QueryInterface)(
            plugin.cast(),
            CFUUIDGetUUIDBytes(uuid(K_IOUSB_DEVICE_INTERFACE_ID_300)),
            &mut dev as *mut _ as *mut *mut std::ffi::c_void,
        );
        ((**plugin).Release)(plugin.cast());
        if hr != 0 || dev.is_null() {
            return Err(format!("QueryInterface(IOUSBDeviceInterface300): {hr:#x}"));
        }
        let vtbl = &**dev;
        let (mut vid, mut pid) = (0u16, 0u16);
        (vtbl.GetDeviceVendor)(dev.cast(), &mut vid);
        (vtbl.GetDeviceProduct)(dev.cast(), &mut pid);

        // Configuration descriptor 0 carries the VideoControl layout.
        let mut desc_ptr: *const u8 = ptr::null();
        let kr = (vtbl.GetConfigurationDescriptorPtr)(dev.cast(), 0, &mut desc_ptr);
        if kr != 0 || desc_ptr.is_null() {
            (vtbl.iunknown.Release)(dev.cast());
            return Err(format!("GetConfigurationDescriptorPtr: {kr:#x}"));
        }
        let total = u16::from_le_bytes([*desc_ptr.add(2), *desc_ptr.add(3)]) as usize;
        let desc = std::slice::from_raw_parts(desc_ptr, total.min(8192));
        match parse_config_descriptor(desc) {
            Some(entities) => Ok(Self {
                dev,
                entities,
                vendor_id: vid,
                product_id: pid,
            }),
            None => {
                (vtbl.iunknown.Release)(dev.cast());
                Err(format!("{vid:04x}:{pid:04x} has no VideoControl interface"))
            }
        }
    }

    fn entity_id(&self, entity: Entity) -> Option<u8> {
        match entity {
            Entity::CameraTerminal => self.entities.camera_terminal,
            Entity::ProcessingUnit => self.entities.processing_unit,
        }
    }

    fn request(
        &self,
        request: u8,
        entity: u8,
        selector: u8,
        data: &mut [u8],
    ) -> Result<usize, String> {
        let write = request == SET_CUR;
        let mut req = ffi::IOUSBDevRequest {
            bmRequestType: if write { 0x21 } else { 0xA1 },
            bRequest: request,
            wValue: u16::from(selector) << 8,
            wIndex: (u16::from(entity) << 8) | u16::from(self.entities.interface_number),
            wLength: data.len() as u16,
            pData: data.as_mut_ptr().cast(),
            wLenDone: 0,
        };
        let kr = unsafe {
            let vtbl = &**self.dev;
            (vtbl.DeviceRequest)(self.dev.cast(), &mut req)
        };
        if kr != 0 {
            return Err(format!(
                "UVC request {request:#04x} entity {entity} selector {selector:#04x}: IOReturn {kr:#x}"
            ));
        }
        Ok(req.wLenDone as usize)
    }

    fn get(&self, spec: &ControlSpec, request: u8) -> Result<i64, String> {
        let entity = self
            .entity_id(spec.entity)
            .ok_or_else(|| format!("{}: entity not present", spec.name))?;
        let mut buf = vec![0u8; spec.len];
        let done = self.request(request, entity, spec.selector, &mut buf)?;
        if done == 0 {
            return Err(format!("{}: empty response", spec.name));
        }
        Ok(decode(&buf[..done.min(spec.len)], spec.signed))
    }

    fn get_auto(&self, spec: &ControlSpec) -> Option<bool> {
        let selector = spec.auto_selector?;
        let entity = self.entity_id(spec.entity)?;
        let mut buf = [0u8; 1];
        self.request(GET_CUR, entity, selector, &mut buf).ok()?;
        // AE mode is a bitmask (bit 1 = auto exposure); focus/WB auto
        // are plain booleans. Any nonzero bit means automatic here.
        Some(buf[0] != 0)
    }

    fn read_spec(&self, spec: &ControlSpec) -> Option<ControlState> {
        let value = self.get(spec, GET_CUR).ok()?;
        let min = self.get(spec, GET_MIN).unwrap_or(0);
        let max = self.get(spec, GET_MAX).unwrap_or(255);
        if max <= min {
            return None;
        }
        Some(ControlState {
            kind: spec.kind,
            name: spec.name.to_string(),
            min,
            max,
            step: self.get(spec, GET_RES).unwrap_or(1).max(1),
            value,
            default: self.get(spec, GET_DEF).unwrap_or(value),
            auto: self.get_auto(spec),
            range_is_approx: false,
        })
    }

    pub fn read_all(&self) -> Vec<ControlState> {
        SPECS.iter().filter_map(|s| self.read_spec(s)).collect()
    }

    pub fn set(
        &self,
        kind: KnownCameraControl,
        value: i64,
        auto: Option<bool>,
    ) -> Result<ControlState, String> {
        let spec = SPECS
            .iter()
            .find(|s| s.kind == kind)
            .ok_or_else(|| format!("{kind}: no UVC selector mapping"))?;
        let entity = self
            .entity_id(spec.entity)
            .ok_or_else(|| format!("{}: entity not present", spec.name))?;

        if let Some(auto) = auto {
            if let Some(selector) = spec.auto_selector {
                // AE mode: 0x02 = auto, 0x01 = manual (bitmask).
                // Focus/WB auto: 1/0.
                let byte = if spec.selector == 0x04 {
                    if auto { 0x02 } else { 0x01 }
                } else {
                    u8::from(auto)
                };
                let mut buf = [byte];
                self.request(SET_CUR, entity, selector, &mut buf)?;
                if auto {
                    return self
                        .read_spec(spec)
                        .ok_or_else(|| format!("{}: read back failed", spec.name));
                }
            } else if auto {
                return Err(format!("{}: no auto mode on this device", spec.name));
            }
        }
        let state = self
            .read_spec(spec)
            .ok_or_else(|| format!("{}: not readable", spec.name))?;
        let clamped = value.clamp(state.min, state.max);
        let mut buf = encode(clamped, spec.len);
        self.request(SET_CUR, entity, spec.selector, &mut buf)?;
        self.read_spec(spec)
            .ok_or_else(|| format!("{}: read back failed", spec.name))
    }
}

#[cfg(not(target_os = "macos"))]
pub struct UvcMacosControls;

#[cfg(not(target_os = "macos"))]
impl UvcMacosControls {
    pub fn open() -> Result<Self, String> {
        Err("IOKit UVC control is macOS-only".into())
    }
    pub fn read_all(&self) -> Vec<ControlState> {
        Vec::new()
    }
    pub fn set(
        &self,
        _kind: KnownCameraControl,
        _value: i64,
        _auto: Option<bool>,
    ) -> Result<ControlState, String> {
        Err("IOKit UVC control is macOS-only".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Minimal config descriptor: VC interface 0 with camera terminal
    /// id 1 and processing unit id 2, then a VS interface.
    fn sample_descriptor() -> Vec<u8> {
        let mut d = Vec::new();
        // Configuration header (9 bytes).
        d.extend_from_slice(&[9, 0x02, 0, 0, 2, 1, 0, 0x80, 0x32]);
        // Interface 0: Video / VideoControl.
        d.extend_from_slice(&[9, 0x04, 0, 0, 1, 0x0E, 0x01, 0, 0]);
        // VC header.
        d.extend_from_slice(&[13, 0x24, 0x01, 0x00, 0x01, 0, 0, 0, 0, 0, 0, 1, 1]);
        // Input Terminal id=1, type 0x0201 (camera).
        d.extend_from_slice(&[18, 0x24, 0x02, 1, 0x01, 0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        // Processing Unit id=2.
        d.extend_from_slice(&[13, 0x24, 0x05, 2, 1, 0, 0, 0, 0, 0, 0, 0, 0]);
        // Interface 1: Video / VideoStreaming.
        d.extend_from_slice(&[9, 0x04, 1, 0, 0, 0x0E, 0x02, 0, 0]);
        let total = d.len() as u16;
        d[2..4].copy_from_slice(&total.to_le_bytes());
        d
    }

    #[test]
    fn parses_vc_entities() {
        let e = parse_config_descriptor(&sample_descriptor()).unwrap();
        assert_eq!(e.interface_number, 0);
        assert_eq!(e.camera_terminal, Some(1));
        assert_eq!(e.processing_unit, Some(2));
    }

    #[test]
    fn rejects_non_video_descriptor() {
        assert_eq!(parse_config_descriptor(&[9, 0x02, 9, 0, 0, 1, 0, 0x80, 0x32]), None);
        assert_eq!(parse_config_descriptor(&[]), None);
    }

    #[test]
    fn encode_decode_round_trip() {
        assert_eq!(decode(&encode(255, 2), false), 255);
        assert_eq!(decode(&encode(-64, 2), true), -64);
        assert_eq!(decode(&[0x40, 0x9C, 0x00, 0x00], false), 40000);
    }
}
