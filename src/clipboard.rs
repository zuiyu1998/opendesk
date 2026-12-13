//! 剪贴板读写（Windows）：GUI 里粘贴令牌 / 复制本机 ID、令牌。
//!
//! 只支持文本，且失败一律降级为 `None` / 错误提示：剪贴板被其他程序占用时
//! 不应影响连接流程。非 Windows 平台返回错误（客户端仍可手输），便于跨平台编译。

/// 读取剪贴板文本；失败或非文本时返回 `None`。
#[cfg(windows)]
pub fn get_text() -> Option<String> {
    use windows_sys::Win32::System::DataExchange::{CloseClipboard, GetClipboardData};

    const CF_UNICODETEXT: u32 = windows_sys::Win32::System::Ole::CF_UNICODETEXT as u32;

    // SAFETY: 仅访问操作系统剪贴板，句柄在本函数内获取并释放；读取以 NUL 结尾的 UTF-16。
    unsafe {
        if open_clipboard_with_retry() == 0 {
            return None;
        }
        let handle = GetClipboardData(CF_UNICODETEXT);
        if handle.is_null() {
            CloseClipboard();
            return None;
        }
        let ptr = windows_sys::Win32::System::Memory::GlobalLock(handle);
        if ptr.is_null() {
            CloseClipboard();
            return None;
        }
        let mut len = 0usize;
        let units = ptr.cast::<u16>();
        // 文本上限 1 MiB 个 UTF-16 单元，避免异常内存导致死循环
        while len < 1 << 20 && *units.add(len) != 0 {
            len += 1;
        }
        let text = String::from_utf16_lossy(std::slice::from_raw_parts(units, len));
        windows_sys::Win32::System::Memory::GlobalUnlock(handle);
        CloseClipboard();
        Some(text)
    }
}

#[cfg(windows)]
fn open_clipboard_with_retry() -> windows_sys::core::BOOL {
    use windows_sys::Win32::System::DataExchange::OpenClipboard;
    for _ in 0..5 {
        // SAFETY: 传空 HWND 表示当前任务；失败通常是被其他进程短暂占用。
        if unsafe { OpenClipboard(std::ptr::null_mut()) } != 0 {
            return 1;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    0
}

/// 写入剪贴板文本；失败返回错误。
#[cfg(windows)]
pub fn set_text(text: &str) -> anyhow::Result<()> {
    use anyhow::bail;
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{
        GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock,
    };

    const CF_UNICODETEXT: u32 = windows_sys::Win32::System::Ole::CF_UNICODETEXT as u32;

    let mut wide: Vec<u16> = text.encode_utf16().collect();
    wide.push(0);

    // SAFETY: 所有句柄在本函数内成对获取/释放；SetClipboardData 成功后所有权转移给系统。
    unsafe {
        if OpenClipboard(std::ptr::null_mut() as HWND) == 0 {
            bail!("剪贴板被其他程序占用");
        }
        let _ = EmptyClipboard();
        let handle = GlobalAlloc(GMEM_MOVEABLE, wide.len() * std::mem::size_of::<u16>());
        if handle.is_null() {
            CloseClipboard();
            bail!("分配剪贴板内存失败");
        }
        let ptr = GlobalLock(handle);
        if ptr.is_null() {
            CloseClipboard();
            bail!("锁定剪贴板内存失败");
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr.cast::<u16>(), wide.len());
        GlobalUnlock(handle);
        if SetClipboardData(CF_UNICODETEXT, handle).is_null() {
            CloseClipboard();
            bail!("写入剪贴板失败");
        }
        CloseClipboard();
    }
    Ok(())
}

/// 读取剪贴板文本（非 Windows：不支持）。
#[cfg(not(windows))]
pub fn get_text() -> Option<String> {
    None
}

/// 写入剪贴板文本（非 Windows：不支持）。
#[cfg(not(windows))]
pub fn set_text(_text: &str) -> anyhow::Result<()> {
    anyhow::bail!("当前平台不支持剪贴板")
}

#[cfg(test)]
mod tests {
    #[test]
    fn clipboard_roundtrip_when_available() {
        // 剪贴板被占用时跳过，避免在 CI/无人值守环境产生不稳定失败
        let probe = format!("opendesk-clipboard-{}", std::process::id());
        if super::set_text(&probe).is_err() {
            return;
        }
        assert_eq!(super::get_text().as_deref(), Some(probe.as_str()));
    }
}
