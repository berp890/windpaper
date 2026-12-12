//! Battery level of USB / 2.4 GHz HID devices that expose the standard HID
//! battery usages: Generic Device Controls "Battery Strength" (06:20) or
//! Battery System "Absolute State Of Charge" (85:65). Many wireless mice and
//! keyboards report their level this way, even without a vendor driver.

use std::ffi::c_void;

use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW,
    SetupDiGetDeviceInterfaceDetailW, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT,
    SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W, SP_DEVINFO_DATA,
};
use windows_sys::Win32::Devices::HumanInterfaceDevice::{
    HidD_FlushQueue, HidD_FreePreparsedData, HidD_GetFeature, HidD_GetHidGuid, HidD_GetInputReport,
    HidD_GetPreparsedData, HidD_GetProductString, HidP_GetCaps,
    HidP_GetUsageValue, HidP_GetValueCaps, HidP_Feature, HidP_Input, HIDP_CAPS,
    HIDP_STATUS_SUCCESS, HIDP_VALUE_CAPS, PHIDP_PREPARSED_DATA,
};
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_IO_PENDING, ERROR_NO_MORE_ITEMS, GENERIC_READ, GENERIC_WRITE,
    HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_FLAG_OVERLAPPED, FILE_SHARE_READ, FILE_SHARE_WRITE,
    OPEN_EXISTING,
};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

use crate::bluetooth::{container_id, friendly_name};

fn is_battery_usage(page: u16, usage: u16) -> bool {
    (page == 0x06 && usage == 0x20) || (page == 0x85 && usage == 0x65)
}

/// Devices with a standard HID battery value, as JSON rows matching the
/// Bluetooth command's shape.
pub fn list_devices() -> Vec<serde_json::Value> {
    let mut out = Vec::new();
    unsafe {
        let mut class = windows_sys::core::GUID::from_u128(0);
        HidD_GetHidGuid(&mut class);
        let devs = SetupDiGetClassDevsW(
            &class,
            std::ptr::null(),
            std::ptr::null_mut(),
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        );
        if devs == -1isize {
            return out;
        }

        let mut index = 0u32;
        loop {
            let mut ifd: SP_DEVICE_INTERFACE_DATA = std::mem::zeroed();
            ifd.cbSize = std::mem::size_of::<SP_DEVICE_INTERFACE_DATA>() as u32;
            if SetupDiEnumDeviceInterfaces(devs, std::ptr::null(), &class, index, &mut ifd) == 0 {
                if GetLastError() != ERROR_NO_MORE_ITEMS {
                    eprintln!("[hid] SetupDiEnumDeviceInterfaces failed");
                }
                break;
            }
            index += 1;

            let mut needed = 0u32;
            SetupDiGetDeviceInterfaceDetailW(
                devs,
                &ifd,
                std::ptr::null_mut(),
                0,
                &mut needed,
                std::ptr::null_mut(),
            );
            if needed < std::mem::size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32 {
                continue;
            }
            // u32 storage keeps the detail header aligned.
            let mut buf = vec![0u32; (needed as usize).div_ceil(4)];
            let detail = buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
            (*detail).cbSize = std::mem::size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
            let mut devinfo: SP_DEVINFO_DATA = std::mem::zeroed();
            devinfo.cbSize = std::mem::size_of::<SP_DEVINFO_DATA>() as u32;
            if SetupDiGetDeviceInterfaceDetailW(devs, &ifd, detail, needed, std::ptr::null_mut(), &mut devinfo) == 0 {
                continue;
            }
            let path_ptr = std::ptr::addr_of!((*detail).DevicePath) as *const u16;
            let path = wide_ptr(path_ptr);
            let Some(path) = path else { continue };

            let Some((pct, product)) = read_battery(&path) else { continue };
            let name = friendly_name(devs, &devinfo)
                .filter(|n| !n.trim().is_empty())
                .or(product)
                .unwrap_or_else(|| "Wireless device".to_string());
            let key = container_id(devs, &devinfo)
                .map(|c| format!("hid:{c}"))
                .unwrap_or_else(|| format!("hid:{name}"));
            eprintln!("[hid] {name}: battery={pct}% key={key}");
            out.push(serde_json::json!({
                "Name": name,
                "Id": key,
                "Address": null,
                "Connected": true,
                "BatteryPercent": pct,
            }));
        }

        SetupDiDestroyDeviceInfoList(devs);
    }
    out
}

fn read_battery(path: &str) -> Option<(u8, Option<String>)> {
    unsafe {
        let h = open_hid(path, 0, 0)?;
        let mut pp: PHIDP_PREPARSED_DATA = 0;
        if HidD_GetPreparsedData(h, &mut pp) == 0 {
            CloseHandle(h);
            return None;
        }
        let mut caps: HIDP_CAPS = std::mem::zeroed();
        if HidP_GetCaps(pp, &mut caps) != HIDP_STATUS_SUCCESS {
            let _ = HidD_FreePreparsedData(pp);
            CloseHandle(h);
            return None;
        }
        // Never poke drawing tablets or UPS / battery-system collections.
        if caps.UsagePage == 0x0D || caps.UsagePage == 0x84 || caps.UsagePage == 0x85 {
            let _ = HidD_FreePreparsedData(pp);
            CloseHandle(h);
            return None;
        }

        // 2.4 GHz mouse dongles (32C2:0064 and relatives) use a vendor page:
        // FFB5:0001, 8-byte input and output reports, request B5 05 ...
        if caps.UsagePage == 0xFFB5 && caps.Usage == 0x0001
            && caps.InputReportByteLength == 8 && caps.OutputReportByteLength == 8
        {
            let product = product_string(h);
            let _ = HidD_FreePreparsedData(pp);
            CloseHandle(h);
            let h = open_hid(path, GENERIC_READ | GENERIC_WRITE, FILE_FLAG_OVERLAPPED)?;
            let pct = read_24g_mouse(h);
            CloseHandle(h);
            return pct.map(|p| (p, product));
        }

        let product = product_string(h);
        let pct = read_value(h, pp, &caps);
        let _ = HidD_FreePreparsedData(pp);
        CloseHandle(h);
        pct.map(|p| (p, product))
    }
}

fn open_hid(path: &str, access: u32, flags: u32) -> Option<HANDLE> {
    let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    let h = unsafe {
        CreateFileW(
            wide.as_ptr(),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            flags,
            std::ptr::null_mut(),
        )
    };
    (h != INVALID_HANDLE_VALUE).then_some(h)
}

/// Battery of a 2.4 GHz mouse dongle (Fantech Raigor and the 32C2:0064
/// "2.4G Mouse" receiver): one vendor output request, then the status page /
/// heartbeat reports. 0x40 means "linked, level unknown", not 64 %.
fn read_24g_mouse(h: HANDLE) -> Option<u8> {
    const REQUEST: [u8; 8] = [0xB5, 0x05, 0, 0, 0, 0, 0, 0];
    unsafe { HidD_FlushQueue(h) };
    if !hid_write(h, &REQUEST) {
        return None;
    }
    let end = std::time::Instant::now() + std::time::Duration::from_millis(1500);
    while std::time::Instant::now() < end {
        let mut report = [0u8; 8];
        let Some(n) = hid_read(h, &mut report, 150) else {
            continue;
        };
        if n < report.len() {
            continue;
        }
        if let Some(level) = decode_24g(&report) {
            return Some(level);
        }
    }
    None
}

/// One overlapped write with a 1 s budget.
fn hid_write(h: HANDLE, data: &[u8]) -> bool {
    unsafe {
        let event = CreateEventW(std::ptr::null(), 0, 0, std::ptr::null());
        if event.is_null() {
            return false;
        }
        let mut ov: OVERLAPPED = std::mem::zeroed();
        ov.hEvent = event;
        let ok = WriteFile(
            h,
            data.as_ptr(),
            data.len() as u32,
            std::ptr::null_mut(),
            &mut ov,
        );
        let completed = if ok != 0 {
            true
        } else if GetLastError() == ERROR_IO_PENDING {
            WaitForSingleObject(event, 1000) == WAIT_OBJECT_0
        } else {
            false
        };
        let mut written = 0u32;
        let sent = completed && GetOverlappedResult(h, &ov, &mut written, 0) != 0;
        if !completed {
            CancelIoEx(h, &ov);
            let _ = GetOverlappedResult(h, &ov, &mut written, 1);
        }
        CloseHandle(event);
        sent
    }
}

/// One overlapped read; returns the number of bytes received.
fn hid_read(h: HANDLE, buf: &mut [u8], timeout_ms: u32) -> Option<usize> {
    unsafe {
        let event = CreateEventW(std::ptr::null(), 0, 0, std::ptr::null());
        if event.is_null() {
            return None;
        }
        let mut ov: OVERLAPPED = std::mem::zeroed();
        ov.hEvent = event;
        let ok = ReadFile(
            h,
            buf.as_mut_ptr(),
            buf.len() as u32,
            std::ptr::null_mut(),
            &mut ov,
        );
        let completed = if ok != 0 {
            true
        } else if GetLastError() == ERROR_IO_PENDING {
            WaitForSingleObject(event, timeout_ms) == WAIT_OBJECT_0
        } else {
            false
        };
        let mut got = 0u32;
        let n = if completed && GetOverlappedResult(h, &ov, &mut got, 0) != 0 {
            got as usize
        } else {
            CancelIoEx(h, &ov);
            let _ = GetOverlappedResult(h, &ov, &mut got, 1);
            0
        };
        CloseHandle(event);
        (n > 0).then_some(n)
    }
}

fn decode_24g(r: &[u8]) -> Option<u8> {
    if r.len() < 8 || r[0] != 0xB5 {
        return None;
    }
    let level = if r[1] == 0x05 && r[2] == 0x94 && r[3] == 0x04 && r[6] <= 100 {
        r[6]
    } else if r[1] == 0x67 && r[7] <= 100 {
        r[7]
    } else {
        return None;
    };
    (level > 0 && level != 0x40).then_some(level)
}

fn read_value(h: HANDLE, pp: PHIDP_PREPARSED_DATA, caps: &HIDP_CAPS) -> Option<u8> {
    let kinds = [
        (HidP_Feature, caps.NumberFeatureValueCaps, caps.FeatureReportByteLength),
        (HidP_Input, caps.NumberInputValueCaps, caps.InputReportByteLength),
    ];
    for (kind, count, len) in kinds {
        if count == 0 || len == 0 {
            continue;
        }
        let mut n = count;
        let mut caps_buf: Vec<HIDP_VALUE_CAPS> = (0..n)
            .map(|_| unsafe { std::mem::zeroed() })
            .collect();
        if unsafe { HidP_GetValueCaps(kind, caps_buf.as_mut_ptr(), &mut n, pp) } != HIDP_STATUS_SUCCESS {
            continue;
        }
        for value_caps in &caps_buf[..n as usize] {
            let usage = unsafe {
                if value_caps.IsRange != 0 {
                    value_caps.Anonymous.Range.UsageMin
                } else {
                    value_caps.Anonymous.NotRange.Usage
                }
            };
            if !is_battery_usage(value_caps.UsagePage, usage) {
                continue;
            }

            let mut report = vec![0u8; len as usize];
            report[0] = value_caps.ReportID;
            let got = unsafe {
                if kind == HidP_Feature {
                    HidD_GetFeature(h, report.as_mut_ptr() as *mut c_void, len as u32)
                } else {
                    HidD_GetInputReport(h, report.as_mut_ptr() as *mut c_void, len as u32)
                }
            };
            if got == 0 {
                continue;
            }

            let mut raw = 0u32;
            let status = unsafe {
                HidP_GetUsageValue(
                    kind,
                    value_caps.UsagePage,
                    value_caps.LinkCollection,
                    usage,
                    &mut raw,
                    pp,
                    report.as_ptr(),
                    len as u32,
                )
            };
            if status != HIDP_STATUS_SUCCESS {
                continue;
            }

            let pct = if value_caps.LogicalMax > value_caps.LogicalMin {
                let lo = value_caps.LogicalMin as i64;
                let hi = value_caps.LogicalMax as i64;
                (((raw as i64 - lo) * 100) / (hi - lo)).clamp(0, 100) as u8
            } else if raw <= 100 {
                raw as u8
            } else {
                continue;
            };
            return Some(pct);
        }
    }
    None
}

fn product_string(h: HANDLE) -> Option<String> {
    let mut buf = [0u16; 256];
    let ok = unsafe {
        HidD_GetProductString(h, buf.as_mut_ptr() as *mut c_void, (buf.len() * 2) as u32)
    };
    if ok == 0 {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(0);
    (len > 0)
        .then(|| String::from_utf16_lossy(&buf[..len]))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn wide_ptr(p: *const u16) -> Option<String> {
    if p.is_null() {
        return None;
    }
    let mut len = 0usize;
    while unsafe { *p.add(len) } != 0 {
        len += 1;
        if len > 32768 {
            return None;
        }
    }
    let slice = unsafe { std::slice::from_raw_parts(p, len) };
    Some(String::from_utf16_lossy(slice))
}
