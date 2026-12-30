use super::super::Status;
use super::{
    clipboard,
    discovery::{self, Discovery, Endpoint},
    input::{PointerReceiver, Source, SILENCE},
    profile::{self, Device, Pair, Settings},
    wire::{keyboard_offer, Channel, Frame, KEYBOARD_ID},
    Edge, Pending, Shared, APPROVE_FOR, PEER_TTL,
};
use base::config::keys;
use hbb_common::{
    anyhow::{anyhow, ensure},
    config,
    tokio::{
        self,
        net::TcpStream,
        time::{interval, sleep, timeout, MissedTickBehavior},
    },
    ResultType,
};
use std::time::{Duration, Instant};
use uuid::Uuid;

const SECOND: Duration = Duration::from_secs(1);

fn phase(state: &Shared, name: &'static str) {
    state.borrow_mut().view.phase = name;
}
fn issue(state: &Shared, name: &'static str) {
    state.borrow_mut().view.issue = Some(name);
}

fn allowed(controller: bool) -> bool {
    if controller {
        !config::is_incoming_only()
    } else {
        !config::is_outgoing_only()
            && crate::server::Connection::is_permission_enabled_locally(
                keys::OPTION_ENABLE_KEYBOARD,
            )
    }
}

pub async fn serve(state: &Shared) {
    let settings = state.borrow().store.settings;
    if !settings.enabled {
        phase(state, "off");
        return std::future::pending().await;
    }
    if settings.pair.is_none() && !state.borrow().view.discovering() {
        phase(state, "idle");
        return std::future::pending().await;
    }
    phase(state, "starting");
    let Ok(key) = profile::identity(settings).await else {
        issue(state, "keyring");
        phase(state, "paused");
        sleep(Duration::from_secs(8)).await;
        return;
    };
    state.borrow_mut().view.issue = None;
    loop {
        let settings = state.borrow().store.settings;
        if settings.pair.is_none() && !state.borrow().view.discovering() {
            phase(state, "idle");
            return std::future::pending().await;
        }
        if settings
            .pair
            .is_some_and(|pair| !allowed(pair.edge.is_some()))
        {
            phase(state, "policy");
            sleep(SECOND).await;
            continue;
        }
        let links = discovery::links();
        if links.is_empty() {
            phase(state, "network");
            sleep(SECOND).await;
            continue;
        }
        let Ok(discovery) = Discovery::open(links, settings).await else {
            phase(state, "port");
            sleep(SECOND).await;
            continue;
        };
        phase(
            state,
            if settings.pair.is_some() {
                "waiting"
            } else {
                "discovering"
            },
        );
        if let Ok(Some(call)) = find(state, &discovery, settings).await {
            drop(discovery);
            if connect(state, call, &key, settings).await.is_err() {
                let mut model = state.borrow_mut();
                if model.view.issue.is_none() && model.store.settings.pair.is_none() {
                    model.view.issue = Some("connect");
                }
            }
        }
        {
            let mut model = state.borrow_mut();
            model.view.reset();
            model.view.phase = "waiting";
            if model.store.settings.pair.is_some() {
                model.view.discover_until = None;
            }
        }
        sleep(Duration::from_millis(350)).await;
    }
}

struct Call {
    endpoint: Endpoint,
    target: Option<(Device, Edge)>,
    incoming: Option<TcpStream>,
}

async fn find(state: &Shared, lan: &Discovery, settings: Settings) -> ResultType<Option<Call>> {
    let mut tick = interval(Duration::from_millis(125));
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut sent = None::<Instant>;
    loop {
        tokio::select! {
            biased;
            _=tick.tick()=>{
                if settings.pair.is_none() && !state.borrow().view.discovering(){return Ok(None);}
                if let Some((device,endpoint,edge))=state.borrow_mut().view.dial.take(){
                    return Ok(Some(Call{target:Some((device,edge)),incoming:None,endpoint}));
                }
                state.borrow_mut().view.nearby.retain(|e|e.seen.elapsed()<PEER_TTL);
                if sent.is_none_or(|time|time.elapsed()>=SECOND){
                    if discovery::links()!=lan.links {return Ok(None);}
                    lan.announce(settings).await;
                    sent=Some(Instant::now());
                }
            }
            result=lan.accept()=>{
                if let Some((incoming,endpoint))=result?{
                    return Ok(Some(Call{target:None,incoming:Some(incoming),endpoint}));
                }
            }
            result=lan.receive(settings)=>{
                if let Some((device,endpoint))=result?{
                    if let Some(edge)=settings.pair.and_then(|p|p.edge){
                        return Ok(Some(Call{target:Some((device,edge)),incoming:None,endpoint}));
                    }
                    state.borrow_mut().view.visible(device,endpoint);
                }
            }
        }
    }
}

async fn connect(state: &Shared, call: Call, key: &[u8], settings: Settings) -> ResultType<()> {
    ensure!(allowed(call.target.is_some()), "local policy");
    phase(state, "connecting");
    let (mut channel, pair, auth) = timeout(Duration::from_secs(4), async {
        let socket = match call.incoming {
            Some(stream) => stream,
            None => call.endpoint.connect().await?,
        };
        socket.set_nodelay(true)?;
        Channel::establish(socket, key, settings, call.target).await
    })
    .await??;
    if settings.pair.is_none() {
        ensure!(state.borrow().view.discovering(), "expired discovery");
        authorize(state, &mut channel, pair, auth.code()).await?;
    }
    {
        let mut model = state.borrow_mut();
        if model.view.issue != Some("login") {
            model.view.issue = None;
        }
        model.view.nearby.clear();
        model.view.discover_until = None;
        model.view.phase = "authorizing";
    }
    start(state, channel, pair, call.endpoint).await
}

async fn authorize(
    state: &Shared,
    channel: &mut Channel,
    pair: Pair,
    code: String,
) -> ResultType<()> {
    let until = Instant::now() + APPROVE_FOR;
    let ticket = Uuid::new_v4();
    {
        let mut model = state.borrow_mut();
        model.view.phase = "confirm";
        model.view.pending = Some(Pending {
            ticket,
            pair,
            code,
            until,
            decision: None,
            login: false,
        });
        model.view.issue = None;
    }
    let mut confirmed = false;
    let mut remote = false;
    let mut tick = interval(Duration::from_millis(100));
    loop {
        tokio::select! {
            _=tick.tick()=>{
                let choice=state.borrow().view.pending.as_ref().filter(|p|p.ticket==ticket).and_then(|p|p.decision);
                if choice==Some(false)||Instant::now()>=until {
                    issue(state,if choice==Some(false) {"declined"}else{"expired"});
                    return Err(anyhow!("not approved"));
                }
                if choice==Some(true)&& !confirmed {
                    channel.send(Frame::Confirm).await?;
                    confirmed=true;
                }
                if confirmed && remote {break;}
            }
            msg=channel.read(), if !remote=>{
                ensure!(matches!(msg?,Frame::Confirm),"confirmation required");
                remote=true;
            }
        }
    }
    ensure!(
        allowed(pair.edge.is_some()) && Instant::now() < until,
        "permission expired"
    );
    let mut model = state.borrow_mut();
    let pending = model
        .view
        .pending
        .take()
        .filter(|p| p.ticket == ticket && p.decision == Some(true))
        .ok_or_else(|| anyhow!("stale confirmation"))?;
    let settings = model.store.settings;
    ensure!(
        settings.pair.is_none() && settings.enabled,
        "already paired"
    );
    let next = Settings {
        pair: Some(pair),
        clipboard: false,
        keyboard: false,
        login: pending.login,
        ..settings
    };
    if model.store.save(next).is_err() {
        if !pending.login
            || model
                .store
                .save(Settings {
                    login: false,
                    ..next
                })
                .is_err()
        {
            model.view.issue = Some("storage");
            return Err(anyhow!("profile could not be saved"));
        }
        model.view.issue = Some("login");
    }
    Ok(())
}

enum Desktop {
    Controller {
        source: Option<Source>,
        edge: Edge,
        area: super::Rect,
    },
    Receiver(PointerReceiver),
}

impl Desktop {
    async fn event(&mut self) -> Option<Frame> {
        match self {
            Self::Controller {
                source: Some(source),
                ..
            } => source.rx.recv().await,
            _ => std::future::pending().await,
        }
    }
}

async fn start(
    state: &Shared,
    mut channel: Channel,
    pair: Pair,
    endpoint: Endpoint,
) -> ResultType<()> {
    let controller = pair.edge.is_some();
    if crate::platform::is_locked() {
        phase(state, "locked");
        while crate::platform::is_locked() {
            sleep(SECOND).await;
        }
        return Ok(());
    }
    let mut desktop = if let Some(edge) = pair.edge {
        let Frame::Screen(area) = timeout(Duration::from_secs(65), channel.read()).await?? else {
            return Err(anyhow!("missing screen"));
        };
        // Wait for the first capability or legacy heartbeat before asking the
        // compositor for input devices. Reconnect needs just one portal grant.
        Desktop::Controller {
            source: None,
            edge,
            area,
        }
    } else {
        let keyboard = state.borrow().store.settings.keyboard;
        let Ok(Ok(receiver)) =
            timeout(Duration::from_secs(60), PointerReceiver::open(keyboard)).await
        else {
            issue(state, "input");
            phase(state, "paused");
            drop(channel);
            return std::future::pending().await;
        };
        channel.send(Frame::Screen(receiver.area)).await?;
        Desktop::Receiver(receiver)
    };
    phase(state, "online");
    state.borrow_mut().view.files = super::files::Files::new(Uuid::new_v4());
    let mut last = Instant::now();
    let mut advertised = None;
    let mut advertised_keys = None;
    let mut peer_ready = false;
    let mut with_keys = false;
    let mut clipboard_tick = interval(Duration::from_millis(35));
    clipboard_tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut checks = interval(Duration::from_millis(450));
    checks.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        let (local, granted) = {
            let model = state.borrow();
            let local = model.store.settings.keyboard;
            (local, model.view.keyboard.active(local))
        };
        if peer_ready {
            match &mut desktop {
                Desktop::Controller { source, edge, area }
                    if source.is_none() || granted != with_keys =>
                {
                    if source.take().is_some() {
                        // A changed grant ends the crossing and discards queued
                        // input. An explicit Leave releases the old chord first.
                        channel.send(Frame::Leave).await?;
                        state.borrow_mut().view.active = false;
                    }
                    *source = Some(Source::start(*edge, *area, granted).map_err(|e| {
                        issue(state, "busy");
                        e
                    })?);
                }
                Desktop::Receiver(dest) if granted != with_keys => {
                    timeout(SECOND, dest.pause()).await??;
                    state.borrow_mut().view.active = false;
                }
                _ => (),
            }
            with_keys = granted;
        }
        if advertised_keys != Some(local) {
            channel.send(keyboard_offer(local)).await?;
            advertised_keys = Some(local);
        }
        let writing = state.borrow().view.files.pending();
        let copying = state.borrow().view.clipboard.pending();
        tokio::select! {
            // Expired leases and interactive input take precedence over bulk data.
            biased;
            _ = checks.tick() => {
                ensure!(last.elapsed() < SILENCE && allowed(controller), "peer unavailable");
                state.borrow_mut().view.files.maintain();
                match &mut desktop {
                    Desktop::Controller { source: None, .. } => {}
                    Desktop::Controller { source: Some(source), .. } => {
                        let status = source.tick(last);
                        let mut model = state.borrow_mut();
                        model.view.active = status == Status::Remote;
                        model.view.files.edge = status == Status::DropZone;
                        model.view.files.choose = status == Status::Files;
                        #[cfg(target_os = "linux")]
                        {
                            model.view.phase = if status == Status::Authorizing { "authorizing" } else { "online" };
                        }
                    }
                    Desktop::Receiver(dest) => {
                        dest.check()?;
                        if state.borrow().view.block_input() {
                            timeout(SECOND, dest.pause()).await??;
                            state.borrow_mut().view.active = false;
                        }
                    }
                }
                ensure!(discovery::links().contains(&endpoint.local), "network changed");
                if crate::platform::is_locked() {
                    phase(state, "locked");
                    return Ok(());
                }
                channel.send(Frame::Alive { files: super::files::allowed() }).await?;
            }
            _ = clipboard_tick.tick() => {
                let sharing = state.borrow().store.settings.clipboard && clipboard::allowed();
                {
                    let view = &mut state.borrow_mut().view;
                    if view.keyboard.prompt.is_some_and(|(_, until)| Instant::now() >= until) {
                        view.keyboard.prompt = None;
                    }
                    view.clipboard.maintain(sharing, &mut view.files);
                    view.clipboard.poll(&mut view.files);
                }
                if advertised != Some(sharing) {
                    channel.send(clipboard::advertise(sharing)).await?;
                    advertised = Some(sharing);
                }
            }
            event = desktop.event() => {
                let Some(frame) = event else {
                    if let Desktop::Controller { source: Some(source), .. } = &mut desktop {
                        if !source.capture_error() {
                            return Ok(());
                        }
                    }
                    phase(state, "paused");
                    issue(state, "input");
                    drop(desktop);
                    drop(channel);
                    return std::future::pending().await;
                };
                if !matches!(frame,Frame::Key{..}) || state.borrow().store.settings.keyboard && with_keys {
                    channel.send(frame).await?;
                }
            }
            frame = channel.read() => {
                let frame = frame?;
                ensure!(last.elapsed() < SILENCE, "stale session");
                peer_ready = true;
                if let Frame::Alive { files } = frame {
                    last = Instant::now();
                    state.borrow_mut().view.files.can_send = files && super::files::allowed();
                } else if let Frame::Clipboard(message) = frame {
                    state.borrow_mut().view.clipboard.inbound(message);
                } else if let Frame::Files(message) = frame {
                    if let super::files::Message::Progress {id,received} = &message {
                        if *id == KEYBOARD_ID {
                            ensure!(*received <= 1, "invalid keyboard offer");
                            state.borrow_mut().view.keyboard.peer = Some(*received == 1);
                            continue;
                        }
                        if id.is_nil() {
                            let view = &mut state.borrow_mut().view;
                            view.clipboard.set_peer(*received == 1, &mut view.files);
                            continue;
                        }
                    }
                    state.borrow_mut().view.files.inbound(message)?;
                    if state.borrow().view.block_input() {
                        if let Desktop::Receiver(dest) = &mut desktop {
                            timeout(SECOND, dest.pause()).await??;
                            state.borrow_mut().view.active = false;
                        }
                    }
                } else if let Desktop::Receiver(dest) = &mut desktop {
                    ensure!(allowed(false), "input disabled");
                    // Approval must be performed locally. A sender cannot use
                    // the shared pointer to accept its own file offer.
                    let blocked = state.borrow().view.block_input();
                    let keyboard = with_keys && state.borrow().store.settings.keyboard;
                    let active = timeout(SECOND, dest.event(frame, blocked, keyboard)).await??;
                    state.borrow_mut().view.active = active;
                } else {
                    return Err(anyhow!("unexpected direction"));
                }
            }
            _ = tokio::task::yield_now(), if copying => {
                let frame = state.borrow_mut().view.clipboard.outbound();
                if let Some(frame) = frame {
                    channel.send(frame).await?;
                }
            }
            _ = tokio::task::yield_now(), if writing => {
                let message = state.borrow_mut().view.files.outbound();
                if let Some(frame) = message {
                    channel.send(frame).await?;
                }
            }
        }
    }
}
