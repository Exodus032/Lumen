//! The media devices Windows lists (`Windows.Devices.Enumeration`), and word
//! of changes. Listing opens no device.

use std::any::Any;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use lumen_common::permissions::{MediaDevice, MediaKind};
use windows::Devices::Enumeration::{DeviceClass, DeviceInformation, DeviceWatcher};
use windows::Foundation::Collections::IIterable;
use windows::Foundation::{IReference, TypedEventHandler};
use windows::Win32::Media::Audio::{
    EDataFlow, IMMDeviceEnumerator, eCapture, eCommunications, eConsole, eRender,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree};
use windows::core::{GUID, HSTRING, Interface};

use super::com::ComGuard;
use super::mic::endpoint_id;
use super::wasapi::CLSID_MMDEVICE_ENUMERATOR;

const CLASSES: [(DeviceClass, MediaKind); 3] = [
    (DeviceClass::AudioCapture, MediaKind::AudioInput),
    (DeviceClass::VideoCapture, MediaKind::VideoInput),
    (DeviceClass::AudioRender, MediaKind::AudioOutput),
];
/// The physical unit a device is part of.
const CONTAINER: &str = "System.Devices.ContainerId";

/// Every enabled device: per kind, first the system's default devices under
/// their aliases, as Chrome lists them.
pub fn list() -> Vec<MediaDevice> {
    let _com = ComGuard::new();
    let mut out = Vec::new();
    for (class, kind) in CLASSES {
        let devices = of_class(class, kind);
        let flow = match kind {
            MediaKind::AudioInput => Some(eCapture),
            MediaKind::AudioOutput => Some(eRender),
            MediaKind::VideoInput => None,
        };
        if let Some(flow) = flow {
            out.extend(aliases(&devices, defaults(flow)));
        }
        out.extend(devices);
    }
    out
}

fn of_class(class: DeviceClass, kind: MediaKind) -> Vec<MediaDevice> {
    let Ok(list) = DeviceInformation::FindAllAsyncDeviceClass(class).and_then(|op| op.join())
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for i in 0..list.Size().unwrap_or(0) {
        let Ok(d) = list.GetAt(i) else { continue };
        if !d.IsEnabled().unwrap_or(true) {
            continue;
        }
        let Ok(id) = d.Id() else { continue };
        out.push(MediaDevice {
            kind,
            group: container(&id).unwrap_or_else(|| id.to_string_lossy()),
            id: id.to_string_lossy(),
            label: d.Name().map(|s| s.to_string_lossy()).unwrap_or_default(),
        });
    }
    out
}

fn container(id: &HSTRING) -> Option<String> {
    let wanted: IIterable<HSTRING> = vec![HSTRING::from(CONTAINER)].into();
    let device = DeviceInformation::CreateFromIdAsyncAdditionalProperties(id, &wanted)
        .and_then(|op| op.join())
        .ok()?;
    let value = device
        .Properties()
        .and_then(|p| p.Lookup(&HSTRING::from(CONTAINER)))
        .ok()?;
    let id = value.cast::<IReference<GUID>>().ok()?.Value().ok()?;
    Some(format!("{id:?}"))
}

/// Endpoint ids of the default and the communications device.
fn defaults(flow: EDataFlow) -> [Option<String>; 2] {
    // SAFETY: COM calls with valid interfaces; `GetId` returns a string this
    // side frees.
    let find = |role| unsafe {
        let all: IMMDeviceEnumerator =
            CoCreateInstance(&CLSID_MMDEVICE_ENUMERATOR, None, CLSCTX_ALL).ok()?;
        let id = all.GetDefaultAudioEndpoint(flow, role).ok()?.GetId().ok()?;
        let text = id.to_string().ok();
        CoTaskMemFree(Some(id.0 as *const _));
        text
    };
    [find(eConsole), find(eCommunications)]
}

fn aliases(devices: &[MediaDevice], defaults: [Option<String>; 2]) -> Vec<MediaDevice> {
    [("default", "Default"), ("communications", "Communications")]
        .into_iter()
        .zip(defaults)
        .filter_map(|((id, word), endpoint)| {
            let endpoint = endpoint?;
            let of = |d: &&MediaDevice| endpoint_id(&d.id).eq_ignore_ascii_case(&endpoint);
            let device = devices.iter().find(of)?;
            Some(MediaDevice {
                id: id.to_owned(),
                label: format!("{word} - {}", device.label),
                ..device.clone()
            })
        })
        .collect()
}

struct Watch(Vec<DeviceWatcher>);

impl Drop for Watch {
    fn drop(&mut self) {
        for watcher in &self.0 {
            let _ = watcher.Stop();
        }
    }
}

/// Call `changed` when a device comes or goes, until the guard is dropped.
pub fn watch(changed: &Arc<dyn Fn() + Send + Sync>) -> Option<Box<dyn Any + Send>> {
    let _com = ComGuard::new();
    let watchers: Vec<DeviceWatcher> = CLASSES
        .iter()
        .filter_map(|&(class, _)| watch_class(class, changed).ok())
        .collect();
    (!watchers.is_empty()).then(|| Box::new(Watch(watchers)) as Box<dyn Any + Send>)
}

fn watch_class(
    class: DeviceClass,
    changed: &Arc<dyn Fn() + Send + Sync>,
) -> windows::core::Result<DeviceWatcher> {
    let watcher = DeviceInformation::CreateWatcherDeviceClass(class)?;
    // It first reports the devices that are there.
    let listed = Arc::new(AtomicBool::new(false));
    let tell = || {
        let (listed, changed) = (Arc::clone(&listed), Arc::clone(changed));
        move || {
            if listed.load(Ordering::Acquire) {
                changed();
            }
        }
    };
    let (added, removed, updated) = (tell(), tell(), tell());
    watcher.Added(&TypedEventHandler::new(move |_, _| {
        added();
        Ok(())
    }))?;
    watcher.Removed(&TypedEventHandler::new(move |_, _| {
        removed();
        Ok(())
    }))?;
    watcher.Updated(&TypedEventHandler::new(move |_, _| {
        updated();
        Ok(())
    }))?;
    watcher.EnumerationCompleted(&TypedEventHandler::new(move |_, _| {
        listed.store(true, Ordering::Release);
        Ok(())
    }))?;
    watcher.Start()?;
    Ok(watcher)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_devices_come_as_aliases_of_the_real_ones() {
        let device = |guid: &str, label: &str| MediaDevice {
            kind: MediaKind::AudioInput,
            id: format!(r"\\?\SWD#MMDEVAPI#{{0.0.1.00000000}}.{{{guid}}}#{{2eef}}"),
            label: label.to_owned(),
            group: format!("unit {guid}"),
        };
        let devices = [device("a1", "Headset"), device("b2", "Webcam")];
        let got = aliases(
            &devices,
            [
                Some("{0.0.1.00000000}.{B2}".to_owned()),
                Some("{0.0.1.00000000}.{gone}".to_owned()),
            ],
        );
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].id, "default");
        assert_eq!(got[0].label, "Default - Webcam");
        assert_eq!(got[0].group, "unit b2");
    }
}
