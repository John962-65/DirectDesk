//! Compositor-mediated input. With no screen-cast permission Wayland
//! exposes relative motion. Establish an origin at each crossing, then send deltas.
use super::{input::Action, Rect};
use crate::common::input::*;
use ashpd::{
    desktop::{
        remote_desktop::{Axis, DeviceType, KeyState, RemoteDesktop},
        PersistMode, Session as PortalSession,
    },
    WindowIdentifier,
};
use hbb_common::{
    anyhow::{anyhow, ensure},
    tokio, ResultType,
};
use std::{sync::Arc, time::Duration};

pub struct Pointer {
    // Keep the portal type distinct from RustDesk's Session in cbindgen.
    grant: Option<PortalSession<'static, RemoteDesktop<'static>>>,
    portal: Arc<RemoteDesktop<'static>>,
    area: Rect,
    last: Option<(i32, i32)>,
}

impl Pointer {
    pub async fn open(keyboard: bool) -> ResultType<Self> {
        let portal = Arc::new(RemoteDesktop::new().await?);
        let grant = portal.create_session().await?;
        let mut pointer = Self {
            grant: Some(grant),
            portal,
            area: desktop()?,
            last: None,
        };
        let grant = pointer.grant.as_ref().unwrap();
        let requested = if keyboard {
            DeviceType::Pointer | DeviceType::Keyboard
        } else {
            DeviceType::Pointer.into()
        };
        pointer
            .portal
            .select_devices(grant, requested, None, PersistMode::DoNot)
            .await?
            .response()?;
        let devices = pointer
            .portal
            .start(grant, &WindowIdentifier::default())
            .await?
            .response()?
            .devices();
        ensure!(devices.contains(requested), "input denied");
        pointer.area = desktop()?;
        Ok(pointer)
    }

    pub fn area(&self) -> ResultType<Rect> {
        Ok(self.area)
    }

    pub fn leave(&mut self) {
        self.last = None;
    }

    pub async fn apply(&mut self, action: Action) -> ResultType<()> {
        let session = self
            .grant
            .as_ref()
            .ok_or_else(|| anyhow!("portal closed"))?;
        match action {
            Action::Key(usage, down) => {
                if let Some(code) = super::super::keyboard::x11_code(usage) {
                    self.portal
                        .notify_keyboard_keycode(
                            session,
                            i32::from(code) - 8,
                            if down {
                                KeyState::Pressed
                            } else {
                                KeyState::Released
                            },
                        )
                        .await?;
                }
            }
            Action::Move(x, y) => {
                if self.last.is_none() {
                    self.portal
                        .notify_pointer_motion(session, -131072., -131072.)
                        .await?;
                }
                let last = self.last.replace((x, y)).unwrap_or((0, 0));
                self.portal
                    .notify_pointer_motion(session, (x - last.0).into(), (y - last.1).into())
                    .await?;
            }
            Action::Button(button, down) => {
                let code = match button {
                    MOUSE_BUTTON_LEFT => 0x110,
                    MOUSE_BUTTON_RIGHT => 0x111,
                    MOUSE_BUTTON_WHEEL => 0x112,
                    MOUSE_BUTTON_BACK => 0x113,
                    MOUSE_BUTTON_FORWARD => 0x114,
                    _ => return Err(anyhow!("unknown button")),
                };
                self.portal
                    .notify_pointer_button(
                        session,
                        code,
                        if down {
                            KeyState::Pressed
                        } else {
                            KeyState::Released
                        },
                    )
                    .await?;
            }
            Action::Wheel(x, y) => {
                for (axis, value) in [(Axis::Horizontal, x), (Axis::Vertical, y)] {
                    if value != 0 {
                        self.portal
                            .notify_pointer_axis_discrete(session, axis, -value)
                            .await?;
                    }
                }
            }
        }
        Ok(())
    }

    pub fn close(&mut self, releases: Vec<Action>) {
        let Some(grant) = self.grant.take() else {
            return;
        };
        let portal = self.portal.clone();
        tokio::spawn(async move {
            for release in releases {
                if let Action::Key(usage, false) = release {
                    if let Some(code) = super::super::keyboard::x11_code(usage) {
                        let _ = tokio::time::timeout(
                            Duration::from_millis(80),
                            portal.notify_keyboard_keycode(
                                &grant,
                                i32::from(code) - 8,
                                KeyState::Released,
                            ),
                        )
                        .await;
                    }
                } else if let Action::Button(button, false) = release {
                    let code = match button {
                        MOUSE_BUTTON_LEFT => 0x110,
                        MOUSE_BUTTON_RIGHT => 0x111,
                        MOUSE_BUTTON_WHEEL => 0x112,
                        MOUSE_BUTTON_BACK => 0x113,
                        MOUSE_BUTTON_FORWARD => 0x114,
                        _ => continue,
                    };
                    let _ = tokio::time::timeout(
                        Duration::from_millis(80),
                        portal.notify_pointer_button(&grant, code, KeyState::Released),
                    )
                    .await;
                }
            }
            let _ = tokio::time::timeout(Duration::from_millis(500), grant.close()).await;
        });
    }
}

impl Drop for Pointer {
    fn drop(&mut self) {
        self.close(Vec::new())
    }
}

fn desktop() -> ResultType<Rect> {
    use screen_x11::connection::Connection;
    let (conn, index) = screen_x11::connect(None)?;
    let root = &conn.setup().roots[index];
    Ok(Rect {
        x: 0,
        y: 0,
        width: root.width_in_pixels.into(),
        height: root.height_in_pixels.into(),
    })
}
