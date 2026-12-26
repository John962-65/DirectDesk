//! Read file references only on an explicit paste in an authenticated file window.
use crate::flutter::sessions;
use hbb_common::{
    anyhow::{anyhow, ensure},
    ResultType, SessionID,
};

pub(super) fn read(id: SessionID) -> ResultType<String> {
    let session =
        sessions::get_session_by_session_id(&id).ok_or_else(|| anyhow!("file window closed"))?;
    ensure!(
        session.is_file_transfer()
            && session
                .connection_round_state
                .lock()
                .unwrap()
                .is_connected()
            && *session.server_file_transfer_enabled.read().unwrap()
            && session.lc.read().unwrap().peer_info.is_some(),
        "file transfer unavailable"
    );
    let paths = copied()?;
    ensure!(paths.len() <= 128, "too many files");
    Ok(serde_json::to_string(&paths)?)
}

#[cfg(not(windows))]
fn copied() -> ResultType<Vec<String>> {
    use arboard::{Clipboard, ClipboardData, ClipboardFormat};
    let values = Clipboard::new()
        .and_then(|mut c| c.get_formats(&[ClipboardFormat::FileUrl]))
        .map_err(|_| anyhow!("file clipboard unavailable"))?;
    Ok(values
        .into_iter()
        .find_map(|data| match data {
            ClipboardData::FileUrl(urls) => Some(urls),
            _ => None,
        })
        .unwrap_or_default())
}

#[cfg(windows)]
fn copied() -> ResultType<Vec<String>> {
    use std::ptr::null_mut;
    use winapi::um::{
        shellapi::{DragQueryFileW, HDROP},
        winuser::{CloseClipboard, GetClipboardData, OpenClipboard, CF_HDROP},
    };
    struct Close;
    impl Drop for Close {
        fn drop(&mut self) {
            unsafe {
                CloseClipboard();
            }
        }
    }
    unsafe {
        ensure!(OpenClipboard(null_mut()) != 0, "clipboard busy");
        let _close = Close;
        let drop = GetClipboardData(CF_HDROP) as HDROP;
        if drop.is_null() {
            return Ok(Vec::new());
        }
        let count = DragQueryFileW(drop, u32::MAX, null_mut(), 0);
        ensure!(count <= 128, "too many files");
        let mut paths = Vec::new();
        for index in 0..count {
            let size = DragQueryFileW(drop, index, null_mut(), 0);
            ensure!((1..=32767).contains(&size), "invalid file reference");
            let mut path = vec![0u16; size as usize + 1];
            ensure!(
                DragQueryFileW(drop, index, path.as_mut_ptr(), size + 1) == size,
                "clipboard changed"
            );
            paths.push(
                String::from_utf16(&path[..size as usize])
                    .map_err(|_| anyhow!("invalid file name"))?,
            );
        }
        Ok(paths)
    }
}
