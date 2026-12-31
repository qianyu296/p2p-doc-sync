//! Windows Common Item Dialog in pick-folders mode. The returned path is
//! only a draft for the existing protected shared-sandbox configuration.
//! https://learn.microsoft.com/windows/win32/shell/common-file-dialog
use std::sync::atomic::{AtomicBool, Ordering};
use windows::{
    core::{w, HRESULT},
    Win32::{
        Foundation::HWND,
        System::Com::{
            CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize,
            CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
        },
        UI::Shell::{
            FileOpenDialog, IFileOpenDialog, FOS_DONTADDTORECENT, FOS_FORCEFILESYSTEM,
            FOS_NOCHANGEDIR, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, SIGDN_FILESYSPATH,
        },
    },
};

static PICKER_OPEN: AtomicBool = AtomicBool::new(false);
struct PickerGuard;
impl Drop for PickerGuard {
    fn drop(&mut self) {
        PICKER_OPEN.store(false, Ordering::Release);
    }
}
struct ComGuard;
impl Drop for ComGuard {
    fn drop(&mut self) {
        // SAFETY: created only when CoInitializeEx succeeded on this thread,
        // after all COM interfaces below have already been released.
        unsafe { CoUninitialize() }
    }
}

fn cancelled(hr: HRESULT) -> bool {
    hr == HRESULT(0x8007_04c7_u32 as i32) // HRESULT_FROM_WIN32(ERROR_CANCELLED)
}

pub fn choose(owner: isize) -> Result<Option<String>, String> { choose_mode(owner, false) }
pub fn choose_download(owner: isize) -> Result<Option<String>, String> { choose_mode(owner, true) }
fn choose_mode(owner: isize, download: bool) -> Result<Option<String>, String> {
    if PICKER_OPEN
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return Err("文件夹选择窗口已打开".into());
    }
    let _picker = PickerGuard;
    // This function is called on a fresh STA thread. No IPC or settings
    // operations take place while the modal dialog is open.
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED)
            .ok()
            .map_err(|_| "无法初始化系统文件夹选择器")?;
        let _com = ComGuard;
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)
            .map_err(|_| "无法打开系统文件夹选择器")?;
        let options = dialog.GetOptions().map_err(|_| "无法读取选择器设置")?;
        dialog
            .SetOptions(
                options | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST
                    | FOS_NOCHANGEDIR | FOS_DONTADDTORECENT,
            )
            .map_err(|_| "无法设置文件夹选择模式")?;
        dialog
            .SetTitle(if download { w!("选择存档文件的保存位置（不会覆盖现有文件）") } else { w!("选择要共享的文件夹") })
            .map_err(|_| "无法设置文件夹选择器")?;
        match dialog.Show(Some(HWND(owner as *mut core::ffi::c_void))) {
            Ok(()) => {}
            Err(err) if cancelled(err.code()) => return Ok(None),
            Err(_) => return Err("系统文件夹选择器未完成，请重试".into()),
        }
        let item = dialog.GetResult().map_err(|_| "未能获取选择的文件夹")?;
        let path = item
            .GetDisplayName(SIGDN_FILESYSPATH)
            .map_err(|_| "请选择本地文件系统中的文件夹")?;
        let result = path.to_string().map_err(|_| "文件夹路径无法编码");
        // SAFETY: GetDisplayName returns a CoTaskMemAlloc-owned UTF-16 string.
        CoTaskMemFree(Some(path.0.cast::<core::ffi::c_void>() as *const core::ffi::c_void));
        let value = result?;
        if value.is_empty() {
            return Err("未选择有效的文件夹".into());
        }
        Ok(Some(value))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn distinguishes_cancel_from_error() {
        assert!(cancelled(HRESULT(0x8007_04c7_u32 as i32)));
        assert!(!cancelled(HRESULT(0x8000_4005_u32 as i32)));
    }
}
