//! Read file references only on an explicit paste in an authenticated file window.
use super::{allowed_round, ConnType, Owner};
use crate::flutter::sessions;
use hbb_common::{
    anyhow::{anyhow, ensure},
    ResultType, SessionID,
};
use std::time::{Duration, Instant};

// Keep paths in the originating process. Only an authenticated file window
// for the same peer can claim a drop, once, before its short lease expires.
pub(super) struct Offer {
    peer: String,
    created: Instant,
    paths: Vec<String>,
}

impl Offer {
    pub(super) fn new(owner: &Owner, paths: Vec<String>) -> ResultType<Self> {
        desktop_allowed(owner)?;
        let id = owner.session;
        let peer = sessions::get_peer_id_by_session_id(&id, ConnType::DEFAULT_CONN)
            .ok_or_else(|| anyhow!("desktop closed"))?;
        ensure!((1..=128).contains(&paths.len()), "invalid file count");
        ensure!(
            paths.iter().all(|p| std::path::Path::new(p).is_absolute()),
            "local files required"
        );
        Ok(Self {
            peer,
            created: Instant::now(),
            paths,
        })
    }

    pub(super) fn expired(&self) -> bool {
        self.created.elapsed() >= Duration::from_secs(90)
    }
}

fn desktop_allowed(owner: &Owner) -> ResultType<()> {
    let id = owner.session;
    let round = owner.state.lock().unwrap().round;
    let session =
        sessions::get_session_by_session_id(&id).ok_or_else(|| anyhow!("desktop closed"))?;
    ensure!(
        allowed_round(&session, id) == Some(round)
            && *session.server_file_transfer_enabled.read().unwrap(),
        "files disabled"
    );
    Ok(())
}

pub(super) fn offered(
    owner: Option<&mut Owner>,
    id: SessionID,
    take: bool,
    sharing: Option<SessionID>,
) -> ResultType<String> {
    let round = check(id)?;
    let status = |count: usize| serde_json::json!({"round": round, "count": count}).to_string();
    let peer = sessions::get_peer_id_by_session_id(&id, ConnType::FILE_TRANSFER)
        .ok_or_else(|| anyhow!("file window closed"))?;
    let active = owner.filter(|o| !o.thread.is_finished());
    if let Some(source) = sharing {
        // Permission and tab selection can change while confirmation is on screen.
        let owner = active
            .filter(|o| o.sharing == source)
            .ok_or_else(|| anyhow!("screen sharing ended"))?;
        desktop_allowed(owner)?;
        ensure!(
            sessions::get_peer_id_by_session_id(&owner.session, ConnType::DEFAULT_CONN).as_ref()
                == Some(&peer),
            "different desktop"
        );
        return Ok(status(0));
    }
    if let Some(o) = active {
        if let Some(offer) = o.offer.as_ref().filter(|f| f.peer == peer && !f.expired()) {
            desktop_allowed(o)?;
            if !take {
                return Ok(status(offer.paths.len()));
            }
            let paths = serde_json::to_string(
                &serde_json::json!({ "sharing": o.sharing, "paths": offer.paths }),
            )?;
            o.offer = None;
            return Ok(paths);
        }
    }
    Ok(if take { "null".to_owned() } else { status(0) })
}

fn check(id: SessionID) -> ResultType<u32> {
    let session =
        sessions::get_session_by_session_id(&id).ok_or_else(|| anyhow!("file window closed"))?;
    let round = session
        .connection_round_state
        .lock()
        .unwrap()
        .connected_round()
        .ok_or_else(|| anyhow!("file transfer disconnected"))?;
    ensure!(
        session.is_file_transfer()
            && *session.server_file_transfer_enabled.read().unwrap()
            && session.lc.read().unwrap().peer_info.is_some(),
        "file transfer unavailable"
    );
    Ok(round)
}

pub(super) fn read(id: SessionID) -> ResultType<String> {
    let round = check(id)?;
    let paths = copied()?;
    ensure!(check(id)? == round, "file transfer reconnected");
    ensure!(paths.len() <= 128, "too many files");
    Ok(serde_json::to_string(&paths)?)
}

#[cfg(not(windows))]
pub(super) fn copied() -> ResultType<Vec<String>> {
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
pub(super) fn copied() -> ResultType<Vec<String>> {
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
