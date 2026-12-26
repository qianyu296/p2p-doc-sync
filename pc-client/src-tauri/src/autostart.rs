use winreg::enums::*;
use winreg::RegKey;

const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const APP_VALUE_NAME: &str = "P2pDocSync";

pub fn set_autostart(enabled: bool) -> anyhow::Result<()> {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let (key, _) = hkcu.create_subkey(RUN_SUBKEY)?;

    if enabled {
        let exe = std::env::current_exe()?;
        let cmd = format!("\"{}\" --silent", exe.display());
        key.set_value(APP_VALUE_NAME, &cmd)?;
    } else {
        let _ = key.delete_value(APP_VALUE_NAME);
    }
    Ok(())
}

pub fn is_autostart_enabled() -> bool {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let Ok(key) = hkcu.open_subkey(RUN_SUBKEY) else {
        return false;
    };
    let val: Result<String, _> = key.get_value(APP_VALUE_NAME);
    val.is_ok()
}
