//! Keys that open the panel from any app, on Linux. The desktop hears them and tells TailClip
//! through its portal (`org.freedesktop.portal.GlobalShortcuts`): KDE Plasma, GNOME 48 and
//! later, and Hyprland do. It asks the user which keys to use, and remembers them; on Hyprland
//! they go in its configuration. Elsewhere a shortcut of the desktop's own runs
//! `tailclip-app --panel`.
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use zbus::blocking::{fdo::DBusProxy, Connection, MessageIterator};
use zbus::message::Type;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};
use zbus::MatchRule;

const PORTAL: &str = "org.freedesktop.portal.Desktop";
const PATH: &str = "/org/freedesktop/portal/desktop";
const SHORTCUTS: &str = "org.freedesktop.portal.GlobalShortcuts";
/// The name of the file in /usr/share/applications, by which the desktop knows the app.
const APP: &str = "tailclip";
/// Only proposed: the user, or the desktop, may choose others.
const PREFERRED: &str = "CTRL+ALT+v";

pub enum Heard {
    /// The desktop listens for these keys, as it writes them. Empty: none are chosen yet.
    Keys(String),
    /// They were pressed, with what lets the panel have the keyboard, if the desktop gave it.
    Pressed(Option<String>),
    /// The user was asked, and doesn't want it.
    Refused,
    Failed(String),
}

type Options<'a> = HashMap<&'a str, Value<'a>>;
type Answers = HashMap<String, OwnedValue>;

/// Whether this desktop has such keys. It can take a while to answer.
pub fn available() -> bool {
    let version = || -> zbus::Result<u32> {
        let bus = session_bus()?;
        zbus::blocking::Proxy::new(&bus, PORTAL, PATH, SHORTCUTS)?.get_property("version")
    };
    version().is_ok_and(|v| v > 0)
}

fn session_bus() -> zbus::Result<Connection> {
    #[cfg(test)]
    if let Some(address) = tests::BUS.lock().unwrap().as_deref() {
        return zbus::blocking::connection::Builder::address(address)?.build();
    }
    Connection::session()
}

/// Listens until it is dropped.
pub struct Keys(Arc<Line>);

#[derive(Default)]
struct Line {
    over: AtomicBool,
    bus: Mutex<Option<Connection>>,
}

impl Drop for Keys {
    fn drop(&mut self) {
        self.0.over.store(true, Ordering::SeqCst);
        // The desktop ends what belonged to a connection when that closes, a question it still
        // asks included. Now, and not on a thread: the next one goes by the same name.
        if let Some(bus) = self.0.bus.lock().unwrap().take() {
            let _ = bus.close();
        }
    }
}

pub fn listen(hear: impl Fn(Heard) + Send + 'static) -> Keys {
    let line = Arc::new(Line::default());
    let keys = Keys(Arc::clone(&line));
    std::thread::spawn(move || {
        let mut failed = 0;
        loop {
            let mut since = None;
            let end = follow(&line, &mut |h| {
                if matches!(h, Heard::Keys(_)) {
                    since.get_or_insert_with(Instant::now);
                }
                if !line.over.load(Ordering::SeqCst) {
                    hear(h);
                }
            });
            if line.over.load(Ordering::SeqCst) {
                return;
            }
            // Ended by the desktop, which may have restarted its portal. One that ends it right
            // away would otherwise go on asking the user.
            if since.is_some_and(|t| t.elapsed() > Duration::from_secs(30)) {
                failed = 0;
            }
            match end {
                Ok(End::Refused) => return hear(Heard::Refused),
                Ok(End::Failed(why)) => return hear(Heard::Failed(why)),
                Ok(End::Lost) => failed += 1,
                // At login the desktop may not be ready yet.
                Err(e) if failed < 3 => {
                    tailclip_core::log(format!("no keys from the desktop yet: {e}"));
                    failed += 1;
                }
                Err(e) => return hear(Heard::Failed(e.to_string())),
            }
            if failed > 3 {
                return hear(Heard::Failed("the desktop ended it".into()));
            }
            std::thread::sleep(Duration::from_secs(if cfg!(test) { 0 } else { 5 }));
        }
    });
    keys
}

enum End {
    Lost,
    Refused,
    /// Not to be tried again by itself: each try can ask the user.
    Failed(String),
}

fn follow(line: &Line, hear: &mut dyn FnMut(Heard)) -> zbus::Result<End> {
    let bus = session_bus()?;
    {
        let mut kept = line.bus.lock().unwrap();
        if line.over.load(Ordering::SeqCst) {
            return Ok(End::Lost);
        }
        *kept = Some(bus.clone());
    }
    let mut messages = MessageIterator::from(&bus);
    let dbus = DBusProxy::new(&bus)?;
    let signals = || MatchRule::builder().msg_type(Type::Signal);
    dbus.add_match_rule(signals().sender(PORTAL)?.path_namespace(PATH)?.build())?;
    dbus.add_match_rule(signals().sender("org.freedesktop.DBus")?.member("NameOwnerChanged")?.arg(0, PORTAL)?.build())?;

    // Which app this is. Without it GNOME refuses, and KDE would file the keys under a new name
    // whenever TailClip is started another way. A portal from before 2025 doesn't have this.
    if let Err(e) = bus.call_method(Some(PORTAL), PATH, Some("org.freedesktop.host.portal.Registry"), "Register", &(APP, Options::new())) {
        tailclip_core::log(format!("the desktop doesn't take the app's name: {e}"));
    }

    let request = token();
    let options = Options::from([("handle_token", request.as_str().into()), ("session_handle_token", APP.into())]);
    let Some(made) = ask(&bus, &mut messages, "CreateSession", &(options,))? else { return Ok(End::Refused) };
    let session = match made.get("session_handle").map(|v| &**v) {
        Some(Value::Str(s)) => s.to_string(),
        Some(Value::ObjectPath(p)) => p.to_string(),
        _ => return Err(zbus::Error::Failure("no session".into())),
    };
    let handle = OwnedObjectPath::try_from(session.as_str())?;

    let request = token();
    let keys = [("panel", Options::from([("description", "Open TailClip".into()), ("preferred_trigger", PREFERRED.into())]))];
    let bound = match ask(&bus, &mut messages, "BindShortcuts", &(&handle, &keys[..], "", Options::from([("handle_token", request.as_str().into())]))) {
        Ok(Some(bound)) => bound,
        Ok(None) => return Ok(End::Refused),
        Err(e) => return Ok(End::Failed(e.to_string())),
    };
    let bound: Vec<(String, Answers)> = bound.get("shortcuts").and_then(|v| v.try_clone().ok()).and_then(|v| v.try_into().ok()).unwrap_or_default();
    let Some(keys) = keys_in(&bound) else { return Ok(End::Refused) };
    hear(Heard::Keys(keys));

    for message in messages {
        let message = message?;
        let (header, body) = (message.header(), message.body());
        if message.message_type() != Type::Signal {
            continue;
        }
        match header.member().map(|m| m.as_str()) {
            Some("Activated") => {
                let Ok((of, id, _, options)) = body.deserialize::<(OwnedObjectPath, String, u64, Answers)>() else { continue };
                if of == handle && id == "panel" {
                    hear(Heard::Pressed(text(&options, "activation_token")));
                }
            }
            Some("ShortcutsChanged") => {
                let Ok((of, keys)) = body.deserialize::<(OwnedObjectPath, Vec<(String, Answers)>)>() else { continue };
                if let Some(keys) = keys_in(&keys).filter(|_| of == handle) {
                    hear(Heard::Keys(keys));
                }
            }
            Some("Closed") if header.path().is_some_and(|p| p.as_str() == session) => return Ok(End::Lost),
            Some("NameOwnerChanged") if left(&message) => return Ok(End::Lost),
            _ => {}
        }
    }
    Ok(End::Lost)
}

/// Whether this says that the portal is gone.
fn left(message: &zbus::Message) -> bool {
    message.body().deserialize::<(String, String, String)>().is_ok_and(|(name, before, _)| name == PORTAL && !before.is_empty())
}

/// Calls a method whose answer comes later, as a signal, once the user has decided. None: the
/// user said no.
fn ask<B: serde::Serialize + zbus::zvariant::DynamicType>(bus: &Connection, messages: &mut MessageIterator, method: &str, body: &B) -> zbus::Result<Option<Answers>> {
    let request: OwnedObjectPath = bus.call_method(Some(PORTAL), PATH, Some(SHORTCUTS), method, body)?.body().deserialize()?;
    for message in messages {
        let message = message?;
        let header = message.header();
        match header.member().map(|m| m.as_str()) {
            Some("Response") if message.message_type() == Type::Signal && header.path().is_some_and(|p| *p == *request) => {
                return match message.body().deserialize::<(u32, Answers)>()? {
                    (0, answers) => Ok(Some(answers)),
                    (1, _) => Ok(None),
                    (n, _) => Err(zbus::Error::Failure(format!("{method} ended with {n}"))),
                };
            }
            Some("NameOwnerChanged") if left(&message) => break,
            _ => {}
        }
    }
    Err(zbus::Error::Failure(format!("{method} wasn't answered")))
}

/// How the desktop writes the keys. None: it hasn't taken them on.
fn keys_in(shortcuts: &[(String, Answers)]) -> Option<String> {
    shortcuts.iter().find(|(id, _)| id == "panel").map(|(_, about)| tidy(&text(about, "trigger_description").unwrap_or_default()))
}

/// GNOME writes "Press <Control><Alt>v" where KDE writes "Ctrl+Alt+V".
fn tidy(keys: &str) -> String {
    let keys = keys.strip_prefix("Press ").unwrap_or(keys);
    if !keys.starts_with('<') {
        return keys.into();
    }
    let keys = keys.replace("<Control>", "Ctrl+").replace("<Primary>", "Ctrl+").replace('<', "").replace('>', "+");
    match keys.rsplit_once('+') {
        Some((with, key)) if key.chars().count() == 1 => format!("{with}+{}", key.to_uppercase()),
        _ => keys,
    }
}

fn text(options: &Answers, key: &str) -> Option<String> {
    options.get(key).and_then(|v| v.downcast_ref::<&str>().ok()).map(str::to_string).filter(|s| !s.is_empty())
}

/// A name for one request.
fn token() -> String {
    static N: AtomicU32 = AtomicU32::new(0);
    format!("tailclip_{}_{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};
    use std::sync::mpsc;
    use zbus::zvariant::ObjectPath;

    pub static BUS: Mutex<Option<String>> = Mutex::new(None);

    /// A desktop's portal, whose user has made up their mind already.
    struct Desktop {
        /// What it answers to being asked for keys: 0 is yes.
        says: Arc<AtomicU32>,
    }

    /// The connections that said which app they belong to.
    struct Registry(Arc<Mutex<Vec<(String, String)>>>);

    #[zbus::interface(name = "org.freedesktop.host.portal.Registry")]
    impl Registry {
        fn register(&self, app: String, _options: Answers, #[zbus(header)] header: zbus::message::Header<'_>) {
            self.0.lock().unwrap().push((header.sender().unwrap().to_string(), app));
        }
    }

    impl Desktop {
        /// Where this app's request or session is, by the rules of the portal.
        fn path(kind: &str, header: &zbus::message::Header<'_>, options: &Answers, token: &str) -> OwnedObjectPath {
            let sender = header.sender().unwrap().trim_start_matches(':').replace('.', "_");
            ObjectPath::try_from(format!("{PATH}/{kind}/{sender}/{}", text(options, token).unwrap())).unwrap().into()
        }

        /// Answers a request once the app has been told where the answer will come from.
        fn answer(bus: &zbus::Connection, to: &zbus::message::Header<'_>, request: &OwnedObjectPath, how: u32, answers: Options<'static>) {
            let (bus, to, request) = (Connection::from(bus.clone()), to.sender().unwrap().to_owned(), request.clone());
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(50));
                bus.emit_signal(Some(to.as_str()), &request, "org.freedesktop.portal.Request", "Response", &(how, answers)).unwrap();
            });
        }
    }

    #[zbus::interface(name = "org.freedesktop.portal.GlobalShortcuts")]
    impl Desktop {
        #[zbus(property, name = "version")]
        fn version(&self) -> u32 {
            2
        }

        fn create_session(&self, options: Answers, #[zbus(header)] header: zbus::message::Header<'_>, #[zbus(connection)] bus: &zbus::Connection) -> OwnedObjectPath {
            let request = Self::path("request", &header, &options, "handle_token");
            let session = Self::path("session", &header, &options, "session_handle_token").to_string();
            Self::answer(bus, &header, &request, 0, Options::from([("session_handle", session.into())]));
            request
        }

        fn bind_shortcuts(&self, session: OwnedObjectPath, shortcuts: Vec<(String, Answers)>, _parent: String, options: Answers, #[zbus(header)] header: zbus::message::Header<'_>, #[zbus(connection)] bus: &zbus::Connection) -> OwnedObjectPath {
            assert!(session.ends_with("/tailclip"));
            let request = Self::path("request", &header, &options, "handle_token");
            assert_eq!(text(&shortcuts[0].1, "preferred_trigger").as_deref(), Some(PREFERRED));
            let bound = shortcuts.iter().map(|(id, _)| (id.clone(), Options::from([("trigger_description", "Ctrl+Alt+V".into())]))).collect::<Vec<_>>();
            Self::answer(bus, &header, &request, self.says.load(Ordering::SeqCst), Options::from([("shortcuts", bound.into())]));
            request
        }
    }

    #[test]
    fn keys_are_written_as_on_the_keyboard() {
        for (from, to) in [("Press <Control><Alt>v", "Ctrl+Alt+V"), ("Press <Shift><Super>F5", "Shift+Super+F5"), ("Ctrl+Alt+V", "Ctrl+Alt+V"), ("", "")] {
            assert_eq!(tidy(from), to);
        }
    }

    #[test]
    fn desktop_keeps_the_keys() {
        struct Daemon(std::process::Child);
        impl Drop for Daemon {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let Ok(daemon) = Command::new("dbus-daemon").args(["--session", "--nofork", "--print-address"]).stdout(Stdio::piped()).spawn() else {
            eprintln!("skipped: no dbus-daemon");
            return;
        };
        let mut daemon = Daemon(daemon);
        let mut address = String::new();
        BufReader::new(daemon.0.stdout.take().unwrap()).read_line(&mut address).unwrap();
        *BUS.lock().unwrap() = Some(address.trim().into());
        assert!(!available());

        let rt = tokio::runtime::Runtime::new().unwrap();
        let (says, apps) = (Arc::new(AtomicU32::new(1)), Arc::default());
        let bus = session_bus().unwrap();
        {
            // zbus serves on the runtime it is called from, unlike everything else here.
            let _in = rt.enter();
            bus.object_server().at(PATH, Registry(Arc::clone(&apps))).unwrap();
            bus.object_server().at(PATH, Desktop { says: Arc::clone(&says) }).unwrap();
        }
        bus.request_name(PORTAL).unwrap();
        assert!(available());

        let start = || {
            let (tell, told) = mpsc::channel();
            let keys = listen(move |h| {
                let _ = tell.send(match h {
                    Heard::Keys(k) => format!("keys {k}"),
                    Heard::Pressed(t) => format!("pressed {}", t.unwrap_or_default()),
                    Heard::Refused => "refused".into(),
                    Heard::Failed(_) => "failed".into(),
                });
            });
            (keys, move || told.recv_timeout(Duration::from_secs(10)).unwrap_or_else(|e| e.to_string()))
        };

        // The user says no.
        let (_no, next) = start();
        assert_eq!(next(), "refused");
        // The desktop can't, and isn't asked again and again.
        says.store(2, Ordering::SeqCst);
        let before = apps.lock().unwrap().len();
        let (_cannot, next) = start();
        assert_eq!(next(), "failed");
        assert_eq!(apps.lock().unwrap().len(), before + 1);

        says.store(0, Ordering::SeqCst);
        let (keys, next) = start();
        assert_eq!(next(), "keys Ctrl+Alt+V");
        let (app, name) = apps.lock().unwrap().last().cloned().unwrap();
        assert_eq!(name, "tailclip");
        let session = || {
            let sender = apps.lock().unwrap().last().unwrap().0.trim_start_matches(':').replace('.', "_");
            ObjectPath::try_from(format!("{PATH}/session/{sender}/tailclip")).unwrap()
        };
        let press = |session: &ObjectPath, id: &str, options: Options| bus.emit_signal(None::<&str>, PATH, SHORTCUTS, "Activated", &(session, id, 7u64, options)).unwrap();
        // Another app's keys are not ours.
        press(&ObjectPath::try_from(format!("{PATH}/session/1_1/other")).unwrap(), "panel", Options::new());
        press(&session(), "panel", Options::from([("activation_token", "abc".into())]));
        assert_eq!(next(), "pressed abc");
        press(&session(), "panel", Options::new());
        assert_eq!(next(), "pressed ");
        let changed = [("panel", Options::from([("trigger_description", "Meta+V".into())]))];
        bus.emit_signal(None::<&str>, PATH, SHORTCUTS, "ShortcutsChanged", &(session(), &changed[..])).unwrap();
        assert_eq!(next(), "keys Meta+V");

        // The portal restarts, and is asked again.
        bus.release_name(PORTAL).unwrap();
        bus.request_name(PORTAL).unwrap();
        assert_eq!(next(), "keys Ctrl+Alt+V");
        assert_ne!(apps.lock().unwrap().last().unwrap().0, app);
        press(&session(), "panel", Options::new());
        assert_eq!(next(), "pressed ");

        // Turned off: the desktop forgets the connection, and the thread ends.
        let app = apps.lock().unwrap().last().unwrap().0.clone();
        drop(keys);
        assert_eq!(next(), "channel is empty and sending half is closed");
        let dbus = DBusProxy::new(&bus).unwrap();
        assert!(!dbus.name_has_owner(app.as_str().try_into().unwrap()).unwrap());
        *BUS.lock().unwrap() = None;
    }
}
