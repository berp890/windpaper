//! Bluetooth devices and their battery level, read straight from Windows.
//!
//! No PowerShell and no WinRT: Windows stores the level it receives over HFP
//! (classic) or the GATT Battery Service (LE) in a PnP device property. It is
//! exactly the number shown in Settings > Bluetooth & devices. BatteryHub reads
//! the same property, which is why it sees devices that a WinRT/PowerShell
//! enumeration may miss.

use std::collections::BTreeMap;

use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInfo, SetupDiGetClassDevsW,
    SetupDiGetDeviceInstanceIdW, SetupDiGetDevicePropertyW, DIGCF_ALLCLASSES, DIGCF_PRESENT,
    HDEVINFO, SP_DEVINFO_DATA,
};
use windows_sys::Win32::Devices::Properties::{
    DEVPROPKEY, DEVPROP_TYPE_BOOLEAN, DEVPROP_TYPE_BYTE, DEVPROP_TYPE_GUID, DEVPROP_TYPE_STRING,
    DEVPKEY_Device_ContainerId, DEVPKEY_Device_FriendlyName,
};
use windows_sys::Win32::Foundation::{GetLastError, ERROR_NO_MORE_ITEMS};

/// Bluetooth battery level Windows read over HFP / the GATT Battery Service.
/// {104EA319-6EE2-4701-BD47-8DDBF425BBE5}, PID 2.
const BT_BATTERY: DEVPROPKEY = DEVPROPKEY {
    fmtid: windows_sys::core::GUID::from_u128(0x104ea319_6ee2_4701_bd47_8ddbf425bbe5),
    pid: 2,
};

/// Whether the device node is connected right now.
/// {83DA6326-97A6-4088-9453-A1923F573B29}, PID 15.
const IS_CONNECTED: DEVPROPKEY = DEVPROPKEY {
    fmtid: windows_sys::core::GUID::from_u128(0x83da6326_97a6_4088_9453_a1923f573b29),
    pid: 15,
};

#[derive(Default)]
struct Entry {
    name: Option<String>,
    battery: Option<u8>,
    connected: Option<bool>,
    address: Option<String>,
    root: bool,
}

/// One snapshot of currently present Bluetooth devices.
pub fn list_devices() -> Result<serde_json::Value, String> {
    let mut map: BTreeMap<String, Entry> = BTreeMap::new();
    let mut node_count = 0usize;

    // BTHENUM = classic Bluetooth, BTHLE = Bluetooth LE. BTHLEDEVICE contains
    // per-service nodes that sometimes carry the battery property.
    for enumerator in ["BTHENUM", "BTHLE", "BTHLEDEVICE"] {
        let wide: Vec<u16> = enumerator.encode_utf16().chain(std::iter::once(0)).collect();
        let devs = unsafe {
            SetupDiGetClassDevsW(
                std::ptr::null(),
                wide.as_ptr(),
                std::ptr::null_mut(),
                DIGCF_ALLCLASSES | DIGCF_PRESENT,
            )
        };
        if devs == -1isize {
            eprintln!("[bluetooth] SetupDiGetClassDevsW({enumerator}) failed");
            continue;
        }

        let mut index = 0u32;
        loop {
            let mut dev: SP_DEVINFO_DATA = unsafe { std::mem::zeroed() };
            dev.cbSize = std::mem::size_of::<SP_DEVINFO_DATA>() as u32;
            let ok = unsafe { SetupDiEnumDeviceInfo(devs, index, &mut dev) };
            if ok == 0 {
                let err = unsafe { GetLastError() };
                if err != ERROR_NO_MORE_ITEMS {
                    eprintln!("[bluetooth] SetupDiEnumDeviceInfo({enumerator}) failed: {err}");
                }
                break;
            }
            index += 1;
            node_count += 1;

            let Some(instance) = instance_id(devs, &dev) else {
                continue;
            };
            let is_root = instance.starts_with("BTHENUM\\DEV_") || instance.starts_with("BTHLE\\DEV_");
            let battery = battery_percent(devs, &dev);
            let connected = is_connected(devs, &dev);
            let name = friendly_name(devs, &dev);

            // Service nodes are only interesting when they carry data; the root
            // node gives the clean device name.
            if !is_root && battery.is_none() && name.is_none() {
                continue;
            }

            let key = container_id(devs, &dev).unwrap_or_else(|| instance.clone());
            let entry = map.entry(key).or_default();

            if is_root {
                entry.root = true;
                // The root node always has the clean name; service nodes come
                // with localized prefixes/suffixes ("Транспорт AVRCP ...").
                if let Some(n) = name.map(clean_name).filter(|n| !n.is_empty()) {
                    entry.name = Some(n);
                }
                if entry.address.is_none() {
                    entry.address = address_from_instance(&instance);
                }
                if entry.connected.is_none() {
                    entry.connected = connected;
                }
                // Prefer the root node's own reading.
                if battery.is_some() {
                    entry.battery = battery;
                }
            } else {
                if entry.name.is_none() {
                    entry.name = name.map(clean_name).filter(|n| !n.is_empty());
                }
                if entry.battery.is_none() {
                    entry.battery = battery;
                }
                if connected == Some(true) {
                    entry.connected = Some(true);
                }
            }
        }

        unsafe { SetupDiDestroyDeviceInfoList(devs) };
    }

    let mut devices: Vec<serde_json::Value> = map
        .into_iter()
        .filter_map(|(key, entry)| {
            // The widget lists devices that are connected (or whose connection
            // state Windows does not report). A saved-but-disconnected device is
            // re-added by the frontend from its saved state.
            if entry.connected == Some(false) {
                return None;
            }
            // Only real device roots, or orphan nodes that at least carry a
            // battery level. This drops virtual service nodes such as
            // "Стандартный последовательный порт ... (COM3)".
            if !entry.root && entry.battery.is_none() {
                return None;
            }
            if entry.name.is_none() && entry.battery.is_none() {
                return None;
            }
            let name = entry.name.unwrap_or_else(|| "Bluetooth device".to_string());
            eprintln!(
                "[bluetooth] {}: battery={:?} connected={:?} addr={:?}",
                name, entry.battery, entry.connected, entry.address
            );
            Some(serde_json::json!({
                "Name": name,
                "Id": format!("bt:{key}"),
                "Address": entry.address,
                "Connected": entry.connected.unwrap_or(true),
                "BatteryPercent": entry.battery,
            }))
        })
        .collect();

    devices.sort_by(|a, b| {
        let an = a.get("Name").and_then(|v| v.as_str()).unwrap_or("").to_lowercase();
        let bn = b.get("Name").and_then(|v| v.as_str()).unwrap_or("").to_lowercase();
        an.cmp(&bn)
    });

    eprintln!(
        "[bluetooth] enumerated {node_count} device nodes, {} device(s)",
        devices.len()
    );

    // USB / 2.4 GHz devices with a standard HID battery usage. Skip anything
    // already reported over Bluetooth (same container or same visible name).
    let bt_ids: std::collections::BTreeSet<String> = devices
        .iter()
        .filter_map(|d| d.get("Id").and_then(|v| v.as_str()))
        .filter_map(|id| id.strip_prefix("bt:"))
        .map(|s| s.to_string())
        .collect();
    let bt_names: std::collections::BTreeSet<String> = devices
        .iter()
        .filter_map(|d| d.get("Name").and_then(|v| v.as_str()))
        .map(|s| s.to_lowercase())
        .collect();
    let mut seen: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for hid in crate::hid_battery::list_devices() {
        let id = hid.get("Id").and_then(|v| v.as_str()).unwrap_or("");
        let name = hid.get("Name").and_then(|v| v.as_str()).unwrap_or("");
        let container = id.strip_prefix("hid:").unwrap_or(id);
        if bt_ids.contains(container) || bt_names.contains(&name.to_lowercase()) {
            continue;
        }
        if !seen.insert(id.to_string()) {
            continue;
        }
        devices.push(hid);
    }

    devices.sort_by(|a, b| {
        let an = a.get("Name").and_then(|v| v.as_str()).unwrap_or("").to_lowercase();
        let bn = b.get("Name").and_then(|v| v.as_str()).unwrap_or("").to_lowercase();
        an.cmp(&bn)
    });

    eprintln!("[bluetooth] total {} device(s)", devices.len());
    Ok(serde_json::Value::Array(devices))
}

fn instance_id(devs: HDEVINFO, dev: &SP_DEVINFO_DATA) -> Option<String> {
    let mut buf = [0u16; 512];
    let ok = unsafe {
        SetupDiGetDeviceInstanceIdW(
            devs,
            dev,
            buf.as_mut_ptr(),
            buf.len() as u32,
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then(|| utf16z(&buf))
}

pub(crate) fn friendly_name(devs: HDEVINFO, dev: &SP_DEVINFO_DATA) -> Option<String> {
    let mut buf = [0u8; 1024];
    let ty = read_property(devs, dev, &DEVPKEY_Device_FriendlyName, &mut buf)?;
    if ty != DEVPROP_TYPE_STRING {
        return None;
    }
    Some(utf16_from_bytes(&buf))
}

pub(crate) fn container_id(devs: HDEVINFO, dev: &SP_DEVINFO_DATA) -> Option<String> {
    let mut buf = [0u8; 16];
    let ty = read_property(devs, dev, &DEVPKEY_Device_ContainerId, &mut buf)?;
    if ty != DEVPROP_TYPE_GUID {
        return None;
    }
    let guid: windows_sys::core::GUID =
        unsafe { std::ptr::read_unaligned(buf.as_ptr() as *const windows_sys::core::GUID) };
    Some(format_guid(&guid))
}

fn battery_percent(devs: HDEVINFO, dev: &SP_DEVINFO_DATA) -> Option<u8> {
    let mut buf = [0u8; 1];
    let ty = read_property(devs, dev, &BT_BATTERY, &mut buf)?;
    if ty != DEVPROP_TYPE_BYTE {
        return None;
    }
    (buf[0] <= 100).then_some(buf[0])
}

fn is_connected(devs: HDEVINFO, dev: &SP_DEVINFO_DATA) -> Option<bool> {
    let mut buf = [0u8; 1];
    let ty = read_property(devs, dev, &IS_CONNECTED, &mut buf)?;
    if ty != DEVPROP_TYPE_BOOLEAN {
        return None;
    }
    Some(buf[0] != 0)
}

fn read_property(
    devs: HDEVINFO,
    dev: &SP_DEVINFO_DATA,
    key: &DEVPROPKEY,
    buf: &mut [u8],
) -> Option<u32> {
    let mut ty: u32 = 0;
    let mut needed: u32 = 0;
    let ok = unsafe {
        SetupDiGetDevicePropertyW(
            devs,
            dev,
            key,
            &mut ty,
            buf.as_mut_ptr(),
            buf.len() as u32,
            &mut needed,
            0,
        )
    };
    (ok != 0).then_some(ty)
}

fn utf16_from_bytes(buf: &[u8]) -> String {
    let units: Vec<u16> = buf
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .take_while(|&u| u != 0)
        .collect();
    String::from_utf16_lossy(&units)
}

fn utf16z(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

fn clean_name(name: String) -> String {
    let mut name = name;
    for prefix in [
        "Транспорт AVRCP ",
        "Транспорт Hands-Free ",
        "Транспорт аудио ",
        "AVRCP Transport ",
        "Hands-Free AG ",
        "Hands-Free ",
    ] {
        if let Some(stripped) = name.strip_prefix(prefix) {
            name = stripped.to_string();
            break;
        }
    }
    for suffix in [
        " Hands-Free AG",
        " Hands-Free",
        " Avrcp Transport",
        " Stereo",
        " Audio Gateway",
    ] {
        if let Some(stripped) = name.strip_suffix(suffix) {
            return stripped.to_string();
        }
    }
    name
}

fn address_from_instance(instance: &str) -> Option<String> {
    let start = instance.find("\\DEV_")? + 5;
    let hex = instance.get(start..start + 12)?;
    if !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let bytes: Vec<String> = (0..6)
        .map(|i| hex[i * 2..i * 2 + 2].to_ascii_uppercase())
        .collect();
    Some(bytes.join(":"))
}

fn format_guid(g: &windows_sys::core::GUID) -> String {
    format!(
        "{:08x}-{:04x}-{:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        g.data1,
        g.data2,
        g.data3,
        g.data4[0],
        g.data4[1],
        g.data4[2],
        g.data4[3],
        g.data4[4],
        g.data4[5],
        g.data4[6],
        g.data4[7],
    )
}
