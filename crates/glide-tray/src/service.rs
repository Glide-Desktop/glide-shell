use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, mpsc},
    thread::JoinHandle,
    time::{Duration, Instant},
};

use zbus::{
    OwnedVariant, Type, as_variant,
    fdo::{RequestNameFlags, RequestNameReply},
    names::BusName,
};

use crate::{
    model::{
        Address, HOST_PREFIX, ITEM_INTERFACE, ItemProps, MAX_ALL_REPLY, MAX_ITEMS, MAX_PROPERTY_REPLY, Registry,
        WATCHER_INTERFACE, WATCHER_NAME, WATCHER_PATH, WirePixmaps,
    },
    watcher::{Watcher, lock},
    wire::{ATTENTION_PIXMAP, ICON_PIXMAP, TOOLTIP, ToolTip, Wire},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayItem {
    pub key: String,
    pub address: Address,
    pub props: ItemProps,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrayEvent {
    Item(Box<TrayItem>),
    Removed { key: String },
    ActivateUnsupported { key: String },
    Stopped,
}

pub type Sink = Arc<dyn Fn(TrayEvent) + Send + Sync>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Method {
    Activate(i32, i32, Option<String>),
    SecondaryActivate(i32, i32),
    ContextMenu(i32, i32),
    Scroll(i32, bool),
}

#[derive(Debug)]
pub(crate) enum Request {
    Register(Address, Option<String>),
    External { service: String, added: bool },
    Vanished(String),
    OwnerMoved { name: String, owner: String },
    WatcherOwner(String),
    Changed { sender: String, icon: bool },
    Call { key: String, method: Method },
    Refresh,
    Disconnected,
    Shutdown,
}

#[derive(Debug)]
struct Link {
    tx: mpsc::Sender<Request>,
}

impl Drop for Link {
    fn drop(&mut self) {
        if self.tx.send(Request::Shutdown).is_err() {
            tracing::trace!("the tray worker had already stopped");
        }
    }
}

#[derive(Debug, Clone)]
pub struct TrayHandle {
    link: Arc<Link>,
}

impl TrayHandle {
    fn send(&self, request: Request) {
        if self.link.tx.send(request).is_err() {
            tracing::debug!("the tray worker has stopped");
        }
    }

    fn call(&self, key: &str, method: Method) {
        self.send(Request::Call { key: key.to_string(), method });
    }

    pub fn activate(&self, key: &str, x: i32, y: i32) {
        self.activate_with_token(key, x, y, None);
    }

    pub fn activate_with_token(&self, key: &str, x: i32, y: i32, token: Option<String>) {
        self.call(key, Method::Activate(x, y, token));
    }

    pub fn secondary_activate(&self, key: &str, x: i32, y: i32) {
        self.call(key, Method::SecondaryActivate(x, y));
    }

    pub fn context_menu(&self, key: &str, x: i32, y: i32) {
        self.call(key, Method::ContextMenu(x, y));
    }

    pub fn scroll(&self, key: &str, delta: i32, vertical: bool) {
        self.call(key, Method::Scroll(delta, vertical));
    }

    pub fn refresh(&self) {
        self.send(Request::Refresh);
    }

    pub fn shutdown(&self) {
        self.send(Request::Shutdown);
    }
}

const SIGNAL_RULES: [&str; 3] = [
    "type='signal',sender='org.freedesktop.DBus',interface='org.freedesktop.DBus',member='NameOwnerChanged'",
    "type='signal',interface='org.kde.StatusNotifierItem'",
    "type='signal',interface='org.kde.StatusNotifierWatcher'",
];

const METHOD_TIMEOUT: Duration = Duration::from_secs(3);
const FIRST_BACKOFF: Duration = Duration::from_secs(5);
const MAX_BACKOFF: Duration = Duration::from_mins(2);
const RETRY_FIRST: Duration = Duration::from_secs(1);
const MAX_RETRIES: u32 = 10;
const MAX_PENDING: usize = 64;
const COALESCE: Duration = Duration::from_millis(40);
const MAX_BATCH: Duration = Duration::from_millis(200);
const PROPERTIES_INTERFACE: &str = "org.freedesktop.DBus.Properties";
const PROPERTY_NAMES: [&str; 11] = [
    "Id",
    "Title",
    "Status",
    "IconName",
    "IconPixmap",
    "AttentionIconName",
    "AttentionIconPixmap",
    "IconThemePath",
    "ToolTip",
    "Menu",
    "ItemIsMenu",
];

pub fn start(sink: Sink) -> anyhow::Result<TrayHandle> {
    launch(None, sink)
}

pub fn start_on(address: &str, sink: Sink) -> anyhow::Result<TrayHandle> {
    launch(Some(address), sink)
}

fn launch(address: Option<&str>, sink: Sink) -> anyhow::Result<TrayHandle> {
    let (tx, rx) = mpsc::channel();
    let worker = Worker::connect(address, sink, tx.clone())?;
    std::thread::Builder::new().name("glide-tray".into()).spawn(move || worker.run(&rx))?;
    Ok(TrayHandle { link: Arc::new(Link { tx }) })
}

fn watcher_owner(connection: &glide_bus::Connection) -> Option<String> {
    let bus = glide_bus::fdo::DBusProxy::new(connection).ok()?;
    let owner = bus.get_name_owner(BusName::try_from(WATCHER_NAME).ok()?).ok()?;
    Some(owner.to_string())
}

fn trusted(sender: Option<&str>, interface: Option<&str>, watcher: Option<&str>, unique: &str) -> bool {
    match interface {
        Some("org.freedesktop.DBus") => sender == Some("org.freedesktop.DBus"),
        Some(WATCHER_INTERFACE) => sender.is_some() && sender == watcher && sender != Some(unique),
        _ => true,
    }
}

fn listen(
    messages: glide_bus::MessageIterator, connection: &glide_bus::Connection, tx: &mpsc::Sender<Request>, unique: &str,
) {
    forward_signals(messages, connection, tx, unique);
    if tx.send(Request::Disconnected).is_err() {
        tracing::trace!("the tray worker ended before its signal listener");
    }
}

fn forward_signals(
    messages: glide_bus::MessageIterator, connection: &glide_bus::Connection, tx: &mpsc::Sender<Request>, unique: &str,
) {
    let mut watcher = watcher_owner(connection);
    for message in messages {
        let Ok(message) = message else {
            if connection.inner().is_closed() {
                return;
            }
            continue;
        };
        let header = message.header();
        if header.message_type() != zbus::message::Type::Signal {
            continue;
        }
        let interface = header.interface().map(|i| i.as_str().to_string());
        let member = header.member().map(|m| m.as_str().to_string());
        let sender = header.sender().map(|s| s.as_str().to_string());
        if !trusted(sender.as_deref(), interface.as_deref(), watcher.as_deref(), unique) {
            continue;
        }
        let request = match (interface.as_deref(), member.as_deref()) {
            (Some("org.freedesktop.DBus"), Some("NameOwnerChanged")) => {
                let Ok((name, _old, new)) = message.body().deserialize::<(String, String, String)>() else {
                    continue;
                };
                if name == WATCHER_NAME {
                    watcher = (!new.is_empty()).then(|| new.clone());
                    Request::WatcherOwner(new)
                } else if new.is_empty() {
                    Request::Vanished(name)
                } else if !name.starts_with(':') {
                    Request::OwnerMoved { name, owner: new }
                } else {
                    continue;
                }
            }
            (Some(ITEM_INTERFACE), member) => match sender {
                Some(sender) => Request::Changed { sender, icon: icon_signal(member) },
                None => continue,
            },
            (
                Some(WATCHER_INTERFACE),
                Some(member @ ("StatusNotifierItemRegistered" | "StatusNotifierItemUnregistered")),
            ) => {
                let Ok(service) = message.body().deserialize::<String>() else {
                    continue;
                };
                Request::External { service, added: member == "StatusNotifierItemRegistered" }
            }
            _ => continue,
        };
        if tx.send(request).is_err() {
            return;
        }
    }
}

fn icon_signal(member: Option<&str>) -> bool {
    matches!(member, Some("NewIcon" | "NewAttentionIcon" | "NewOverlayIcon"))
}

fn collect_batch(
    first: Request, rx: &mpsc::Receiver<Request>, quiet: Duration, limit: Duration,
) -> (BTreeMap<String, bool>, Vec<Request>) {
    let deadline = Instant::now() + limit;
    let mut changed = BTreeMap::new();
    let mut pending = Vec::new();
    let mut next = Some(first);
    while let Some(request) = next.take() {
        match request {
            Request::Changed { sender, icon } => {
                *changed.entry(sender).or_insert(false) |= icon;
            }
            other => {
                pending.push(other);
                break;
            }
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        next = rx.recv_timeout(quiet.min(remaining)).ok();
    }
    (changed, pending)
}

fn next_backoff(previous: Option<Duration>) -> Duration {
    previous.map_or(FIRST_BACKOFF, |previous| previous.saturating_mul(2).clamp(FIRST_BACKOFF, MAX_BACKOFF))
}

fn gone(err: &zbus::Error) -> bool {
    match err {
        zbus::Error::MethodError(name, _, _) => matches!(
            name.as_str(),
            "org.freedesktop.DBus.Error.ServiceUnknown" | "org.freedesktop.DBus.Error.NameHasNoOwner"
        ),
        zbus::Error::FDO(fdo) => {
            matches!(**fdo, zbus::fdo::Error::ServiceUnknown(_) | zbus::fdo::Error::NameHasNoOwner(_))
        }
        _ => false,
    }
}

fn unexported(err: &zbus::Error) -> bool {
    const MISSING: [&str; 4] = [
        "org.freedesktop.DBus.Error.UnknownObject",
        "org.freedesktop.DBus.Error.UnknownMethod",
        "org.freedesktop.DBus.Error.UnknownInterface",
        "org.freedesktop.DBus.Error.InvalidArgs",
    ];
    match err {
        zbus::Error::MethodError(name, _, _) => MISSING.contains(&name.as_str()),
        zbus::Error::FDO(fdo) => matches!(
            **fdo,
            zbus::fdo::Error::UnknownObject(_)
                | zbus::fdo::Error::UnknownMethod(_)
                | zbus::fdo::Error::UnknownInterface(_)
                | zbus::fdo::Error::InvalidArgs(_)
        ),
        _ => false,
    }
}

fn unimplemented(err: &zbus::Error) -> bool {
    match err {
        zbus::Error::MethodError(name, _, _) => name.as_str() == "org.freedesktop.DBus.Error.UnknownMethod",
        zbus::Error::FDO(fdo) => matches!(**fdo, zbus::fdo::Error::UnknownMethod(_)),
        _ => false,
    }
}

fn stalls(err: &zbus::Error) -> bool {
    match err {
        zbus::Error::InputOutput(io) => io.kind() == std::io::ErrorKind::TimedOut,
        zbus::Error::MethodError(name, _, _) => matches!(
            name.as_str(),
            "org.freedesktop.DBus.Error.NoReply"
                | "org.freedesktop.DBus.Error.Timeout"
                | "org.freedesktop.DBus.Error.TimedOut"
        ),
        zbus::Error::FDO(fdo) => {
            matches!(**fdo, zbus::fdo::Error::NoReply(_) | zbus::fdo::Error::Timeout(_) | zbus::fdo::Error::TimedOut(_))
        }
        _ => false,
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Stall {
    until: Option<Instant>,
    backoff: Option<Duration>,
}

impl Stall {
    fn active(&self, now: Instant) -> bool {
        self.until.is_some_and(|until| now < until)
    }

    fn record(&mut self, err: &zbus::Error, now: Instant) {
        if stalls(err) {
            let backoff = next_backoff(self.backoff);
            self.backoff = Some(backoff);
            self.until = Some(now + backoff);
        }
    }

    fn clear(&mut self) {
        *self = Self::default();
    }
}

fn soft_delay(attempt: u32) -> Duration {
    let factor = 1u32.checked_shl(attempt).unwrap_or(u32::MAX);
    RETRY_FIRST.saturating_mul(factor).min(MAX_BACKOFF)
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Owed {
    at: Option<Instant>,
    attempts: u32,
}

impl Owed {
    fn fail(&mut self, stall: &Stall, now: Instant) {
        self.attempts = self.attempts.saturating_add(1);
        self.at = (self.attempts <= MAX_RETRIES)
            .then(|| stall.until.filter(|until| *until > now).unwrap_or_else(|| now + soft_delay(self.attempts - 1)));
    }

    fn defer(&mut self, until: Instant) {
        self.at.get_or_insert(until);
    }

    fn clear(&mut self) {
        *self = Self::default();
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Plan {
    due: Vec<usize>,
    next: Option<Instant>,
}

fn plan(now: Instant, deadlines: impl IntoIterator<Item = Option<Instant>>) -> Plan {
    let mut plan = Plan::default();
    for (index, deadline) in deadlines.into_iter().enumerate() {
        let Some(deadline) = deadline else {
            continue;
        };
        if deadline <= now {
            plan.due.push(index);
        } else {
            plan.next = Some(plan.next.map_or(deadline, |next| next.min(deadline)));
        }
    }
    plan
}

struct Pending {
    address: Address,
    owner: String,
    stall: Stall,
    owed: Owed,
}

fn wake_after(now: Instant, deadlines: impl IntoIterator<Item = Option<Instant>>) -> Option<Duration> {
    deadlines.into_iter().flatten().min().map(|next| next.saturating_duration_since(now))
}

fn remember(pending: &mut Vec<Pending>, entry: Pending) -> Option<Pending> {
    pending.retain(|p| p.address != entry.address);
    let evicted = (pending.len() >= MAX_PENDING).then(|| pending.remove(0));
    pending.push(entry);
    evicted
}

struct Tracked {
    address: Address,
    owner: String,
    props: ItemProps,
    stall: Stall,
    owed: Owed,
    icon_owed: bool,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Attach {
    at: Option<Instant>,
    backoff: Option<Duration>,
}

impl Attach {
    fn fail(&mut self, now: Instant) {
        let backoff = next_backoff(self.backoff);
        self.backoff = Some(backoff);
        self.at = Some(now + backoff);
    }

    fn clear(&mut self) {
        *self = Self::default();
    }
}

impl Tracked {
    fn event(&self) -> TrayEvent {
        TrayEvent::Item(Box::new(TrayItem {
            key: self.address.key(),
            address: self.address.clone(),
            props: self.props.clone(),
        }))
    }
}

struct Worker {
    connection: glide_bus::Connection,
    sink: Sink,
    registry: Arc<Mutex<Registry>>,
    host: String,
    unique: String,
    watcher: bool,
    joined: bool,
    attach: Attach,
    items: Vec<Tracked>,
    pending: Vec<Pending>,
    signals: Option<JoinHandle<()>>,
}

impl Worker {
    fn connect(address: Option<&str>, sink: Sink, tx: mpsc::Sender<Request>) -> anyhow::Result<Self> {
        let builder = match address {
            Some(address) => glide_bus::connection::Builder::address(address)?,
            None => glide_bus::connection::Builder::session()?,
        };
        let connection = builder.method_timeout(METHOD_TIMEOUT).build()?;
        let unique = connection.unique_name().map(ToString::to_string).unwrap_or_default();
        let registry = Arc::new(Mutex::new(Registry::default()));
        connection.object_server().at(WATCHER_PATH, Watcher { registry: registry.clone(), tx: tx.clone() })?;
        let host = format!("{HOST_PREFIX}-{}", std::process::id());
        lock(&registry).add_host(&host);
        if let Err(err) = connection.request_name(host.as_str()) {
            tracing::debug!("could not own {host}: {err}");
        }
        let messages = glide_bus::MessageIterator::from(&connection);
        let bus = glide_bus::fdo::DBusProxy::new(&connection)?;
        for rule in SIGNAL_RULES {
            if let Ok(rule) = zbus::MatchRule::try_from(rule)
                && let Err(err) = bus.add_match_rule(rule)
            {
                tracing::debug!("tray signal match failed: {err}");
            }
        }
        let signals = {
            let connection = connection.clone();
            let unique = unique.clone();
            std::thread::Builder::new()
                .name("glide-tray-signals".into())
                .spawn(move || listen(messages, &connection, &tx, &unique))?
        };
        Ok(Self {
            connection,
            sink,
            registry,
            host,
            unique,
            watcher: false,
            joined: false,
            attach: Attach { at: Some(Instant::now()), backoff: None },
            items: Vec::new(),
            pending: Vec::new(),
            signals: Some(signals),
        })
    }

    fn run(mut self, rx: &mpsc::Receiver<Request>) {
        let mut lost = false;
        loop {
            self.retry_due();
            let first = match self.next_wake(Instant::now()) {
                Some(wait) => match rx.recv_timeout(wait) {
                    Ok(request) => request,
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                },
                None => match rx.recv() {
                    Ok(request) => request,
                    Err(_) => break,
                },
            };
            let (changed, pending) = collect_batch(first, rx, COALESCE, MAX_BATCH);
            for (sender, icon) in changed {
                self.refresh_owner(&sender, icon);
            }
            let mut stop = false;
            for request in pending {
                match request {
                    Request::Shutdown => stop = true,
                    Request::Disconnected => {
                        tracing::warn!("the system tray lost its bus connection");
                        lost = true;
                        stop = true;
                    }
                    request => self.handle(request),
                }
                if stop {
                    break;
                }
            }
            if stop {
                break;
            }
        }
        let sink = self.sink.clone();
        self.shutdown();
        if lost {
            sink(TrayEvent::Stopped);
        }
    }

    fn next_wake(&self, now: Instant) -> Option<Duration> {
        let owed = self.pending.iter().map(|p| p.owed.at).chain(self.items.iter().map(|t| t.owed.at));
        wake_after(now, owed.chain(std::iter::once(self.attach.at)))
    }

    fn attached(&self) -> bool {
        self.watcher || self.joined
    }

    fn attach(&mut self) {
        if self.attached() || self.claim() || self.join() {
            self.attach.clear();
        } else {
            self.attach.fail(Instant::now());
            tracing::debug!(retry_in = ?self.attach.backoff, "neither serving nor joining a tray watcher");
        }
    }

    fn retry_due(&mut self) {
        let now = Instant::now();
        if self.attach.at.is_some_and(|at| at <= now) {
            self.attach();
        }
        let waiting: Vec<Address> = plan(now, self.pending.iter().map(|p| p.owed.at))
            .due
            .into_iter()
            .map(|index| self.pending[index].address.clone())
            .collect();
        for address in waiting {
            self.register(address, None);
        }
        let owed: Vec<Address> = plan(now, self.items.iter().map(|t| t.owed.at))
            .due
            .into_iter()
            .map(|index| self.items[index].address.clone())
            .collect();
        for address in owed {
            if let Some(index) = self.items.iter().position(|t| t.address == address) {
                self.refresh_now(index);
            }
        }
        let floor = Instant::now() + RETRY_FIRST;
        for owed in self.pending.iter_mut().map(|p| &mut p.owed).chain(self.items.iter_mut().map(|t| &mut t.owed)) {
            if owed.at.is_some_and(|at| at <= now) {
                owed.at = Some(floor);
            }
        }
    }

    fn shutdown(mut self) {
        self.forget(|_| true);
        self.pending.clear();
        lock(&self.registry).vanish(&self.host);
        if self.watcher {
            self.watcher = false;
            if let Err(err) = self.connection.emit_signal(
                None::<BusName<'_>>,
                WATCHER_PATH,
                WATCHER_INTERFACE,
                "StatusNotifierHostUnregistered",
                &(),
            ) {
                tracing::debug!("tray signal StatusNotifierHostUnregistered failed: {err}");
            }
            if let Err(err) = self.connection.release_name(WATCHER_NAME) {
                tracing::debug!("could not release {WATCHER_NAME}: {err}");
            }
        }
        if let Err(err) = self.connection.object_server().remove::<Watcher, _>(WATCHER_PATH) {
            tracing::debug!("could not unserve the watcher: {err}");
        }
        if let Err(err) = self.connection.release_name(self.host.as_str()) {
            tracing::debug!("could not release {}: {err}", self.host);
        }
        tracing::info!("the system tray stopped");
        let Self { connection, signals, .. } = self;
        if let Err(err) = connection.close() {
            tracing::debug!("closing the tray connection failed: {err}");
        }
        if let Some(signals) = signals
            && signals.join().is_err()
        {
            tracing::debug!("the tray signal listener panicked");
        }
    }

    fn handle(&mut self, request: Request) {
        match request {
            Request::Register(address, sender) => self.register(address, sender.as_deref()),
            Request::External { service, added } => {
                if self.watcher {
                    return;
                }
                let Some(address) = Address::parse(&service, None) else {
                    return;
                };
                if added {
                    self.register(address, None);
                } else {
                    self.pending.retain(|p| p.address != address);
                    self.forget(|tracked| tracked.address == address);
                }
            }
            Request::Vanished(name) => {
                if self.watcher {
                    let gone = lock(&self.registry).vanish(&name);
                    for address in gone {
                        self.emit("StatusNotifierItemUnregistered", &address.key());
                    }
                }
                self.pending.retain(|p| p.owner != name && p.address.bus != name);
                self.forget(|tracked| tracked.owner == name || tracked.address.bus == name);
            }
            Request::OwnerMoved { name, owner } => self.owner_moved(&name, &owner),
            Request::WatcherOwner(owner) => {
                if self.watcher || owner == self.unique {
                    return;
                }
                self.joined = false;
                self.attach.clear();
                self.attach();
            }
            Request::Changed { sender, icon } => self.refresh_owner(&sender, icon),
            Request::Call { key, method } => self.call(&key, method),
            Request::Refresh => {
                for tracked in &self.items {
                    (self.sink)(tracked.event());
                }
            }
            Request::Disconnected | Request::Shutdown => {}
        }
    }

    fn owner_moved(&mut self, name: &str, owner: &str) {
        let mut moved = false;
        let entries = self.items.iter_mut().map(|t| (&t.address, &mut t.owner));
        for (address, current) in entries.chain(self.pending.iter_mut().map(|p| (&p.address, &mut p.owner))) {
            if address.bus == name && current.as_str() != owner {
                owner.clone_into(current);
                moved = true;
            }
        }
        if moved {
            self.refresh_owner(owner, false);
        }
    }

    fn emit(&self, member: &str, body: &str) {
        let sent = self.connection.emit_signal(None::<BusName<'_>>, WATCHER_PATH, WATCHER_INTERFACE, member, &(body,));
        if let Err(err) = sent {
            tracing::debug!("tray signal {member} failed: {err}");
        }
    }

    fn claim(&mut self) -> bool {
        let reply = self.connection.request_name_with_flags(WATCHER_NAME, RequestNameFlags::DO_NOT_QUEUE);
        match reply {
            Ok(RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner) => {
                self.watcher = true;
                {
                    let mut registry = lock(&self.registry);
                    registry.add_host(&self.host);
                    for tracked in &self.items {
                        registry.add_item(tracked.address.clone());
                    }
                }
                let _ = self.connection.emit_signal(
                    None::<BusName<'_>>,
                    WATCHER_PATH,
                    WATCHER_INTERFACE,
                    "StatusNotifierHostRegistered",
                    &(),
                );
                tracing::info!("serving {WATCHER_NAME}");
                true
            }
            Ok(reply) => {
                tracing::debug!(?reply, "{WATCHER_NAME} is owned elsewhere");
                false
            }
            Err(err) => {
                tracing::info!("{WATCHER_NAME} is owned elsewhere ({err}); acting as a host");
                false
            }
        }
    }

    fn join(&mut self) -> bool {
        let registered: zbus::Result<()> = self
            .connection
            .call_method(
                Some(WATCHER_NAME),
                WATCHER_PATH,
                Some(WATCHER_INTERFACE),
                "RegisterStatusNotifierHost",
                &(self.host.as_str(),),
            )
            .map(|_| ());
        if let Err(err) = registered {
            tracing::warn!("could not register as a tray host: {err}");
            return false;
        }
        self.joined = true;
        let items = self
            .get(WATCHER_NAME, WATCHER_PATH, WATCHER_INTERFACE, "RegisteredStatusNotifierItems")
            .ok()
            .and_then(|value| Vec::<String>::try_from(value).ok())
            .unwrap_or_default();
        tracing::info!(count = items.len(), "joined the existing tray watcher");
        for service in items {
            if let Some(address) = Address::parse(&service, None) {
                self.register(address, None);
            }
        }
        true
    }

    fn owner_of(&self, bus: &str, sender: Option<&str>) -> String {
        if bus.starts_with(':') {
            return bus.to_string();
        }
        if let Some(sender) = sender.filter(|sender| sender.starts_with(':')) {
            return sender.to_string();
        }
        glide_bus::fdo::DBusProxy::new(&self.connection)
            .ok()
            .and_then(|proxy| {
                let name = BusName::try_from(bus).ok()?;
                proxy.get_name_owner(name).ok()
            })
            .map_or_else(|| bus.to_string(), |owner| owner.to_string())
    }

    fn register(&mut self, address: Address, sender: Option<&str>) {
        if let Some(index) = self.items.iter().position(|t| t.address == address) {
            self.refresh(index);
            return;
        }
        if self.items.len() >= MAX_ITEMS {
            tracing::debug!(key = %address.key(), "the tray is full; ignoring another item");
            self.pending.retain(|p| p.address != address);
            self.unlist(&address);
            return;
        }
        let now = Instant::now();
        let (owner, mut stall, mut owed) = match self.pending.iter().position(|p| p.address == address) {
            Some(index) if self.pending[index].stall.active(now) => return,
            Some(index) => {
                let waiting = self.pending.remove(index);
                (waiting.owner, waiting.stall, waiting.owed)
            }
            None => (self.owner_of(&address.bus, sender), Stall::default(), Owed::default()),
        };
        match self.fetch(&address) {
            Ok(props) => {
                tracing::info!(key = %address.key(), id = %props.id, "tray item registered");
                self.list(&address);
                let tracked =
                    Tracked { address, owner, props, stall: Stall::default(), owed: Owed::default(), icon_owed: false };
                (self.sink)(tracked.event());
                self.items.push(tracked);
            }
            Err(err) if gone(&err) => {
                tracing::debug!(key = %address.key(), "tray item registered a bus name nobody owns: {err}");
                self.unlist(&address);
            }
            Err(err) => {
                tracing::debug!(key = %address.key(), "tray item has no readable properties yet: {err}");
                let now = Instant::now();
                stall.record(&err, now);
                owed.fail(&stall, now);
                if owed.at.is_none() {
                    self.unlist(&address);
                }
                if let Some(evicted) = remember(&mut self.pending, Pending { address, owner, stall, owed }) {
                    self.unlist(&evicted.address);
                }
            }
        }
    }

    fn list(&self, address: &Address) {
        if self.watcher && lock(&self.registry).add_item(address.clone()) {
            self.emit("StatusNotifierItemRegistered", &address.key());
        }
    }

    fn unlist(&mut self, address: &Address) {
        if self.watcher && lock(&self.registry).remove_item(address) {
            self.emit("StatusNotifierItemUnregistered", &address.key());
        }
    }

    fn forget(&mut self, gone: impl Fn(&Tracked) -> bool) {
        let (removed, kept): (Vec<Tracked>, Vec<Tracked>) = std::mem::take(&mut self.items).into_iter().partition(gone);
        self.items = kept;
        for tracked in removed {
            let key = tracked.address.key();
            tracing::info!(%key, "tray item removed");
            if self.watcher && lock(&self.registry).remove_item(&tracked.address) {
                self.emit("StatusNotifierItemUnregistered", &key);
            }
            (self.sink)(TrayEvent::Removed { key });
        }
    }

    fn refresh_owner(&mut self, sender: &str, icon: bool) {
        for index in (0..self.items.len()).rev() {
            let tracked = &mut self.items[index];
            if tracked.owner == sender || tracked.address.bus == sender {
                tracked.icon_owed |= icon;
                self.refresh(index);
            }
        }
        let waiting: Vec<Address> = self
            .pending
            .iter()
            .filter(|p| p.owner == sender || p.address.bus == sender)
            .map(|p| p.address.clone())
            .collect();
        for address in waiting {
            self.register(address, None);
        }
    }

    fn refresh(&mut self, index: usize) {
        let tracked = &mut self.items[index];
        if tracked.stall.active(Instant::now()) {
            if let Some(until) = tracked.stall.until {
                tracked.owed.defer(until);
            }
            return;
        }
        self.refresh_now(index);
    }

    fn refresh_now(&mut self, index: usize) {
        let fetched = self.fetch(&self.items[index].address);
        let tracked = &mut self.items[index];
        match fetched {
            Ok(props) => {
                tracked.stall.clear();
                tracked.owed.clear();
                let icon = std::mem::take(&mut tracked.icon_owed);
                if icon || props != tracked.props {
                    tracked.props = props;
                    (self.sink)(tracked.event());
                }
            }
            Err(err) if gone(&err) || unexported(&err) => {
                let address = tracked.address.clone();
                tracing::debug!(key = %address.key(), "tray item lost its owner or its object: {err}");
                self.forget(|tracked| tracked.address == address);
            }
            Err(err) => {
                let now = Instant::now();
                tracked.stall.record(&err, now);
                tracked.owed.fail(&tracked.stall, now);
                let key = tracked.address.key();
                tracing::debug!(%key, "tray item refresh failed: {err}");
            }
        }
    }

    fn get(&self, bus: &str, path: &str, interface: &str, name: &str) -> zbus::Result<OwnedVariant> {
        self.connection
            .call_method(Some(bus), path, Some(PROPERTIES_INTERFACE), "Get", &(interface, name))
            .and_then(|reply| reply.body().deserialize())
    }

    fn fetch(&self, address: &Address) -> zbus::Result<ItemProps> {
        let all = self
            .connection
            .call_method(
                Some(address.bus.as_str()),
                address.path.as_str(),
                Some(PROPERTIES_INTERFACE),
                "GetAll",
                &(ITEM_INTERFACE,),
            )
            .and_then(|reply| read_all(&reply.body(), MAX_ALL_REPLY));
        let fallback = match all {
            Ok(Ok(wire)) => return Ok(wire.into_props()),
            Ok(Err(size)) => {
                tracing::debug!(key = %address.key(), size, "tray item sent an oversized property reply");
                zbus::Error::Failure(format!("the property reply is {size} bytes"))
            }
            Err(err) if get_all_unsupported(&err) => err,
            Err(err) => return Err(err),
        };
        let wire = self.fetch_each(address);
        if wire.is_empty() { Err(fallback) } else { Ok(wire.into_props()) }
    }

    fn fetch_each(&self, address: &Address) -> Wire {
        let mut wire = Wire::default();
        for name in PROPERTY_NAMES {
            let reply = self.connection.call_method(
                Some(address.bus.as_str()),
                address.path.as_str(),
                Some(PROPERTIES_INTERFACE),
                "Get",
                &(ITEM_INTERFACE, name),
            );
            let reply = match reply {
                Ok(reply) => reply,
                Err(zbus::Error::InputOutput(err)) if err.kind() == std::io::ErrorKind::TimedOut => break,
                Err(_) => continue,
            };
            if let Err(size) = read_property(&mut wire, name, &reply.body(), MAX_PROPERTY_REPLY) {
                tracing::debug!(key = %address.key(), name, size, "tray item sent an oversized property");
            }
        }
        wire
    }

    fn call(&self, key: &str, method: Method) {
        let Some(tracked) = self.items.iter().find(|t| t.address.key() == key) else {
            return;
        };
        let method = match method {
            Method::Activate(x, y, token) => {
                self.activate(&tracked.address, x, y, token);
                return;
            }
            method => method,
        };
        let proxy = match item_proxy(&self.connection, &tracked.address) {
            Ok(proxy) => proxy,
            Err(err) => {
                tracing::debug!(key, "tray proxy failed: {err}");
                return;
            }
        };
        let sent = match method {
            Method::Activate(..) => return,
            Method::SecondaryActivate(x, y) => proxy.call_noreply("SecondaryActivate", &(x, y)),
            Method::ContextMenu(x, y) => proxy.call_noreply("ContextMenu", &(x, y)),
            Method::Scroll(delta, vertical) => {
                let orientation = if vertical { "vertical" } else { "horizontal" };
                proxy.call_noreply("Scroll", &(delta, orientation))
            }
        };
        if let Err(err) = sent {
            tracing::debug!(key, ?method, "tray call failed: {err}");
        }
    }

    fn activate(&self, address: &Address, x: i32, y: i32, token: Option<String>) {
        let connection = self.connection.clone();
        let sink = self.sink.clone();
        let target = address.clone();
        let spawned = std::thread::Builder::new().name("glide-tray-activate".into()).spawn(move || {
            let address = target;
            let key = address.key();
            let proxy = match item_proxy(&connection, &address) {
                Ok(proxy) => proxy,
                Err(err) => {
                    tracing::debug!(key, "tray proxy failed: {err}");
                    return;
                }
            };
            if let Some(token) = token
                && let Err(err) = proxy.call_noreply("ProvideXdgActivationToken", &(token,))
            {
                tracing::debug!(key, "handing the tray item an activation token failed: {err}");
            }
            match proxy.call_method("Activate", &(x, y)) {
                Ok(_) => {}
                Err(err) if unimplemented(&err) => {
                    tracing::debug!(key, "the tray item does not implement Activate");
                    sink(TrayEvent::ActivateUnsupported { key });
                }
                Err(err) => tracing::debug!(key, "tray activation failed: {err}"),
            }
        });
        if let Err(err) = spawned {
            tracing::debug!(key = %address.key(), "could not start a tray activation: {err}");
        }
    }
}

fn item_proxy<'a>(connection: &glide_bus::Connection, address: &'a Address) -> zbus::Result<glide_bus::Proxy<'a>> {
    glide_bus::proxy::Builder::<glide_bus::Proxy<'_>>::new(connection)
        .destination(address.bus.as_str())
        .and_then(|b| b.path(address.path.as_str()))
        .and_then(|b| b.interface(ITEM_INTERFACE))
        .map(|b| b.cache_properties(zbus::proxy::CacheProperties::No))
        .and_then(glide_bus::proxy::Builder::build)
}

fn read_all(body: &zbus::message::Body, cap: usize) -> zbus::Result<Result<Wire, usize>> {
    let size = body.data().len();
    if size > cap {
        return Ok(Err(size));
    }
    body.deserialize::<Wire>().map(Ok)
}

fn read_property(wire: &mut Wire, name: &str, body: &zbus::message::Body, cap: usize) -> Result<(), usize> {
    let size = body.data().len();
    if size > cap {
        return Err(size);
    }
    match name {
        ICON_PIXMAP => wire.icon = typed_variant::<WirePixmaps>(body).unwrap_or_default(),
        ATTENTION_PIXMAP => wire.attention = typed_variant::<WirePixmaps>(body).unwrap_or_default(),
        TOOLTIP => wire.tooltip = typed_variant::<ToolTip>(body),
        _ => {
            if let Ok(value) = body.deserialize::<OwnedVariant>() {
                wire.light.insert(name.to_string(), value);
            }
        }
    }
    Ok(())
}

fn typed_variant<T>(body: &zbus::message::Body) -> Option<T>
where
    T: Type + serde::de::DeserializeOwned,
{
    body.deserialize::<as_variant::Deserialize<'_, T>>().ok().map(|variant| variant.0)
}

fn get_all_unsupported(err: &zbus::Error) -> bool {
    const UNSUPPORTED: [&str; 5] = [
        "org.freedesktop.DBus.Error.UnknownMethod",
        "org.freedesktop.DBus.Error.NotSupported",
        "org.freedesktop.DBus.Error.UnknownInterface",
        "org.freedesktop.DBus.Error.UnknownProperty",
        "org.freedesktop.DBus.Error.InvalidArgs",
    ];
    match err {
        zbus::Error::MethodError(name, _, _) => UNSUPPORTED.contains(&name.as_str()),
        zbus::Error::FDO(fdo) => matches!(
            **fdo,
            zbus::fdo::Error::UnknownMethod(_)
                | zbus::fdo::Error::NotSupported(_)
                | zbus::fdo::Error::UnknownInterface(_)
                | zbus::fdo::Error::UnknownProperty(_)
                | zbus::fdo::Error::InvalidArgs(_)
        ),
        zbus::Error::IncorrectType
        | zbus::Error::SignatureMismatch(..)
        | zbus::Error::OutOfBounds
        | zbus::Error::ExcessData
        | zbus::Error::Utf8(_)
        | zbus::Error::PaddingNot0(_)
        | zbus::Error::UnknownFd => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bus_and_watcher_signals_count_only_from_their_real_senders() {
        let bus = Some("org.freedesktop.DBus");
        let dbus = Some("org.freedesktop.DBus");
        assert!(trusted(bus, dbus, None, ":1.5"));
        assert!(!trusted(Some(":1.66"), dbus, None, ":1.5"), "a forged NameOwnerChanged is ignored");
        let watcher = Some(WATCHER_INTERFACE);
        assert!(trusted(Some(":1.7"), watcher, Some(":1.7"), ":1.5"));
        assert!(!trusted(Some(":1.66"), watcher, Some(":1.7"), ":1.5"), "only the watcher announces items");
        assert!(!trusted(Some(":1.5"), watcher, Some(":1.5"), ":1.5"), "our own announcements are not news");
        assert!(!trusted(Some(":1.7"), watcher, None, ":1.5"));
        assert!(trusted(Some(":1.40"), Some(ITEM_INTERFACE), None, ":1.5"), "items speak for themselves");
    }

    #[test]
    fn only_an_unsupported_get_all_falls_back_to_single_gets() {
        let unsupported = zbus::Error::from(zbus::fdo::Error::UnknownMethod("GetAll".into()));
        assert!(get_all_unsupported(&unsupported));
        let no_reply = zbus::Error::from(zbus::fdo::Error::NoReply("hung".into()));
        assert!(!get_all_unsupported(&no_reply));
        let timeout = zbus::Error::from(std::io::Error::from(std::io::ErrorKind::TimedOut));
        assert!(!get_all_unsupported(&timeout));
        let gone = zbus::Error::from(zbus::fdo::Error::ServiceUnknown("gone".into()));
        assert!(!get_all_unsupported(&gone));
    }

    #[test]
    fn backoff_starts_at_five_seconds_doubles_and_caps_at_two_minutes() {
        assert_eq!(next_backoff(None), Duration::from_secs(5));
        assert_eq!(next_backoff(Some(Duration::from_secs(5))), Duration::from_secs(10));
        assert_eq!(next_backoff(Some(Duration::from_secs(80))), Duration::from_mins(2));
        assert_eq!(next_backoff(Some(Duration::from_mins(2))), Duration::from_mins(2));
        assert_eq!(next_backoff(Some(Duration::MAX)), Duration::from_mins(2));
    }

    #[test]
    fn only_hangs_stall_an_item_and_success_resets_the_backoff() {
        let now = Instant::now();
        let mut stall = Stall::default();
        assert!(!stall.active(now));
        stall.record(&zbus::Error::from(zbus::fdo::Error::ServiceUnknown("gone".into())), now);
        assert!(!stall.active(now));
        let timeout = zbus::Error::from(std::io::Error::from(std::io::ErrorKind::TimedOut));
        stall.record(&timeout, now);
        assert!(stall.active(now + Duration::from_secs(4)));
        assert!(!stall.active(now + Duration::from_secs(5)));
        stall.record(&zbus::Error::from(zbus::fdo::Error::NoReply("hung".into())), now);
        assert!(stall.active(now + Duration::from_secs(9)));
        assert!(!stall.active(now + Duration::from_secs(10)));
        stall.clear();
        assert!(!stall.active(now));
        stall.record(&timeout, now);
        assert_eq!(stall.backoff, Some(Duration::from_secs(5)));
    }

    fn message_with<B: serde::Serialize + zbus::DynamicType>(body: &B) -> zbus::Message {
        zbus::Message::signal("/item", "org.example.Item", "Props").build(body).expect("builds")
    }

    #[test]
    fn a_get_all_reply_over_its_cap_is_not_decoded_and_reports_its_size() {
        let dict: std::collections::HashMap<String, zbus::Variant<'_>> =
            [("Id".to_string(), zbus::Variant::from("app"))].into();
        let message = message_with(&dict);
        let body = message.body();
        let size = body.data().len();
        assert!(matches!(read_all(&body, size - 1), Ok(Err(reported)) if reported == size));
        let Ok(Ok(wire)) = read_all(&body, size) else {
            panic!("a reply exactly at the cap is decoded");
        };
        assert!(wire.light.contains_key("Id"));
    }

    #[test]
    fn an_oversized_single_property_is_skipped_and_the_others_are_kept() {
        let pixmaps = zbus::Variant::from(vec![(1i32, 1i32, vec![0u8; 4])]);
        let message = message_with(&pixmaps);
        let body = message.body();
        let size = body.data().len();
        let mut wire = Wire::default();
        assert_eq!(read_property(&mut wire, ICON_PIXMAP, &body, size - 1), Err(size));
        assert!(wire.icon.is_empty(), "an oversized pixmap is never decoded");
        assert_eq!(read_property(&mut wire, ICON_PIXMAP, &body, size), Ok(()));
        assert_eq!(wire.icon, vec![(1, 1, vec![0; 4])]);
        let title = message_with(&zbus::Variant::from("Title text"));
        let title_body = title.body();
        assert_eq!(read_property(&mut wire, "Title", &title_body, size), Ok(()));
        assert!(wire.light.contains_key("Title"), "text properties stay loose values");
    }

    #[test]
    fn only_a_missing_owner_means_the_item_is_gone() {
        assert!(gone(&zbus::Error::from(zbus::fdo::Error::ServiceUnknown("x".into()))));
        assert!(gone(&zbus::Error::from(zbus::fdo::Error::NameHasNoOwner("x".into()))));
        assert!(!gone(&zbus::Error::from(zbus::fdo::Error::UnknownObject("not exported yet".into()))));
        assert!(!gone(&zbus::Error::from(zbus::fdo::Error::UnknownMethod("GetAll".into()))));
        assert!(!gone(&zbus::Error::from(zbus::fdo::Error::NoReply("hung".into()))));
        assert!(!gone(&zbus::Error::from(std::io::Error::from(std::io::ErrorKind::TimedOut))));
    }

    #[test]
    fn soft_retries_start_at_one_second_double_and_cap_at_two_minutes() {
        assert_eq!(soft_delay(0), Duration::from_secs(1));
        assert_eq!(soft_delay(1), Duration::from_secs(2));
        assert_eq!(soft_delay(6), Duration::from_secs(64));
        assert_eq!(soft_delay(7), Duration::from_mins(2));
        assert_eq!(soft_delay(40), Duration::from_mins(2));
        assert_eq!(soft_delay(u32::MAX), Duration::from_mins(2));
    }

    #[test]
    fn a_failed_retry_is_never_due_again_right_away() {
        let now = Instant::now();
        let mut owed = Owed::default();
        let mut stall = Stall::default();
        for _ in 0..MAX_RETRIES {
            owed.fail(&stall, now);
            let at = owed.at.expect("still retrying");
            assert!(at > now, "a failure always pushes the next attempt into the future");
            assert_eq!(plan(now, [owed.at]), Plan { due: Vec::new(), next: Some(at) });
        }
        stall.record(&zbus::Error::from(zbus::fdo::Error::NoReply("hung".into())), now);
        let mut hung = Owed::default();
        hung.fail(&stall, now);
        assert_eq!(hung.at, stall.until, "a hung item waits out its stall");
        owed.fail(&Stall::default(), now);
        assert_eq!(owed.at, None, "after the last retry only a signal wakes the item again");
        assert_eq!(plan(now, [owed.at]), Plan::default());
    }

    #[test]
    fn soft_failures_after_an_expired_stall_do_not_retry_in_the_past() {
        let now = Instant::now();
        let mut stall = Stall::default();
        stall.record(&zbus::Error::from(zbus::fdo::Error::NoReply("hung".into())), now);
        let later = now + Duration::from_mins(1);
        let mut owed = Owed::default();
        owed.fail(&stall, later);
        assert_eq!(owed.at, Some(later + Duration::from_secs(1)));
    }

    #[test]
    fn a_skipped_refresh_is_owed_when_the_stall_ends_and_keeps_an_earlier_promise() {
        let now = Instant::now();
        let mut owed = Owed::default();
        owed.defer(now + Duration::from_secs(5));
        assert_eq!(owed.at, Some(now + Duration::from_secs(5)));
        owed.defer(now + Duration::from_secs(9));
        assert_eq!(owed.at, Some(now + Duration::from_secs(5)));
        owed.clear();
        assert_eq!(owed, Owed::default());
    }

    #[test]
    fn the_plan_lists_what_is_due_and_wakes_for_the_nearest_future_deadline() {
        let origin = Instant::now();
        let now = origin + Duration::from_secs(10);
        let at = |secs: u64| Some(origin + Duration::from_secs(secs));
        assert_eq!(plan(now, std::iter::empty()), Plan::default());
        assert_eq!(plan(now, [None, None]), Plan::default());
        let mixed = plan(now, [at(40), Some(now), None, at(14), at(8)]);
        assert_eq!(mixed.due, vec![1, 4]);
        assert_eq!(mixed.next, at(14));
        let all_past = plan(now, [Some(now), at(9)]);
        assert_eq!(all_past, Plan { due: vec![0, 1], next: None });
    }

    #[test]
    fn a_retry_that_became_due_before_waiting_wakes_immediately() {
        let now = Instant::now();
        let earlier = now.checked_sub(Duration::from_millis(1)).expect("monotonic clock");
        assert_eq!(wake_after(now, [Some(earlier)]), Some(Duration::ZERO));
        assert_eq!(wake_after(now, [None, Some(now)]), Some(Duration::ZERO));
        assert_eq!(wake_after(now, [None, Some(now + RETRY_FIRST)]), Some(RETRY_FIRST));
        assert_eq!(wake_after(now, [None]), None);
    }

    #[test]
    fn pending_registrations_are_deduplicated_and_capped() {
        let entry = |n: usize| Pending {
            address: Address::parse(&format!("org.kde.StatusNotifierItem-{n}-1"), None).expect("valid address"),
            owner: format!(":1.{n}"),
            stall: Stall::default(),
            owed: Owed::default(),
        };
        let mut pending = Vec::new();
        remember(&mut pending, entry(1));
        remember(&mut pending, entry(1));
        assert_eq!(pending.len(), 1);
        for n in 0..MAX_PENDING * 2 {
            remember(&mut pending, entry(n));
        }
        assert_eq!(pending.len(), MAX_PENDING);
        assert_eq!(pending.last().map(|p| p.owner.as_str()), Some(format!(":1.{}", MAX_PENDING * 2 - 1).as_str()));
    }

    #[test]
    fn a_flood_of_icon_changes_is_coalesced_per_sender() {
        let (tx, rx) = mpsc::channel();
        for icon in [false, true, false, false, false] {
            tx.send(Request::Changed { sender: ":1.4".into(), icon }).expect("receiver alive");
        }
        let (changed, pending) = collect_batch(
            Request::Changed { sender: ":1.3".into(), icon: false },
            &rx,
            Duration::from_millis(10),
            Duration::from_millis(200),
        );
        assert_eq!(changed.len(), 2);
        assert_eq!(changed.get(":1.4"), Some(&true), "one NewIcon in the batch forces a fresh icon");
        assert_eq!(changed.get(":1.3"), Some(&false));
        assert!(pending.is_empty());
    }

    #[test]
    fn only_icon_signals_force_a_redraw_of_unchanged_properties() {
        assert!(icon_signal(Some("NewIcon")));
        assert!(icon_signal(Some("NewAttentionIcon")));
        assert!(!icon_signal(Some("NewStatus")));
        assert!(!icon_signal(Some("NewToolTip")));
        assert!(!icon_signal(None));
    }

    #[test]
    fn an_unexported_object_counts_as_removal_only_for_refreshes() {
        for err in [
            zbus::fdo::Error::UnknownObject("gone".into()),
            zbus::fdo::Error::UnknownMethod("no Properties".into()),
            zbus::fdo::Error::UnknownInterface("no item".into()),
        ] {
            let err = zbus::Error::from(err);
            assert!(unexported(&err), "{err}");
            assert!(!gone(&err), "a registration still waits for the object: {err}");
        }
        assert!(!unexported(&zbus::Error::from(zbus::fdo::Error::NoReply("hung".into()))));
        assert!(!unexported(&zbus::Error::from(std::io::Error::from(std::io::ErrorKind::TimedOut))));
    }

    #[test]
    fn only_a_missing_activate_method_asks_for_the_menu_instead() {
        assert!(unimplemented(&zbus::Error::from(zbus::fdo::Error::UnknownMethod("Activate".into()))));
        assert!(!unimplemented(&zbus::Error::from(zbus::fdo::Error::Failed("crashed".into()))));
        assert!(!unimplemented(&zbus::Error::from(zbus::fdo::Error::NoReply("hung".into()))));
    }

    #[test]
    fn attaching_to_a_watcher_retries_with_a_growing_backoff_until_it_works() {
        let now = Instant::now();
        let mut attach = Attach::default();
        attach.fail(now);
        assert_eq!(attach.at, Some(now + FIRST_BACKOFF));
        attach.fail(now);
        assert_eq!(attach.at, Some(now + FIRST_BACKOFF * 2));
        attach.clear();
        assert_eq!(attach, Attach::default());
    }

    #[test]
    fn a_registration_pushed_out_of_the_pending_list_is_handed_back() {
        let entry = |n: usize| Pending {
            address: Address::parse(&format!("org.kde.StatusNotifierItem-{n}-1"), None).expect("valid address"),
            owner: format!(":1.{n}"),
            stall: Stall::default(),
            owed: Owed::default(),
        };
        let mut pending = Vec::new();
        for n in 0..MAX_PENDING {
            assert!(remember(&mut pending, entry(n)).is_none());
        }
        let evicted = remember(&mut pending, entry(MAX_PENDING)).expect("the oldest leaves");
        assert_eq!(evicted.owner, ":1.0");
    }

    #[test]
    fn dropping_the_last_handle_stops_the_worker_but_a_clone_does_not() {
        let (tx, rx) = mpsc::channel();
        let handle = TrayHandle { link: Arc::new(Link { tx }) };
        drop(handle.clone());
        assert!(rx.try_recv().is_err(), "a clone going away leaves the tray running");
        drop(handle);
        assert!(matches!(rx.try_recv(), Ok(Request::Shutdown)));
    }

    #[test]
    fn any_other_request_ends_the_batch_so_clicks_are_not_delayed() {
        let (tx, rx) = mpsc::channel();
        tx.send(Request::Refresh).expect("receiver alive");
        tx.send(Request::Changed { sender: ":1.9".into(), icon: false }).expect("receiver alive");
        let started = Instant::now();
        let (changed, pending) = collect_batch(
            Request::Changed { sender: ":1.3".into(), icon: false },
            &rx,
            Duration::from_millis(40),
            Duration::from_secs(5),
        );
        assert!(started.elapsed() < Duration::from_millis(500));
        assert_eq!(changed.len(), 1);
        assert!(matches!(pending.as_slice(), [Request::Refresh]));
    }
}
