//! Where `vault.rs` keeps the saved logins on Linux: one entry in the desktop's
//! keyring (GNOME Keyring, KWallet or another), through its Secret Service.
//!
//! The answers it takes no person to give arrive within a moment, so they are
//! waited for. A locked keyring is an error, and [`unlock`] has it ask the user.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::io::{self, ErrorKind};
use std::path::PathBuf;
use std::rc::Rc;

use gtk::gio;
use gtk::glib::variant::{ObjectPath, ToVariant, Variant};
use gtk::glib::{self, VariantTy};

const NAME: &str = "org.freedesktop.secrets";
const ROOT: &str = "/org/freedesktop/secrets";
const DEFAULT: &str = "/org/freedesktop/secrets/aliases/default";
const SERVICE: &str = "org.freedesktop.Secret.Service";
const ITEM: &str = "org.freedesktop.Secret.Item";
const COLLECTION: &str = "org.freedesktop.Secret.Collection";
const PROMPT: &str = "org.freedesktop.Secret.Prompt";
/// Long enough for the keyring to be started for this.
const TIMEOUT_MS: i32 = 5_000;

/// How the Secret Service passes a secret: session, parameters, value, type.
type Secret = (ObjectPath, Vec<u8>, Vec<u8>, String);

/// The entry of one profile.
pub struct Place {
    profile: String,
}

impl From<PathBuf> for Place {
    fn from(profile: PathBuf) -> Self {
        let profile = std::path::absolute(&profile).unwrap_or(profile);
        Self {
            profile: profile.to_string_lossy().into_owned(),
        }
    }
}

fn bus() -> Result<gio::DBusConnection, glib::Error> {
    gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)
}

fn path(text: &str) -> ObjectPath {
    ObjectPath::try_from(text.to_owned()).expect("a fixed or received object path")
}

fn ask(to: &str, interface: &str, method: &str, args: &Variant) -> io::Result<Variant> {
    bus()
        .and_then(|bus| {
            bus.call_sync(
                Some(NAME),
                to,
                interface,
                method,
                Some(args),
                None::<&VariantTy>,
                gio::DBusCallFlags::NONE,
                TIMEOUT_MS,
                gio::Cancellable::NONE,
            )
        })
        .map_err(|e| explain(&e))
}

fn explain(e: &glib::Error) -> io::Error {
    let remote = gio::DBusError::remote_error(e);
    let is = |name: &str| remote.as_deref() == Some(name);
    if is("org.freedesktop.Secret.Error.IsLocked")
        || is("org.freedesktop.Secret.Error.NoSuchObject")
        || is("org.freedesktop.DBus.Error.UnknownObject")
        || is("org.freedesktop.DBus.Error.UnknownMethod")
    {
        return locked();
    }
    if e.matches(gio::DBusError::ServiceUnknown) || e.matches(gio::DBusError::NameHasNoOwner) {
        return io::Error::new(
            ErrorKind::Unsupported,
            "No keyring is running. Pluto keeps passwords in one, such as GNOME Keyring or KWallet",
        );
    }
    io::Error::other(e.message().to_owned())
}

/// `PermissionDenied`, and nothing else is, so callers know to [`unlock`].
fn locked() -> io::Error {
    io::Error::new(ErrorKind::PermissionDenied, "Your keyring is locked")
}

fn odd() -> io::Error {
    io::Error::other("The keyring's answer made no sense")
}

fn session() -> io::Result<ObjectPath> {
    // Unencrypted, as between any two programs of one user: the session bus is
    // private to them.
    let args = ("plain", "".to_variant()).to_variant();
    let (_, session): (Variant, ObjectPath) = ask(ROOT, SERVICE, "OpenSession", &args)?
        .get()
        .ok_or_else(odd)?;
    Ok(session)
}

impl Place {
    fn attributes(&self) -> HashMap<String, String> {
        HashMap::from([
            ("application".into(), "dev.pluto.Browser".into()),
            ("profile".into(), self.profile.clone()),
        ])
    }

    /// The entry, if there is one and it can be read right now.
    fn find(&self) -> io::Result<Option<ObjectPath>> {
        let args = (self.attributes(),).to_variant();
        let (open, shut): (Vec<ObjectPath>, Vec<ObjectPath>) =
            ask(ROOT, SERVICE, "SearchItems", &args)?
                .get()
                .ok_or_else(odd)?;
        match (open.into_iter().next(), shut.is_empty()) {
            (Some(item), _) => Ok(Some(item)),
            (None, true) => Ok(None),
            (None, false) => Err(locked()),
        }
    }

    /// `None` when nothing was ever stored.
    pub fn load(&self) -> io::Result<Option<Vec<u8>>> {
        let Some(item) = self.find()? else {
            return Ok(None);
        };
        let args = (session()?,).to_variant();
        let ((_, _, value, _),): (Secret,) = ask(item.as_str(), ITEM, "GetSecret", &args)?
            .get()
            .ok_or_else(odd)?;
        Ok(Some(value))
    }

    pub fn store(&self, plain: &[u8]) -> io::Result<()> {
        let secret: Secret = (
            session()?,
            vec![],
            plain.to_vec(),
            "application/json".to_owned(),
        );
        if let Some(item) = self.find()? {
            return ask(item.as_str(), ITEM, "SetSecret", &(secret,).to_variant()).map(drop);
        }
        let about: HashMap<String, Variant> = HashMap::from([
            (format!("{ITEM}.Label"), "Pluto passwords".to_variant()),
            (format!("{ITEM}.Attributes"), self.attributes().to_variant()),
        ]);
        let args = (about, secret, true).to_variant();
        let (_, prompt): (ObjectPath, ObjectPath) = ask(DEFAULT, COLLECTION, "CreateItem", &args)?
            .get()
            .ok_or_else(odd)?;
        // It would ask the user first, and nothing is stored yet.
        if prompt.as_str() == "/" {
            Ok(())
        } else {
            Err(locked())
        }
    }

    /// Have the keyring ask for its password, or for one to start with. `done`
    /// hears whether it is open; never, while an earlier question still stands.
    pub fn unlock(&self, done: impl FnOnce(bool) + 'static) {
        thread_local!(static ASKING: Cell<bool> = const { Cell::new(false) });
        if ASKING.replace(true) {
            return;
        }
        let done = move |open| {
            ASKING.set(false);
            done(open);
        };
        match self.unlock_prompt() {
            Ok(None) => done(true),
            Ok(Some(prompt)) => show(&prompt, done),
            Err(e) => {
                eprintln!("[keyring] {e}");
                done(false);
            }
        }
    }

    /// What to show the user, or `None` if it opened without.
    fn unlock_prompt(&self) -> io::Result<Option<ObjectPath>> {
        let args = (self.attributes(),).to_variant();
        let (_, mut shut): (Vec<ObjectPath>, Vec<ObjectPath>) =
            ask(ROOT, SERVICE, "SearchItems", &args)?
                .get()
                .ok_or_else(odd)?;
        let (default,): (ObjectPath,) =
            ask(ROOT, SERVICE, "ReadAlias", &("default",).to_variant())?
                .get()
                .ok_or_else(odd)?;
        let prompt = if shut.is_empty() && default.as_str() == "/" {
            let label = HashMap::from([(format!("{COLLECTION}.Label"), "Login".to_variant())]);
            let args = (label, "default").to_variant();
            let (_, prompt): (ObjectPath, ObjectPath) =
                ask(ROOT, SERVICE, "CreateCollection", &args)?
                    .get()
                    .ok_or_else(odd)?;
            prompt
        } else {
            if shut.is_empty() {
                shut.push(default);
            }
            let (_, prompt): (Vec<ObjectPath>, ObjectPath) =
                ask(ROOT, SERVICE, "Unlock", &(shut,).to_variant())?
                    .get()
                    .ok_or_else(odd)?;
            prompt
        };
        Ok((prompt.as_str() != "/").then_some(prompt))
    }
}

/// Bring up one of the keyring's own questions.
fn show(prompt: &ObjectPath, done: impl FnOnce(bool) + 'static) {
    let Ok(bus) = bus() else { return done(false) };
    let done = Rc::new(Cell::new(Some(done)));
    let heard: Rc<RefCell<Option<gio::SignalSubscription>>> = Rc::default();
    let (tell, held) = (done.clone(), heard.clone());
    let subscription = bus.subscribe_to_signal(
        Some(NAME),
        Some(PROMPT),
        Some("Completed"),
        Some(prompt.as_str()),
        None,
        gio::DBusSignalFlags::NONE,
        move |signal| {
            let dismissed = signal.parameters.child_value(0).get::<bool>();
            if let Some(done) = tell.take() {
                done(dismissed == Some(false));
            }
            // Not from inside its own call.
            let held = held.clone();
            glib::idle_add_local_once(move || drop(held.take()));
        },
    );
    heard.replace(Some(subscription));
    bus.call(
        Some(NAME),
        path(prompt.as_str()).as_str(),
        PROMPT,
        "Prompt",
        Some(&("",).to_variant()),
        None::<&VariantTy>,
        gio::DBusCallFlags::NONE,
        TIMEOUT_MS,
        gio::Cancellable::NONE,
        move |result| {
            if let Err(e) = result {
                eprintln!("[keyring] {}", e.message());
                heard.take();
                if let Some(done) = done.take() {
                    done(false);
                }
            }
        },
    );
}
