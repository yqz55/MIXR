//! Localized endpoint labels for the standard cable installed by MIXR.
//! Never change the adapter identity or the signed driver package.
use super::{
    Apartment,
    cable::{PolicyConfig, device_id, property, standard_adapter},
};
use std::io;
use windows::Win32::{
    Devices::FunctionDiscovery::{
        PKEY_Device_DeviceDesc, PKEY_Device_FriendlyName, PKEY_DeviceInterface_FriendlyName,
    },
    Foundation::PROPERTYKEY,
    Media::Audio::*,
    System::{
        Com::{
            CLSCTX_INPROC_SERVER, CoCreateInstance, STGM_READ, STGM_READWRITE,
            StructuredStorage::{PROPVARIANT, PVCHF_DEFAULT, PropVariantChangeType},
        },
        Variant::VT_LPWSTR,
    },
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pin {
    Playback,
    Recording,
    Surround,
}

impl Pin {
    fn name(self, english: Option<bool>) -> &'static str {
        match (self, english) {
            (Self::Playback, None) => "CABLE Input",
            (Self::Recording, None) => "CABLE Output",
            (Self::Surround, None) => "CABLE In 16 Ch",
            (Self::Surround, Some(false)) => "Mixr 虚拟设备 (16 声道)",
            (Self::Surround, Some(true)) => "Mixr Virtual Device (16 ch)",
            (_, Some(false)) => "Mixr 虚拟设备",
            (_, Some(true)) => "Mixr Virtual Device",
        }
    }

    fn recognizes(self, description: &str) -> bool {
        [None, Some(false), Some(true)]
            .into_iter()
            .any(|lang| self.name(lang).eq_ignore_ascii_case(description.trim()))
    }

    fn identify(adapter: &str, description: &str, flow: EDataFlow) -> Option<Self> {
        if !standard_adapter(adapter) {
            return None;
        }
        [Self::Playback, Self::Recording, Self::Surround]
            .into_iter()
            .find(|&pin| {
                let direction = if pin == Self::Recording {
                    eCapture
                } else {
                    eRender
                };
                flow == direction && pin.recognizes(description)
            })
    }
}

pub(super) fn matches_pin(adapter: &str, description: &str, flow: EDataFlow) -> bool {
    matches!(
        Pin::identify(adapter, description, flow),
        Some(Pin::Playback | Pin::Recording)
    )
}

#[derive(PartialEq, Eq)]
struct Label {
    adapter: String,
    description: String,
    friendly: String,
}

impl Label {
    fn read(device: &IMMDevice) -> Option<Self> {
        let store = unsafe { device.OpenPropertyStore(STGM_READ) }.ok()?;
        let adapter = property(&store, &PKEY_DeviceInterface_FriendlyName)?;
        if !standard_adapter(&adapter) {
            return None;
        }
        Some(Self {
            adapter,
            description: property(&store, &PKEY_Device_DeviceDesc)?,
            friendly: property(&store, &PKEY_Device_FriendlyName)?,
        })
    }

    // Windows normally composes "description (adapter)". Some endpoints
    // expose just the short name. Keep either style and skip custom names.
    fn display(&self, pin: Pin, target: &str) -> Option<String> {
        let suffix = format!(" ({})", self.adapter);
        if pin.recognizes(&self.friendly) {
            Some(target.to_owned())
        } else if self
            .friendly
            .strip_suffix(&suffix)
            .is_some_and(|s| pin.recognizes(s))
        {
            Some(format!("{target}{suffix}"))
        } else {
            None
        }
    }
}

fn write(device: &IMMDevice, key: &PROPERTYKEY, text: &str) -> io::Result<()> {
    let id = device_id(device)?;
    let mut value = PROPVARIANT::default();
    // PROPVARIANT::from(&str) is a BSTR. Endpoint names require VT_LPWSTR.
    // Both owning variants are released by windows-rs.
    unsafe {
        PropVariantChangeType(
            &mut value,
            &PROPVARIANT::from(text),
            PVCHF_DEFAULT,
            VT_LPWSTR,
        )
        .map_err(io::Error::other)?;
    }
    PolicyConfig::new()
        .and_then(|policy| policy.set_property(&id, key, &value))
        .or_else(|_| {
            // An elevated installer can also use the endpoint's property store.
            unsafe {
                let store = device
                    .OpenPropertyStore(STGM_READWRITE)
                    .map_err(io::Error::other)?;
                store.SetValue(key, &value).map_err(io::Error::other)?;
                store.Commit().map_err(io::Error::other)
            }
        })
}

fn rename(device: &IMMDevice, pin: Pin, before: &Label, target: &str) -> io::Result<()> {
    let Some(display) = before.display(pin, target) else {
        return Ok(());
    };
    if before.description == target && before.friendly == display {
        return Ok(());
    }
    let changed = || io::Error::other("虚拟音频设备已更改，无法确认名称");
    let read = || Label::read(device).ok_or_else(changed);
    if read()? != *before {
        return Err(changed());
    }
    if before.description != target {
        write(device, &PKEY_Device_DeviceDesc, target)?;
    }
    // DeviceDesc generally refreshes FriendlyName automatically. Only
    // repair a stale, unchanged value, never a concurrent user rename.
    let after = read()?;
    if after.adapter != before.adapter || after.description != target {
        return Err(changed());
    }
    if after.friendly == before.friendly && after.friendly != display {
        write(device, &PKEY_Device_FriendlyName, &display)?;
        if read()?.friendly != display {
            return Err(changed());
        }
    }
    Ok(())
}

fn apply(english: Option<bool>) -> io::Result<bool> {
    let _com = Apartment::init()?;
    let devices: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_INPROC_SERVER) }
            .map_err(io::Error::other)?;
    let mask = DEVICE_STATE(DEVICE_STATE_ACTIVE.0 | DEVICE_STATE_DISABLED.0);
    let mut found = Vec::<(Pin, IMMDevice, Label)>::new();
    for flow in [eRender, eCapture] {
        let list = unsafe { devices.EnumAudioEndpoints(flow, mask) }.map_err(io::Error::other)?;
        for i in 0..unsafe { list.GetCount() }.map_err(io::Error::other)? {
            let device = unsafe { list.Item(i) }.map_err(io::Error::other)?;
            let Some(label) = Label::read(&device) else {
                continue;
            };
            let Some(pin) = Pin::identify(&label.adapter, &label.description, flow) else {
                continue;
            };
            found.push((pin, device, label));
        }
    }
    apply_labels(&found, english, rename)
}

fn apply_labels<T>(
    found: &[(Pin, T, Label)],
    english: Option<bool>,
    mut update: impl FnMut(&T, Pin, &Label, &str) -> io::Result<()>,
) -> io::Result<bool> {
    for (i, (pin, _, label)) in found.iter().enumerate() {
        if found[..i]
            .iter()
            .any(|(other, _, old)| other == pin || old.adapter != label.adapter)
        {
            return Err(io::Error::other("检测到多组虚拟音频设备，已保留原名称"));
        }
    }
    // Resolve the complete pair before changing anything. Uninstall may
    // still restore the remaining MIXR names after a user renamed one pin.
    if english.is_some()
        && ![Pin::Playback, Pin::Recording]
            .iter()
            .all(|pin| found.iter().any(|(p, _, _)| p == pin))
    {
        return Ok(false);
    }
    for (pin, device, label) in found {
        if english.is_none()
            && label.description.eq_ignore_ascii_case(pin.name(None))
            && label
                .display(*pin, pin.name(None))
                .is_some_and(|stock| stock.eq_ignore_ascii_case(&label.friendly))
        {
            continue;
        }
        update(device, *pin, label, pin.name(english))?;
    }
    Ok(true)
}

/// Only the owner of the installation may call this. False means that
/// Windows has not published a recognizable stereo pair yet.
pub fn localize_virtual_audio(english: bool) -> io::Result<bool> {
    apply(Some(english))
}

pub fn reset_virtual_audio_names() -> io::Result<()> {
    apply(None).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    const ADAPTER: &str = "2- VB-Audio Virtual Cable";

    #[test]
    fn preflight_rejects_mixed_or_incomplete_sets_before_any_writes() -> io::Result<()> {
        let endpoint = |pin: Pin, adapter: &str| {
            (
                pin,
                (),
                Label {
                    adapter: adapter.into(),
                    description: pin.name(None).into(),
                    friendly: pin.name(None).into(),
                },
            )
        };
        let mut endpoints = vec![endpoint(Pin::Playback, ADAPTER)];
        assert!(!apply_labels(
            &endpoints,
            Some(false),
            |_, _, _, _| panic!()
        )?);
        endpoints.push(endpoint(Pin::Recording, "VB-Audio Virtual Cable"));
        assert!(apply_labels(&endpoints, Some(true), |_, _, _, _| panic!()).is_err());
        endpoints[1] = endpoint(Pin::Recording, ADAPTER);
        endpoints.push(endpoint(Pin::Surround, ADAPTER));
        assert!(apply_labels(&endpoints, None, |_, _, _, _| panic!(
            "stock names"
        ))?);
        let mut edits = vec![];
        assert!(apply_labels(&endpoints, Some(false), |_, pin, _, name| {
            edits.push((pin, name.to_owned()));
            Ok(())
        })?);
        assert_eq!(edits.len(), 3);
        assert_eq!(edits[0].1, edits[1].1);
        assert_ne!(edits[0].1, edits[2].1);
        endpoints.push(endpoint(Pin::Playback, ADAPTER));
        assert!(apply_labels(&endpoints, Some(false), |_, _, _, _| panic!()).is_err());
        Ok(())
    }

    #[test]
    fn both_languages_roundtrip_without_confusing_the_16_channel_pin() {
        for language in [None, Some(true), Some(false)] {
            for (pin, flow) in [
                (Pin::Playback, eRender),
                (Pin::Recording, eCapture),
                (Pin::Surround, eRender),
            ] {
                let name = pin.name(language);
                assert_eq!(Pin::identify(ADAPTER, name, flow), Some(pin));
                assert_eq!(matches_pin(ADAPTER, name, flow), pin != Pin::Surround);
                assert!(!matches_pin("USB Speakers", name, flow));
                assert!(!matches_pin("VB-Audio Virtual Cable A", name, flow));
                assert!(!matches_pin(ADAPTER, name, eAll));
            }
        }
        assert_eq!(Pin::identify(ADAPTER, "My microphone", eCapture), None);
        assert_eq!(
            Pin::identify(ADAPTER, Pin::Surround.name(Some(false)), eCapture),
            None
        );
    }

    #[test]
    fn preserves_adapter_suffix_and_user_labels() {
        let pin = Pin::Recording;
        let mut label = Label {
            adapter: ADAPTER.into(),
            description: pin.name(None).into(),
            friendly: format!("CABLE Output ({ADAPTER})"),
        };
        assert_eq!(
            label.display(pin, pin.name(Some(false))),
            Some(format!("Mixr 虚拟设备 ({ADAPTER})"))
        );
        label.friendly = "Mixr Virtual Device".into();
        assert_eq!(
            label.display(pin, pin.name(None)).as_deref(),
            Some("CABLE Output")
        );
        for custom in [
            "My mic",
            "CABLE Output (custom)",
            "Mixr Virtual Device test",
            "CABLE In 16 Ch",
        ] {
            label.friendly = custom.into();
            assert_eq!(label.display(pin, pin.name(Some(true))), None);
            assert_eq!(label.display(pin, pin.name(None)), None);
        }
    }
}
