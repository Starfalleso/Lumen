use std::env;

use anyhow::{Result, anyhow};
use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS};
use windows::Win32::Storage::Packaging::Appx::GetCurrentPackageFullName;
use windows::Win32::System::ProcessStatus::K32EmptyWorkingSet;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_SZ, RegCloseKey, RegDeleteValueW,
    RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};
use windows::Win32::System::Threading::GetCurrentProcess;
use windows::core::{PCWSTR, PWSTR, w};

const RUN_SUBKEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const RUN_VALUE_NAME: PCWSTR = w!("Lumen");

/// Returns `true` when running inside a Microsoft Store / MSIX package identity.
///
/// Store-packaged builds use `uap5:StartupTask` in `AppxManifest.xml` instead of
/// `HKCU\...\Run` and disable any self-updating binary downloads.
pub fn is_packaged_msix() -> bool {
    let mut len = 0u32;
    let err = unsafe { GetCurrentPackageFullName(&mut len, PWSTR::null()) };
    err == ERROR_INSUFFICIENT_BUFFER || err == ERROR_SUCCESS
}

/// Returns `true` when GitHub Releases self-update checks are permitted (disabled in MSIX builds).
#[allow(dead_code)]
pub fn updater_enabled() -> bool {
    !is_packaged_msix()
}

/// Returns `true` if `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\Lumen` is configured.
pub fn is_startup_enabled() -> bool {
    if is_packaged_msix() {
        return false;
    }
    let mut hkey = HKEY::default();
    let err = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, RUN_SUBKEY, 0, KEY_READ, &mut hkey) };
    if err != ERROR_SUCCESS {
        return false;
    }
    let mut val_type = Default::default();
    let mut size = 0u32;
    let q_err = unsafe {
        RegQueryValueExW(
            hkey,
            RUN_VALUE_NAME,
            None,
            Some(&mut val_type),
            None,
            Some(&mut size),
        )
    };
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    q_err == ERROR_SUCCESS && size > 2
}

/// Registers or removes Lumen from `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.
///
/// No-ops cleanly when running inside an MSIX package (Store builds manage startup via `StartupTask`).
pub fn set_startup_enabled(enable: bool) -> Result<()> {
    if is_packaged_msix() {
        return Ok(());
    }
    let mut hkey = HKEY::default();
    let err =
        unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, RUN_SUBKEY, 0, KEY_SET_VALUE, &mut hkey) };
    if err != ERROR_SUCCESS {
        return Err(anyhow!("RegOpenKeyExW failed: {:?}", err));
    }

    let op_res = if enable {
        let exe = env::current_exe().unwrap_or_default();
        let quoted = format!("\"{}\"", exe.display());
        let wide: Vec<u16> = quoted.encode_utf16().chain(std::iter::once(0)).collect();
        let bytes = unsafe {
            std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2)
        };
        let s_err = unsafe { RegSetValueExW(hkey, RUN_VALUE_NAME, 0, REG_SZ, Some(bytes)) };
        if s_err == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(anyhow!("RegSetValueExW failed: {:?}", s_err))
        }
    } else {
        let d_err = unsafe { RegDeleteValueW(hkey, RUN_VALUE_NAME) };
        if d_err == ERROR_SUCCESS || d_err.0 == 2 {
            Ok(())
        } else {
            Err(anyhow!("RegDeleteValueW failed: {:?}", d_err))
        }
    };

    unsafe {
        let _ = RegCloseKey(hkey);
    }
    op_res
}

/// Asks Windows to trim unused working-set pages so idle daemon RAM stays minimal.
pub fn trim_working_set() {
    unsafe {
        let _ = K32EmptyWorkingSet(GetCurrentProcess());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn msix_detection_returns_false_for_unpackaged_test_binary() {
        assert!(!is_packaged_msix());
        assert!(updater_enabled());
    }

    #[test]
    fn trim_working_set_succeeds() {
        trim_working_set();
    }
}
