//! The app sends audio to VB-CABLE's *render* pin. Applications on the
//! controlled machine record from its *capture* pin. Never substitute the
//! system speakers or select a device by a user-editable display label.
use super::names::matches_pin;
use std::{ffi::c_void, io};
use windows::Win32::{
    Devices::FunctionDiscovery::{PKEY_Device_DeviceDesc, PKEY_DeviceInterface_FriendlyName},
    Foundation::{ERROR_NOT_FOUND, PROPERTYKEY},
    Media::Audio::*,
    System::Com::{
        CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree, STGM_READ,
        StructuredStorage::{PROPVARIANT, PropVariantToString},
    },
    UI::Shell::PropertiesSystem::IPropertyStore,
};
use windows::core::{GUID, HRESULT, HSTRING, IUnknown, IUnknown_Vtbl, Interface, PCWSTR};

pub(super) fn property(store: &IPropertyStore, key: &PROPERTYKEY) -> Option<String> {
    let mut text = [0u16; 512];
    unsafe {
        let value = store.GetValue(key).ok()?;
        PropVariantToString(&value, &mut text).ok()?;
    }
    let n = text.iter().position(|&v| v == 0)?;
    String::from_utf16(&text[..n]).ok()
}

pub(super) fn standard_adapter(name: &str) -> bool {
    // Windows may number a reinstalled adapter, e.g. "2- VB-Audio Virtual Cable".
    let base = name.trim();
    let unnumbered = match base.split_once('-') {
        Some((n, rest)) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => rest.trim(),
        _ => base,
    };
    unnumbered.eq_ignore_ascii_case("VB-Audio Virtual Cable")
}

pub(super) fn is_cable(device: &IMMDevice) -> io::Result<bool> {
    let store = unsafe { device.OpenPropertyStore(STGM_READ) }.map_err(io::Error::other)?;
    let name = property(&store, &PKEY_DeviceInterface_FriendlyName)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| io::Error::other("无法确认默认音频设备，请检查 Windows 声音设置"))?;
    Ok(standard_adapter(&name))
}

pub(super) fn device_id(device: &IMMDevice) -> io::Result<String> {
    unsafe {
        let id = device.GetId().map_err(io::Error::other)?;
        let result = id.to_string().map_err(io::Error::other);
        CoTaskMemFree(Some(id.0.cast()));
        result
    }
}

fn candidate(
    devices: &IMMDeviceEnumerator,
    flow: EDataFlow,
    mask: DEVICE_STATE,
) -> io::Result<Option<(String, IMMDevice)>> {
    let list = unsafe { devices.EnumAudioEndpoints(flow, mask) }.map_err(io::Error::other)?;
    let mut selected = None;
    for i in 0..unsafe { list.GetCount() }.map_err(io::Error::other)? {
        let Ok(device) = (unsafe { list.Item(i) }) else {
            continue;
        };
        let Ok(store) = (unsafe { device.OpenPropertyStore(STGM_READ) }) else {
            continue;
        };
        let (Some(adapter), Some(pin)) = (
            property(&store, &PKEY_DeviceInterface_FriendlyName),
            property(&store, &PKEY_Device_DeviceDesc),
        ) else {
            continue;
        };
        if matches_pin(&adapter, &pin, flow) && selected.replace((adapter, device)).is_some() {
            return Err(io::Error::other(
                "检测到多组虚拟音频设备，无法确定要使用的设备",
            ));
        }
    }
    Ok(selected)
}

fn find_pair<T>(
    lookup: impl Fn(EDataFlow) -> io::Result<Option<(String, T)>>,
) -> io::Result<Option<(T, T)>> {
    let (Some((render, input)), Some((capture, output))) = (lookup(eRender)?, lookup(eCapture)?)
    else {
        return Ok(None);
    };
    // Keep the adapter number. One active endpoint in each direction can
    // still belong to two different, partially disabled cable installations.
    if render != capture {
        return Err(io::Error::other("虚拟音频输入和输出不属于同一设备"));
    }
    Ok(Some((input, output)))
}

// Sound Control Panel can disable a pin separately from the PnP adapter.
// Its IPolicyConfig interface isn't in the Windows SDK. Request this exact
// IID only, and fail if unavailable. Never edit the MMDevices registry.
#[repr(transparent)]
#[derive(Clone)]
pub(super) struct PolicyConfig(IUnknown);

#[repr(C)]
pub(super) struct PolicyVtable {
    _base: IUnknown_Vtbl,
    // GetMixFormat through GetPropertyValue, in the Windows 10+ layout.
    _unused: [*const c_void; 9],
    set_property_value: unsafe extern "system" fn(
        *mut c_void,
        PCWSTR,
        i32,
        *const PROPERTYKEY,
        *const PROPVARIANT,
    ) -> HRESULT,
    set_default_endpoint: unsafe extern "system" fn(*mut c_void, PCWSTR, ERole) -> HRESULT,
    set_endpoint_visibility: unsafe extern "system" fn(*mut c_void, PCWSTR, i32) -> HRESULT,
}

// SAFETY: transparent IUnknown wrapper and the Windows IPolicyConfig layout
// for this IID. The COM reference count is managed by IUnknown.
unsafe impl Interface for PolicyConfig {
    type Vtable = PolicyVtable;
    const IID: GUID = GUID::from_u128(0xf8679f50_850a_41cf_9c72_430f290290c8);
}

impl PolicyConfig {
    pub(super) fn new() -> io::Result<Self> {
        const CLIENT: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);
        unsafe { CoCreateInstance(&CLIENT, None, CLSCTX_INPROC_SERVER) }.map_err(io::Error::other)
    }

    pub(super) fn set_property(
        &self,
        id: &str,
        key: &PROPERTYKEY,
        value: &PROPVARIANT,
    ) -> io::Result<()> {
        let id = HSTRING::from(id);
        unsafe {
            (self.vtable().set_property_value)(self.as_raw(), PCWSTR(id.as_ptr()), 0, key, value)
        }
        .ok()
        .map_err(io::Error::other)
    }

    pub(super) fn set_default(&self, id: &str, role: ERole) -> io::Result<()> {
        let id = HSTRING::from(id);
        unsafe { (self.vtable().set_default_endpoint)(self.as_raw(), PCWSTR(id.as_ptr()), role) }
            .ok()
            .map_err(io::Error::other)
    }
}

fn enable_pin(device: &IMMDevice) -> io::Result<()> {
    let policy = PolicyConfig::new()?;
    let id = HSTRING::from(device_id(device)?);
    unsafe { (policy.vtable().set_endpoint_visibility)(policy.as_raw(), PCWSTR(id.as_ptr()), 1) }
        .ok()
        .map_err(io::Error::other)
}

fn ensure_pair<T>(
    pair: Option<(T, T)>,
    state: impl Fn(&T) -> io::Result<DEVICE_STATE>,
    mut enable: impl FnMut(&T) -> io::Result<()>,
) -> io::Result<bool> {
    let Some((input, output)) = pair else {
        return Ok(false);
    };
    let states = [state(&input)?, state(&output)?];
    if states == [DEVICE_STATE_ACTIVE; 2] {
        return Ok(true);
    }
    if states
        .iter()
        .any(|&s| s != DEVICE_STATE_ACTIVE && s != DEVICE_STATE_DISABLED)
    {
        return Ok(false);
    }
    for (pin, s) in [&input, &output].into_iter().zip(states) {
        if s == DEVICE_STATE_DISABLED {
            enable(pin)?;
        }
    }
    // The policy call may complete before Windows announces an active pin.
    Ok(state(&input)? == DEVICE_STATE_ACTIVE && state(&output)? == DEVICE_STATE_ACTIVE)
}

/// Installer only, after consent. Enable just the standard virtual stereo pair
/// without opening any streams. False means Windows hasn't exposed both pins yet.
pub fn ensure_cable_endpoints() -> io::Result<bool> {
    let _com = super::Apartment::init()?;
    let devices: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_INPROC_SERVER) }
            .map_err(io::Error::other)?;
    // Resolve both directions unambiguously before changing either endpoint.
    let mask = DEVICE_STATE(DEVICE_STATE_ACTIVE.0 | DEVICE_STATE_DISABLED.0);
    ensure_pair(
        find_pair(|flow| candidate(&devices, flow, mask))?,
        |pin| unsafe { pin.GetState() }.map_err(io::Error::other),
        enable_pin,
    )
}

pub(super) fn microphone(devices: &IMMDeviceEnumerator) -> io::Result<IMMDevice> {
    let source =
        unsafe { devices.GetDefaultAudioEndpoint(eCapture, eConsole) }.map_err(io::Error::other)?;
    if is_cable(&source)? {
        return Err(io::Error::other("请将主控端默认录音设备改为本机麦克风"));
    }
    Ok(source)
}

fn check_routes(
    states: [DEVICE_STATE; 2],
    uses_cable: impl Fn(ERole) -> io::Result<bool>,
) -> io::Result<()> {
    if states != [DEVICE_STATE_ACTIVE; 2] {
        return Err(io::Error::other("被控端虚拟设备已不可用，已停止麦克风转发"));
    }
    for role in [eConsole, eMultimedia, eCommunications] {
        if uses_cable(role)? {
            return Err(io::Error::other(
                "请将被控端默认播放设备和默认通信播放设备改为扬声器或耳机，避免回声",
            ));
        }
    }
    Ok(())
}

pub(super) struct Monitor {
    devices: IMMDeviceEnumerator,
    input: IMMDevice,
    output: IMMDevice,
}

impl Monitor {
    pub(super) fn open(devices: IMMDeviceEnumerator) -> io::Result<(IMMDevice, Self)> {
        let (input, output) = find_pair(|flow| candidate(&devices, flow, DEVICE_STATE_ACTIVE))?
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    "被控端缺少 Mixr 虚拟设备，或其播放或录音端点已禁用",
                )
            })?;
        let monitor = Self {
            devices,
            input,
            output,
        };
        monitor.check()?;
        Ok((monitor.input.clone(), monitor))
    }

    pub(super) fn target(&self) -> io::Result<String> {
        device_id(&self.output)
    }

    pub(super) fn check(&self) -> io::Result<()> {
        // During silence there may be no WASAPI writes to report render loss.
        let state = |pin: &IMMDevice| unsafe { pin.GetState() }.map_err(io::Error::other);
        check_routes([state(&self.input)?, state(&self.output)?], |role| {
            match unsafe { self.devices.GetDefaultAudioEndpoint(eRender, role) } {
                Ok(device) => is_cable(&device),
                Err(e) if e.code() == ERROR_NOT_FOUND.to_hresult() => Ok(false),
                Err(e) => Err(io::Error::other(e)),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn setup_enables_only_disabled_pins_and_rechecks_both() -> io::Result<()> {
        for initial in [
            [DEVICE_STATE_ACTIVE; 2],
            [DEVICE_STATE_DISABLED; 2],
            [DEVICE_STATE_ACTIVE, DEVICE_STATE_DISABLED],
            [DEVICE_STATE_DISABLED, DEVICE_STATE_ACTIVE],
        ] {
            let pins = initial.map(Cell::new);
            let mut changed = [false; 2];
            let mut check = || {
                ensure_pair(
                    Some((0usize, 1usize)),
                    |&i| Ok(pins[i].get()),
                    |&i| {
                        assert!(!changed[i]);
                        changed[i] = true;
                        pins[i].set(DEVICE_STATE_ACTIVE);
                        Ok(())
                    },
                )
            };
            assert!(check()?);
            assert!(check()?);
            assert_eq!(changed, initial.map(|s| s == DEVICE_STATE_DISABLED));
        }
        Ok(())
    }

    #[test]
    fn setup_waits_for_a_complete_pair_and_propagates_policy_failure() -> io::Result<()> {
        let disabled = Some(DEVICE_STATE_DISABLED);
        let active = Some(DEVICE_STATE_ACTIVE);
        for missing in [
            None,
            Some(DEVICE_STATE_UNPLUGGED),
            Some(DEVICE_STATE_NOTPRESENT),
        ] {
            for (input, output) in [(missing, disabled), (disabled, missing)] {
                assert!(!ensure_pair(
                    input.zip(output),
                    |&s| Ok(s),
                    |_| panic!("incomplete pair")
                )?);
            }
        }
        // A nominally successful policy call alone is not proof of readiness.
        assert!(!ensure_pair(disabled.zip(active), |&s| Ok(s), |_| Ok(()))?);
        let denied = ensure_pair(
            active.zip(disabled),
            |&s| Ok(s),
            |_| Err(io::ErrorKind::PermissionDenied.into()),
        );
        assert_eq!(denied.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        Ok(())
    }

    #[test]
    fn both_pins_must_belong_to_the_same_numbered_adapter() {
        let cable = "VB-Audio Virtual Cable";
        let numbered = "2- VB-Audio Virtual Cable";
        let pair = |name: &str| {
            find_pair(|flow| {
                Ok(Some(if flow == eRender {
                    (numbered.into(), 0)
                } else {
                    (name.into(), 1)
                }))
            })
        };
        assert_eq!(pair(numbered).unwrap(), Some((0, 1)));
        assert!(pair(cable).is_err());
        assert!(
            find_pair(|flow| Ok((flow == eRender).then(|| (cable.into(), 0))))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn either_disabled_pin_or_any_cable_default_stops_forwarding() {
        let active = [DEVICE_STATE_ACTIVE; 2];
        assert!(check_routes(active, |_| Ok(false)).is_ok());
        for role in [eConsole, eMultimedia, eCommunications] {
            assert!(check_routes(active, |r| Ok(r == role)).is_err());
        }
        for i in 0..2 {
            let mut states = active;
            states[i] = DEVICE_STATE_DISABLED;
            assert!(check_routes(states, |_| Ok(false)).is_err());
        }
    }

    #[test]
    fn only_the_standard_stereo_cable_is_a_microphone_destination() {
        let cable = "VB-Audio Virtual Cable";
        assert!(matches_pin(cable, "CABLE Input", eRender));
        assert!(matches_pin(cable, "CABLE Output", eCapture));
        assert!(matches_pin(
            "2- VB-Audio Virtual Cable",
            "Cable input",
            eRender
        ));
        for (name, pin, flow) in [
            ("USB Speakers", "CABLE Input", eRender),
            ("VB-Audio Virtual Cable A", "CABLE Input", eRender),
            ("CABLE Input (VB-Audio Virtual Cable)", "Speakers", eRender),
            ("VB-Audio Virtual Cable", "CABLE In 16 Ch", eRender),
            (cable, "CABLE Input", eCapture),
            (cable, "CABLE Output", eRender),
            (cable, "CABLE Input", eAll),
            (cable, "", eRender),
        ] {
            assert!(!matches_pin(name, pin, flow));
        }
    }
}
