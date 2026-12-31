//! Render endpoint enumeration with Teams preference.
use std::io;

use windows::Win32::{
    Foundation::PROPERTYKEY,
    Media::Audio::*,
    System::Com::STGM_READ,
    System::{
        Com::StructuredStorage::{PropVariantClear, PROPVARIANT},
        Variant::{VT_LPWSTR, VT_UI2, VT_UI4},
    },
    UI::Shell::PropertiesSystem::IPropertyStore,
};

use super::{sessions, Apartment, Device};

/// `PKEY_Device_FriendlyName` from FunctionDiscovery, spelled out to stay within Media.Audio.
const FRIENDLY_NAME: PROPERTYKEY = PROPERTYKEY {
    fmtid: windows::core::GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0),
    pid: 14,
};

const HEADPHONES: u32 = Headphones.0 as u32;
const HEADSET: u32 = Headset.0 as u32;

/// Lists active render endpoints by stable endpoint ID, preferred ones first.
///
/// Prefer a single endpoint hosting active Teams audio, otherwise the default console output.
pub(super) fn devices() -> io::Result<Vec<Device>> {
    let _apartment = Apartment::enter()?;
    let enumerator = super::enumerator().map_err(io::Error::other)?;
    let teams = sessions::teams_pids().unwrap_or_default();
    let console = default_id(&enumerator, eConsole);
    // SAFETY: The enumerator is live on this COM thread; only active render endpoints are requested.
    let collection = unsafe { enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) }
        .map_err(io::Error::other)?;
    // SAFETY: The collection is live on this COM thread.
    let count = unsafe { collection.GetCount() }.map_err(io::Error::other)?;
    let mut found = Vec::with_capacity(count as usize);
    for index in 0..count {
        // SAFETY: The index is within the live collection's reported count.
        let Ok(endpoint) = (unsafe { collection.Item(index) }) else {
            continue;
        };
        let Ok(id) = super::device_id(&endpoint) else {
            continue;
        };
        let mut hosts_teams = false;
        if !teams.is_empty() {
            let _ = sessions::each_session(&endpoint, |control| {
                hosts_teams |= sessions::active(control)
                    && sessions::pid(control).is_some_and(|pid| teams.contains(&pid));
            });
        }
        let default = console.as_deref() == Some(id.as_str());
        found.push((
            hosts_teams,
            Device {
                name: friendly_name(&endpoint).unwrap_or_else(|| id.clone()),
                headphones: matches!(form_factor(&endpoint), Some(HEADPHONES | HEADSET)),
                id,
                preferred: default,
            },
        ));
    }
    let preferred = crate::core::source::preferred_output(
        found
            .iter()
            .enumerate()
            .filter_map(|(i, (hosts, _))| hosts.then_some(i)),
        found.iter().position(|(_, device)| device.preferred),
    );
    if let Some(index) = preferred {
        found.swap(0, index);
    }
    Ok(found
        .into_iter()
        .enumerate()
        .map(|(i, (_, device))| Device {
            preferred: preferred.is_some() && i == 0,
            ..device
        })
        .collect())
}

fn default_id(enumerator: &IMMDeviceEnumerator, role: ERole) -> Option<String> {
    // SAFETY: The enumerator is live on this COM thread.
    let endpoint = unsafe { enumerator.GetDefaultAudioEndpoint(eRender, role) }.ok()?;
    super::device_id(&endpoint).ok()
}

/// Reads one property and frees the PROPVARIANT whatever its type.
fn property<T>(
    endpoint: &IMMDevice,
    key: &PROPERTYKEY,
    read: impl FnOnce(&PROPVARIANT) -> Option<T>,
) -> Option<T> {
    // SAFETY: The endpoint is live on this COM thread; only read access is requested.
    let store: IPropertyStore = unsafe { endpoint.OpenPropertyStore(STGM_READ) }.ok()?;
    // SAFETY: The store is live; the returned variant is cleared below before it is dropped.
    let mut value = unsafe { store.GetValue(key) }.ok()?;
    let taken = read(&value);
    // SAFETY: The variant was returned by value by GetValue and is no longer borrowed.
    let _ = unsafe { PropVariantClear(&mut value) };
    taken
}

pub(super) fn friendly_name(endpoint: &IMMDevice) -> Option<String> {
    property(endpoint, &FRIENDLY_NAME, |value| {
        // SAFETY: `vt` selects the LPWSTR member; the string stays owned by the variant
        // until PropVariantClear and is NUL-terminated.
        unsafe {
            (value.Anonymous.Anonymous.vt == VT_LPWSTR)
                .then(|| value.Anonymous.Anonymous.Anonymous.pwszVal)
                .filter(|text| !text.is_null())
                .and_then(|text| text.to_string().ok())
        }
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
    })
}

fn form_factor(endpoint: &IMMDevice) -> Option<u32> {
    property(endpoint, &PKEY_AudioEndpoint_FormFactor, |value| {
        // SAFETY: Each read follows the type tag `vt`, so the union member is initialized.
        unsafe {
            let value = &value.Anonymous.Anonymous;
            match value.vt {
                VT_UI4 => Some(value.Anonymous.ulVal),
                VT_UI2 => Some(u32::from(value.Anonymous.uiVal)),
                _ => None,
            }
        }
    })
}
