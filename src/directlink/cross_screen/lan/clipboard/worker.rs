//! A desktop-only worker keeps blocking OS clipboard calls off the mouse loop.
//! Listen only during mutual consent. Never publish the pre-existing selection.
use super::transport::{Content, Format};
use crate::clipboard::clipboard_listener::{self, ClipboardEvent};
use arboard::{Clipboard, ClipboardData, ClipboardFormat, ImageData};
use hbb_common::anyhow::{anyhow, ensure, Result};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender, TryRecvError},
        Arc,
    },
    thread,
    time::Duration,
};
use zeroize::Zeroizing;

pub(super) const OWNER: &str = "application/x-directdesk-lan-clipboard";
pub(super) const DESKTOP_OWNER: &str = "dyn.com.rustdesk.owner";
pub(super) const PRIVATE: &[ClipboardFormat] = &[
    ClipboardFormat::Special(OWNER),
    ClipboardFormat::Special(DESKTOP_OWNER),
    #[cfg(target_os = "linux")]
    ClipboardFormat::Special("x-kde-passwordManagerHint"),
    #[cfg(target_os = "macos")]
    ClipboardFormat::Special("org.nspasteboard.ConcealedType"),
    #[cfg(target_os = "macos")]
    ClipboardFormat::Special("org.nspasteboard.TransientType"),
    #[cfg(windows)]
    ClipboardFormat::Special("ExcludeClipboardContentFromMonitorProcessing"),
    #[cfg(windows)]
    ClipboardFormat::Special("CanIncludeInClipboardHistory"),
    #[cfg(windows)]
    ClipboardFormat::Special("CanUploadToCloudClipboard"),
];

pub(super) enum Update {
    Ready,
    Copy(Content),
    Files(Vec<String>),
    Skipped,
    Private,
    Failed,
    Pasted,
}

pub(super) enum Paste {
    #[cfg(feature = "native")]
    Arm(SyncSender<()>),
    Copy(Content),
    Files(super::super::files::ClipboardFiles),
}

pub(super) struct Worker {
    pub changes: Receiver<Update>,
    pub paste: SyncSender<Paste>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Worker {
    pub fn start() -> Result<Self> {
        Self::listen(false)
    }

    /// Order a new copy gesture after all earlier clipboard notifications.
    /// Only the active desktop file channel uses this barrier.
    #[cfg(feature = "native")]
    pub(super) fn arm(&self) -> Result<()> {
        let (ack, ready) = mpsc::sync_channel(1);
        self.paste
            .try_send(Paste::Arm(ack))
            .map_err(|_| anyhow!("clipboard busy"))?;
        ready.recv_timeout(Duration::from_millis(80))?;
        while self.changes.try_recv().is_ok() {}
        Ok(())
    }

    pub(super) fn listen(files_only: bool) -> Result<Self> {
        let (updates, changes) = mpsc::sync_channel(2);
        let (paste, requests) = mpsc::sync_channel(1);
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let thread = thread::Builder::new()
            .name("lan-clipboard".into())
            .spawn(move || {
                let _ = watch(updates, requests, stopped, files_only);
            })?;
        Ok(Self {
            changes,
            paste,
            stop,
            thread: Some(thread),
        })
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        // A producer waiting on a full notification channel must be able
        // to exit even when no Tokio runtime is available.
        let (_, replacement) = mpsc::sync_channel(0);
        self.changes = replacement;
        if let Some(thread) = self.thread.take() {
            // A busy clipboard owner must never hold up revocation of the pointer.
            if let Ok(runtime) = hbb_common::tokio::runtime::Handle::try_current() {
                runtime.spawn_blocking(move || {
                    let _ = thread.join();
                });
            } else {
                let _ = thread.join();
            }
        }
    }
}

struct Subscription(String);

impl Drop for Subscription {
    fn drop(&mut self) {
        clipboard_listener::unsubscribe(&self.0);
    }
}

enum Listener {
    #[cfg(target_os = "linux")]
    X11(Box<super::x11::Changes>),
    Native {
        _subscription: Subscription,
        events: Receiver<ClipboardEvent>,
    },
}

impl Listener {
    fn start(_stop: &AtomicBool) -> Result<Self> {
        #[cfg(target_os = "linux")]
        if native_x11() {
            return Ok(Self::X11(Box::new(super::x11::Changes::new()?)));
        }
        use std::sync::atomic::AtomicUsize;
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let subscription = Subscription(format!(
            "lan-screen-{}",
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let (tx, events) = mpsc::channel();
        clipboard_listener::subscribe(subscription.0.clone(), tx)?;
        #[cfg(target_os = "linux")]
        while !clipboard_listener::is_ready() {
            ensure!(!_stop.load(Ordering::Acquire), "stopped");
            match events.recv_timeout(Duration::from_millis(25)) {
                Err(mpsc::RecvTimeoutError::Timeout) | Ok(ClipboardEvent::Changed) => (),
                _ => return Err(anyhow!("listener unavailable")),
            }
        }
        Ok(Self::Native {
            _subscription: subscription,
            events,
        })
    }

    fn generation(&mut self) -> Result<usize> {
        match self {
            #[cfg(target_os = "linux")]
            Self::X11(changes) => changes.generation(),
            Self::Native { events, .. } => loop {
                match events.try_recv() {
                    Ok(ClipboardEvent::Changed) => (),
                    Err(TryRecvError::Empty) => return Ok(clipboard_listener::current_generation()),
                    _ => return Err(anyhow!("listener closed")),
                }
            },
        }
    }
}

#[cfg(target_os = "linux")]
pub(super) fn native_x11() -> bool {
    crate::platform::linux::is_x11() && !crate::platform::linux::current_is_wayland()
}

fn watch(
    updates: SyncSender<Update>,
    requests: Receiver<Paste>,
    stop: Arc<AtomicBool>,
    files_only: bool,
) -> Result<()> {
    let mut board = Clipboard::new()?;
    let mut listener = Listener::start(&stop)?;
    let mut files = None;
    let mut last = listener.generation()?;
    let mut armed: Option<std::time::Instant> = None;
    updates.send(Update::Ready).map_err(|_| anyhow!("closed"))?;
    while !stop.load(Ordering::Acquire) {
        let delay = match &listener {
            #[cfg(target_os = "linux")]
            Listener::X11(changes) if changes.busy() => 1,
            _ => 18,
        };
        match requests.recv_timeout(Duration::from_millis(delay)) {
            #[cfg(feature = "native")]
            Ok(Paste::Arm(ack)) if files_only => {
                last = listener.generation()?;
                armed = Some(std::time::Instant::now());
                let _ = ack.send(());
                continue;
            }
            Ok(request) => {
                armed = None;
                let result = write(
                    &mut board,
                    request,
                    &stop,
                    &mut files,
                    #[cfg(target_os = "linux")]
                    &mut listener,
                );
                let update = if result.is_ok() {
                    Update::Pasted
                } else {
                    Update::Failed
                };
                if files_only {
                    if updates.send(update).is_err() {
                        break;
                    }
                } else {
                    let _ = updates.try_send(update);
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        let Ok(generation) = listener.generation() else {
            break;
        };
        if generation == last || stop.load(Ordering::Acquire) {
            continue;
        }
        last = generation;
        if files_only
            && !armed
                .take()
                .is_some_and(|at| at.elapsed() < Duration::from_secs(3))
        {
            if files
                .as_ref()
                .is_some_and(|f| !owns_files(&mut board, &f.paths()))
            {
                files = None;
            }
            continue;
        }
        let mut update = Some(Update::Failed);
        for _ in 0..4 {
            if stop.load(Ordering::Acquire) || listener.generation().ok() != Some(generation) {
                break;
            }
            match read(&mut board, files_only) {
                Ok(value) => {
                    update = value;
                    break;
                }
                Err(_) => thread::sleep(Duration::from_millis(20)),
            }
        }
        if listener.generation().ok() != Some(generation) || stop.load(Ordering::Acquire) {
            continue;
        }
        if let Some(update) = update {
            if !matches!(update, Update::Failed) {
                files = None;
            }
            if updates.send(update).is_err() {
                break;
            }
        }
    }
    if let Some(files) = files {
        if owns_files(&mut board, &files.paths()) {
            let _ = board.clear();
        }
    }
    Ok(())
}

pub(super) fn text_allowed(text: &str) -> bool {
    !(text.is_empty()
        || text.contains('\0')
        || text.contains("directlink://join")
        || (text.contains("-----BEGIN ") && text.contains("PRIVATE KEY-----")))
}

pub(super) fn read(board: &mut Clipboard, files_only: bool) -> Result<Option<Update>> {
    #[cfg(target_os = "linux")]
    if native_x11() {
        use super::x11::{target, Target};
        return match target()? {
            Target::Own => Ok(None),
            Target::Private => Ok(Some(Update::Private)),
            Target::Files => Ok(Some(Update::Files(super::super::super::files::copied()?))),
            _ if files_only => Ok(Some(Update::Skipped)),
            Target::Text => read_text(board),
            Target::Png => match board.get_formats(&[ClipboardFormat::ImagePng])?.pop() {
                Some(ClipboardData::Image(image)) => Ok(Some(
                    pack_image(image).map_or(Update::Skipped, Update::Copy),
                )),
                _ => Ok(Some(Update::Skipped)),
            },
        };
    }
    // Check the marker before asking for any text representation of a file or image.
    let markers = board.get_formats(PRIVATE)?;
    if markers
        .iter()
        .any(|item| matches!(item, ClipboardData::Special((name, _)) if name == OWNER))
    {
        return Ok(None);
    }
    if markers
        .iter()
        .any(|item| matches!(item, ClipboardData::Special(_)))
    {
        return Ok(Some(Update::Private));
    }
    let paths = super::super::super::files::copied()?;
    if !paths.is_empty() {
        return Ok(Some(Update::Files(paths)));
    }
    if files_only {
        return Ok(Some(Update::Skipped));
    }
    match board.get_image() {
        Ok(image) => {
            return Ok(Some(
                pack_image(image).map_or(Update::Skipped, Update::Copy),
            ))
        }
        Err(arboard::Error::ClipboardOccupied) => return Err(anyhow!("busy")),
        Err(_) => (),
    }
    read_text(board)
}

fn read_text(board: &mut Clipboard) -> Result<Option<Update>> {
    match board.get_text() {
        Ok(text) if text_allowed(&text) => Ok(Some(
            Content::new(Format::Text, text.into_bytes()).map_or(Update::Skipped, Update::Copy),
        )),
        Err(arboard::Error::ClipboardOccupied) => Err(anyhow!("busy")),
        _ => Ok(Some(Update::Private)),
    }
}

fn pack_image(image: ImageData) -> Option<Content> {
    let (width, height, bytes) = match image {
        ImageData::Rgba(pixels) => (
            pixels.width.try_into().ok()?,
            pixels.height.try_into().ok()?,
            pixels.bytes.into_owned(),
        ),
        ImageData::Png(png) => {
            use image::{codecs::png::PngDecoder, DynamicImage, ImageDecoder};
            let decoder = PngDecoder::new(png.as_ref()).ok()?;
            let (width, height) = decoder.dimensions();
            Format::Image { width, height }.pixels()?;
            let data = DynamicImage::from_decoder(decoder).ok()?.into_rgba8();
            (width, height, data.into_raw())
        }
        ImageData::Svg(_) => return None,
    };
    let bytes = Zeroizing::new(bytes);
    let format = Format::Image { width, height };
    if format.pixels()? != bytes.len() {
        return None;
    }
    Content::new(format, zstd::bulk::compress(&bytes, 1).ok()?)
}

fn unpack(mut content: Content) -> Result<ClipboardData> {
    match content.format {
        Format::Text => {
            let text = String::from_utf8(std::mem::take(&mut *content.bytes))
                .map_err(|_| anyhow!("invalid text"))?;
            ensure!(text_allowed(&text), "unsupported text");
            Ok(ClipboardData::Text(text))
        }
        Format::Image { width, height } => {
            let size = content
                .format
                .pixels()
                .ok_or_else(|| anyhow!("invalid size"))?;
            let mut decoder = zstd::bulk::Decompressor::new()?;
            decoder.set_parameter(zstd::zstd_safe::DParameter::WindowLogMax(26))?;
            let rgba = decoder.decompress(&content.bytes, size)?;
            ensure!(rgba.len() == size, "invalid pixel count");
            Ok(ClipboardData::Image(ImageData::rgba(
                width as usize,
                height as usize,
                rgba.into(),
            )))
        }
    }
}

fn marked(data: ClipboardData) -> [ClipboardData; 3] {
    // The built-in remote desktop listener also ignores imported items.
    [
        ClipboardData::Special((OWNER.into(), vec![1])),
        ClipboardData::Special((DESKTOP_OWNER.into(), vec![3])),
        data,
    ]
}

fn write(
    board: &mut Clipboard,
    value: Paste,
    stop: &AtomicBool,
    files: &mut Option<super::super::files::ClipboardFiles>,
    #[cfg(target_os = "linux")] listener: &mut Listener,
) -> Result<()> {
    match value {
        #[cfg(feature = "native")]
        Paste::Arm(_) => return Err(anyhow!("unexpected clipboard barrier")),
        Paste::Copy(content) => {
            let data = unpack(content)?;
            ensure!(!stop.load(Ordering::Acquire), "closed");
            #[cfg(target_os = "linux")]
            let data = match listener {
                Listener::X11(changes) => {
                    changes.prepare(data, || !stop.load(Ordering::Acquire))?
                }
                Listener::Native { .. } => Some(data),
            };
            #[cfg(not(target_os = "linux"))]
            let data = Some(data);
            if let Some(data) = data {
                board.set_formats(&marked(data))?;
            }
            *files = None;
        }
        Paste::Files(bundle) => {
            let paths = bundle.paths();
            ensure!(!stop.load(Ordering::Acquire), "closed");
            #[cfg(target_os = "linux")]
            // The pinned X11 and Wayland URI encoder escapes spaces and Unicode,
            // but leaves percent escapes and URI fragments intact.
            let paths = paths
                .into_iter()
                .map(|path| {
                    path.replace('%', "%25")
                        .replace('#', "%23")
                        .replace('?', "%3F")
                })
                .collect();
            #[cfg(not(windows))]
            board.set_formats(&marked(ClipboardData::FileUrl(paths)))?;
            #[cfg(windows)]
            {
                use clipboard_win::{raw, register_format, Clipboard as Lock};
                let _lock = Lock::new_attempts(10).map_err(|_| anyhow!("busy"))?;
                clipboard_win::empty().map_err(|_| anyhow!("clipboard unavailable"))?;
                for (name, value) in [(OWNER, 1u8), (DESKTOP_OWNER, 3u8)] {
                    let marker =
                        register_format(name).ok_or_else(|| anyhow!("clipboard format"))?;
                    raw::set_without_clear(marker.get(), &[value])
                        .map_err(|_| anyhow!("marker unavailable"))?;
                }
                raw::set_file_list_with(&paths, clipboard_win::options::NoClear)
                    .map_err(|_| anyhow!("could not publish files"))?;
            }
            *files = Some(bundle);
        }
    }
    Ok(())
}

fn owns_files(board: &mut Clipboard, paths: &[String]) -> bool {
    board.get_special(OWNER).is_ok()
        && super::super::super::files::copied().is_ok_and(|current| current == paths)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    #[ignore = "requires the disposable Windows hosted runner clipboard"]
    fn hosted_windows_clipboard_round_trip() -> Result<()> {
        use super::super::super::super::files::copied;
        use super::super::super::files::ClipboardFiles;
        ensure!(
            std::env::var("GITHUB_ACTIONS").as_deref() == Ok("true")
                && std::env::var("RUNNER_ENVIRONMENT").as_deref() == Ok("github-hosted"),
            "a disposable GitHub-hosted runner is required"
        );
        let mut board = Clipboard::new()?;
        let stopped = AtomicBool::new(false);
        let mut files = None;
        board.set_text("跨屏 test".to_owned())?;
        let Some(Update::Copy(text)) = read(&mut board, false)? else {
            panic!("expected plain text")
        };
        write(&mut board, Paste::Copy(text), &stopped, &mut files)?;
        assert_eq!(board.get_text()?, "跨屏 test");
        assert!(read(&mut board, false)?.is_none(), "remote text echoed");

        let pixels = [10, 20, 30, 255].repeat(64);
        board.set_image(ImageData::rgba(8, 8, pixels.clone().into()))?;
        let Some(Update::Copy(image)) = read(&mut board, false)? else {
            panic!("expected image")
        };
        write(&mut board, Paste::Copy(image), &stopped, &mut files)?;
        let payload = pack_image(board.get_image()?).unwrap();
        let ClipboardData::Image(ImageData::Rgba(data)) = unpack(payload)? else {
            panic!()
        };
        assert_eq!(data.bytes.as_ref(), pixels);
        assert!(read(&mut board, false)?.is_none(), "remote image echoed");

        let bundle = ClipboardFiles::new(vec!["测试 #1%.txt".into(), "empty.bin".into()])?;
        let local = bundle.paths();
        for file in &local {
            std::fs::write(file, b"fixture")?;
        }
        write(&mut board, Paste::Files(bundle), &stopped, &mut files)?;
        assert!(copied()? == local && owns_files(&mut board, &local));
        assert!(read(&mut board, false)?.is_none(), "remote files echoed");
        {
            let _lock = clipboard_win::Clipboard::new_attempts(10)
                .map_err(|_| anyhow!("clipboard lock"))?;
            // A fresh Explorer copy clears previous formats. clipboard-win's
            // set_file_list preserves them, including our loop prevention marker.
            clipboard_win::empty().map_err(|_| anyhow!("clipboard unavailable"))?;
            clipboard_win::raw::set_file_list(&local)
                .map_err(|_| anyhow!("CF_HDROP unavailable"))?;
        }
        assert!(matches!(read(&mut board, false)?, Some(Update::Files(paths)) if paths == local));
        board.clear()?;
        Ok(())
    }

    #[test]
    fn only_plain_text_and_exact_validated_pixels_are_imported() {
        for invalid in [
            "",
            "a\0b",
            "directlink://join?v=2",
            "-----BEGIN PRIVATE KEY-----",
        ] {
            assert!(!text_allowed(invalid));
        }
        assert!(text_allowed("换行\n✓"));
        let pixels = vec![5, 9, 3, 255].repeat(64);
        let payload = pack_image(ImageData::rgba(8, 8, pixels.clone().into())).unwrap();
        let ClipboardData::Image(ImageData::Rgba(decoded)) = unpack(payload).unwrap() else {
            panic!()
        };
        assert_eq!(decoded.bytes.as_ref(), pixels);
        assert!(pack_image(ImageData::rgba(2, 2, pixels.into())).is_none());
        let invalid = Content::new(
            Format::Image {
                width: 2,
                height: 2,
            },
            zstd::bulk::compress(&[0; 4], 1).unwrap(),
        )
        .unwrap();
        assert!(unpack(invalid).is_err());
    }
}
