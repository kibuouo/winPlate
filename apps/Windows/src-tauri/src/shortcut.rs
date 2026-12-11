use std::path::{Path, PathBuf};

pub const WINPLATE_APP_USER_MODEL_ID: &str = "com.kiko.winplate";
pub const WINPLATE_SHORTCUT_NAME: &str = "WinPlate.lnk";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShortcutDetails {
    pub target: PathBuf,
    pub cwd: PathBuf,
    pub description: &'static str,
    pub icon: PathBuf,
    pub icon_index: i32,
    pub app_user_model_id: &'static str,
}

pub fn resolve_start_menu_programs_dir(app_data: &Path) -> PathBuf {
    app_data
        .join("Microsoft")
        .join("Windows")
        .join("Start Menu")
        .join("Programs")
}

pub fn resolve_shortcut_path(app_data: &Path) -> PathBuf {
    resolve_start_menu_programs_dir(app_data).join(WINPLATE_SHORTCUT_NAME)
}

pub fn resolve_shortcut_details(exe_path: &Path, icon_path: Option<&Path>) -> ShortcutDetails {
    let cwd = exe_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let icon = icon_path
        .filter(|p| p.exists())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| exe_path.to_path_buf());
    ShortcutDetails {
        target: exe_path.to_path_buf(),
        cwd,
        description: "WinPlate desktop status board",
        icon,
        icon_index: 0,
        app_user_model_id: WINPLATE_APP_USER_MODEL_ID,
    }
}

#[cfg(windows)]
pub fn register_windows_desktop_app() -> Result<PathBuf, String> {
    use windows::core::{w, Interface, GUID, HSTRING, PCWSTR};
    use windows::Win32::Foundation::{PROPERTYKEY, RPC_E_CHANGED_MODE, S_FALSE, S_OK};
    use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, IPersistFile, CLSCTX_INPROC_SERVER,
        COINIT_APARTMENTTHREADED,
    };
    use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
    use windows::Win32::UI::Shell::{
        IShellLinkW, SetCurrentProcessExplicitAppUserModelID, ShellLink,
    };

    struct ComGuard(bool);
    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                // SAFETY: `CoInitializeEx` returned `S_OK` or `S_FALSE` on this thread.
                unsafe { CoUninitialize() };
            }
        }
    }

    // SAFETY: Passing static UTF-16 AppUserModelID literal.
    unsafe {
        SetCurrentProcessExplicitAppUserModelID(w!("com.kiko.winplate"))
            .map_err(|e| format!("SetCurrentProcessExplicitAppUserModelID failed: {e}"))?;
    }

    let app_data = std::env::var_os("APPDATA")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| "APPDATA environment variable is unavailable".to_string())?;
    let exe_path = std::env::current_exe()
        .map_err(|e| format!("Failed to resolve current executable: {e}"))?;
    let start_menu_dir = resolve_start_menu_programs_dir(&app_data);
    std::fs::create_dir_all(&start_menu_dir)
        .map_err(|e| format!("Failed to create Start Menu Programs directory: {e}"))?;
    let shortcut_path = resolve_shortcut_path(&app_data);
    let details = resolve_shortcut_details(&exe_path, None);

    // SAFETY: Initializing COM STA for ShellLink creation.
    let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let should_uninit = hr == S_OK || hr == S_FALSE;
    if !should_uninit && hr != RPC_E_CHANGED_MODE {
        return Err(format!("CoInitializeEx failed: {hr:?}"));
    }
    let _com_guard = ComGuard(should_uninit);

    // SAFETY: Creating `ShellLink`, configuring shortcut properties, and saving `.lnk` atomically.
    unsafe {
        let shell_link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
            .map_err(|e| format!("CoCreateInstance(ShellLink) failed: {e}"))?;

        let target_w = HSTRING::from(details.target.as_os_str());
        let cwd_w = HSTRING::from(details.cwd.as_os_str());
        let desc_w = HSTRING::from(details.description);
        let icon_w = HSTRING::from(details.icon.as_os_str());

        shell_link
            .SetPath(PCWSTR(target_w.as_ptr()))
            .map_err(|e| format!("IShellLinkW::SetPath failed: {e}"))?;
        shell_link
            .SetWorkingDirectory(PCWSTR(cwd_w.as_ptr()))
            .map_err(|e| format!("IShellLinkW::SetWorkingDirectory failed: {e}"))?;
        shell_link
            .SetDescription(PCWSTR(desc_w.as_ptr()))
            .map_err(|e| format!("IShellLinkW::SetDescription failed: {e}"))?;
        shell_link
            .SetIconLocation(PCWSTR(icon_w.as_ptr()), details.icon_index)
            .map_err(|e| format!("IShellLinkW::SetIconLocation failed: {e}"))?;

        if let Ok(prop_store) = shell_link.cast::<IPropertyStore>() {
            // PKEY_AppUserModel_ID: {9F4C2855-9F79-4B39-A8D0-E1D42DE1D5F3}, pid 5
            let pkey = PROPERTYKEY {
                fmtid: GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3),
                pid: 5,
            };
            let prop_val = PROPVARIANT::from(details.app_user_model_id);
            let _ = prop_store.SetValue(&pkey, &prop_val);
            let _ = prop_store.Commit();
        }

        let persist_file: IPersistFile = shell_link
            .cast()
            .map_err(|e| format!("QueryInterface(IPersistFile) failed: {e}"))?;
        let shortcut_w = HSTRING::from(shortcut_path.as_os_str());
        persist_file
            .Save(PCWSTR(shortcut_w.as_ptr()), true)
            .map_err(|e| format!("IPersistFile::Save failed: {e}"))?;
    }

    Ok(shortcut_path)
}

#[cfg(not(windows))]
pub fn register_windows_desktop_app() -> Result<PathBuf, String> {
    Err("unsupported-platform".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_start_menu_shortcut_paths_and_fallback_icon() {
        let app_data = Path::new(r"C:\Users\tester\AppData\Roaming");
        assert_eq!(
            resolve_start_menu_programs_dir(app_data),
            PathBuf::from(r"C:\Users\tester\AppData\Roaming\Microsoft\Windows\Start Menu\Programs")
        );
        assert_eq!(
            resolve_shortcut_path(app_data),
            PathBuf::from(
                r"C:\Users\tester\AppData\Roaming\Microsoft\Windows\Start Menu\Programs\WinPlate.lnk"
            )
        );

        let exe = Path::new(r"C:\Program Files\WinPlate\winplate-desktop.exe");
        let missing_icon = Path::new(r"C:\nonexistent\icon.ico");
        let details = resolve_shortcut_details(exe, Some(missing_icon));
        assert_eq!(details.target, exe);
        assert_eq!(details.cwd, Path::new(r"C:\Program Files\WinPlate"));
        assert_eq!(details.icon, exe);
        assert_eq!(details.app_user_model_id, WINPLATE_APP_USER_MODEL_ID);

        let existing_icon = tempfile::NamedTempFile::new().expect("temp icon");
        let details_with_icon = resolve_shortcut_details(exe, Some(existing_icon.path()));
        assert_eq!(details_with_icon.icon, existing_icon.path());
    }
}
