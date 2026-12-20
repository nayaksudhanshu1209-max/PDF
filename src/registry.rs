use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegDeleteValueW, RegOpenKeyExW, RegSetValueExW,
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ,
};
use windows::Win32::UI::Shell::{SHChangeNotify, ShellExecuteW, SHCNE_ASSOCCHANGED, SHCNF_IDLIST};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

const PROG_ID: &str = "PDFViewer.Document";
const APP_NAME: &str = "PDF";

fn to_wide_null(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn wide_to_bytes(wide: &[u16]) -> &[u8] {
    unsafe { std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2) }
}

fn set_hkcu_sz(subkey: &str, value_name: Option<&str>, data: &str) -> Result<(), String> {
    let subkey_w = to_wide_null(subkey);
    let value_w = value_name.map(to_wide_null);
    let data_w = to_wide_null(data);

    unsafe {
        let mut hkey = HKEY::default();
        let status = RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey_w.as_ptr()),
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut hkey,
            None,
        );
        if status.is_err() {
            return Err(format!("RegCreateKeyExW failed for '{}': {:?}", subkey, status));
        }

        let name_ptr = match &value_w {
            Some(v) => PCWSTR(v.as_ptr()),
            None => PCWSTR::null(),
        };

        let set_status = RegSetValueExW(
            hkey,
            name_ptr,
            None,
            REG_SZ,
            Some(wide_to_bytes(&data_w)),
        );
        let _ = RegCloseKey(hkey);

        if set_status.is_err() {
            return Err(format!(
                "RegSetValueExW failed for '{}' ({:?}): {:?}",
                subkey, value_name, set_status
            ));
        }
    }
    Ok(())
}

/// Registers the `.pdf` ProgID, File Explorer PDF document icon (resource index 1 in PDF.exe),
/// and Windows 10/11 Default Apps capability entries under HKCU (no Administrator rights required).
pub fn register_pdf_association() -> Result<(), String> {
    let exe_path = std::env::current_exe()
        .map_err(|e| format!("Failed to locate PDF.exe: {}", e))?;
    let exe_str = exe_path.to_string_lossy();

    let prog_key = format!("Software\\Classes\\{}", PROG_ID);
    let icon_key = format!("{}\\DefaultIcon", prog_key);
    let cmd_key = format!("{}\\shell\\open\\command", prog_key);

    // Icon resource index 1 corresponds to `2 ICON "pdf_file_icon.ico"` in assets/app.rc
    let icon_val = format!("\"{}\",1", exe_str);
    let cmd_val = format!("\"{}\" \"%1\"", exe_str);

    set_hkcu_sz(&prog_key, None, "PDF Document")?;
    set_hkcu_sz(&icon_key, None, &icon_val)?;
    set_hkcu_sz(&cmd_key, None, &cmd_val)?;

    // Advertise ProgID for .pdf Open With and Default Apps
    set_hkcu_sz("Software\\Classes\\.pdf\\OpenWithProgids", Some(PROG_ID), "")?;

    // Register with Windows 10 & 11 Default Apps UI
    let cap_key = format!("Software\\{}\\Capabilities", APP_NAME);
    let assoc_key = format!("{}\\FileAssociations", cap_key);

    set_hkcu_sz(&cap_key, Some("ApplicationName"), APP_NAME)?;
    set_hkcu_sz(
        &cap_key,
        Some("ApplicationDescription"),
        "Lightweight native PDF viewer",
    )?;
    set_hkcu_sz(&assoc_key, Some(".pdf"), PROG_ID)?;
    set_hkcu_sz("Software\\RegisteredApplications", Some(APP_NAME), &cap_key)?;

    // Notify File Explorer to refresh .pdf icons immediately
    unsafe {
        SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None);
    }

    Ok(())
}

/// Removes HKCU file association entries created by portable mode.
pub fn unregister_pdf_association() -> Result<(), String> {
    let prog_key = to_wide_null(&format!("Software\\Classes\\{}", PROG_ID));
    let app_key = to_wide_null(&format!("Software\\{}", APP_NAME));
    let open_with_key = to_wide_null("Software\\Classes\\.pdf\\OpenWithProgids");
    let reg_apps_key = to_wide_null("Software\\RegisteredApplications");
    let prog_val = to_wide_null(PROG_ID);
    let app_val = to_wide_null(APP_NAME);

    unsafe {
        let _ = RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(prog_key.as_ptr()));
        let _ = RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(app_key.as_ptr()));

        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(open_with_key.as_ptr()),
            None,
            KEY_WRITE,
            &mut hkey,
        )
        .is_ok()
        {
            let _ = RegDeleteValueW(hkey, PCWSTR(prog_val.as_ptr()));
            let _ = RegCloseKey(hkey);
        }

        let mut hreg = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(reg_apps_key.as_ptr()),
            None,
            KEY_WRITE,
            &mut hreg,
        )
        .is_ok()
        {
            let _ = RegDeleteValueW(hreg, PCWSTR(app_val.as_ptr()));
            let _ = RegCloseKey(hreg);
        }

        SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None);
    }

    Ok(())
}

/// Returns true if the HKCU ProgID registration for PDF currently exists.
pub fn is_registered() -> bool {
    let key_w = to_wide_null(&format!("Software\\Classes\\{}", PROG_ID));
    unsafe {
        let mut hkey = HKEY::default();
        let ok = RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(key_w.as_ptr()),
            None,
            KEY_READ,
            &mut hkey,
        )
        .is_ok();
        if ok {
            let _ = RegCloseKey(hkey);
        }
        ok
    }
}

/// Registers the app if needed and launches Windows 10/11 Default Apps settings so the user
/// can set PDF as their default `.pdf` handler with one click.
pub fn open_default_apps_settings(hwnd: HWND) -> Result<(), String> {
    register_pdf_association()?;

    unsafe {
        // Opens directly to PDF's association page on Windows 11; falls back cleanly on Windows 10
        let res = ShellExecuteW(
            Some(hwnd),
            w!("open"),
            w!("ms-settings:defaultapps?registeredAppUser=PDF"),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
        if (res.0 as isize) <= 32 {
            let fallback = ShellExecuteW(
                Some(hwnd),
                w!("open"),
                w!("ms-settings:defaultapps"),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            );
            if (fallback.0 as isize) <= 32 {
                return Err("Failed to open Windows Default Apps settings.".to_string());
            }
        }
    }

    Ok(())
}
