//! The session in the Secret Service (gnome-keyring on Louis's machine, `KeePassXC` or `KWallet`
//! elsewhere): one item, attributes `application = pdrive` and `account = <name>`, whose secret is
//! the session as JSON (tokens, key passphrase, this installation's `ClientUID`). Nothing of it
//! ever touches the disk outside the keyring (ARCHITECTURE § 4.2, § 13).
//!
//! The transport to the service is encrypted (Diffie-Hellman session, `dh-ietf1024-…`): another
//! process of the user listening on the session bus does not see the secret go by.
//!
//! Like the imported session file, the item is used by one process at a time: an exclusive
//! `flock` on `session.lock` in the state folder, held for the life of the store. Two processes
//! refreshing one session lose it.

use std::collections::HashMap;
use std::fs::{File, OpenOptions, TryLockError};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use dbus_secret_service::{EncryptionType, SecretService};
use pdrive_proton::account::AccountName;
use pdrive_proton::session::{
    AccessToken, ClientUid, KeyPassphrase, LoadSessionError, RefreshToken, SaveSessionError,
    Session, SessionStore, Uid,
};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

const ATTRIBUTE_APPLICATION: &str = "application";
const ATTRIBUTE_ACCOUNT: &str = "account";
const APPLICATION: &str = "pdrive";
const CONTENT_TYPE: &str = "application/json";

/// How long to wait for the session bus to answer. A bus that accepts the connection and never
/// answers would otherwise hang pdrive forever.
const BUS_TIMEOUT: Duration = Duration::from_secs(10);

/// Whether pdrive may reach the Secret Service, decided once by `main` from the environment.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SecretServiceAccess {
    /// Never: the tests that run [`crate::run`] in-process (the default), and the binary
    /// against a test server without a private keyring of its own. A test must never read or
    /// write the keyring of the person running it.
    #[default]
    Refused,
    /// The service on the session bus (`DBUS_SESSION_BUS_ADDRESS`).
    SessionBus,
}

/// Whether the Secret Service may ask the user something (its unlock dialog).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Prompting {
    /// A command the user is running: a locked keyring asks for its password.
    Allowed,
    /// The daemon: a locked keyring is reported (`Needs attention`) and tried again later, never
    /// a dialog popping up in the background.
    Never,
}

/// The exclusive right to use the stored session, for as long as it is held.
pub struct SessionLock {
    // The `flock` is held by the open descriptor and released when it closes.
    _file: File,
}

#[derive(Debug, thiserror::Error)]
pub enum AcquireSessionLockError {
    #[error(
        "another pdrive process (the daemon?) is using the session; stop it first (`pdrive \
         stop`)"
    )]
    Busy,
    #[error("cannot lock the session ({path}): {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

impl SessionLock {
    /// `session.lock` in `state_folder` (created 0700 if needed); the file itself holds nothing.
    pub fn acquire(state_folder: &Path) -> Result<Self, AcquireSessionLockError> {
        let path = state_folder.join("session.lock");
        let io = |source| AcquireSessionLockError::Io {
            path: path.clone(),
            source,
        };
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(state_folder)
            .map_err(io)?;
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .open(&path)
            .map_err(io)?;
        match file.try_lock() {
            Ok(()) => Ok(Self { _file: file }),
            Err(TryLockError::WouldBlock) => Err(AcquireSessionLockError::Busy),
            Err(TryLockError::Error(source)) => Err(io(source)),
        }
    }
}

/// The secret, as stored. Borrowed when written, so that no copy of a token outlives it.
#[derive(Serialize)]
struct StoredRef<'a> {
    uid: &'a str,
    access_token: &'a str,
    refresh_token: &'a str,
    /// Standard base64: the passphrase is bytes.
    key_passphrase: &'a str,
    client_uid: &'a str,
}

#[derive(Deserialize)]
struct Stored {
    uid: String,
    access_token: String,
    refresh_token: String,
    key_passphrase: String,
    client_uid: String,
}

#[derive(Debug, thiserror::Error)]
pub enum SecretServiceError {
    #[error(
        "the system keyring is not available to pdrive here (tests against a test server use a \
         private keyring of their own, or none)"
    )]
    Refused,
    // The library's messages name D-Bus objects and errors, never a secret.
    #[error("cannot reach the system keyring (Secret Service): {0}")]
    Unreachable(String),
    #[error("the system keyring has no default collection to keep the session in")]
    NoDefaultCollection,
    #[error(
        "the system keyring is locked; unlock it (it usually is once you are logged in), then \
         try again"
    )]
    Locked,
    #[error("the system keyring refused: {0}")]
    Failed(String),
    #[error(
        "the system keyring holds several pdrive sessions; pdrive will not choose (remove them \
         with `pdrive logout`)"
    )]
    Ambiguous,
    #[error("the session in the system keyring is unreadable (sign in again): {0}")]
    Unreadable(&'static str),
}

fn failed(error: dbus_secret_service::Error) -> SecretServiceError {
    match error {
        dbus_secret_service::Error::Locked | dbus_secret_service::Error::Prompt => {
            SecretServiceError::Locked
        }
        dbus_secret_service::Error::Unavailable => {
            SecretServiceError::Unreachable(error.to_string())
        }
        other => SecretServiceError::Failed(other.to_string()),
    }
}

fn connect(access: SecretServiceAccess) -> Result<SecretService, SecretServiceError> {
    match access {
        SecretServiceAccess::Refused => Err(SecretServiceError::Refused),
        SecretServiceAccess::SessionBus => {
            SecretService::connect_with_connection_timeout(EncryptionType::Dh, BUS_TIMEOUT)
                .map_err(|error| SecretServiceError::Unreachable(error.to_string()))
        }
    }
}

/// The pdrive item, as found in the keyring.
pub struct StoredSession {
    pub account: AccountName,
    pub session: Session,
}

/// The one pdrive item of the keyring, unlocked (with a prompt if `prompting` allows it);
/// `None` if there is none.
fn find(
    service: &SecretService,
    prompting: Prompting,
) -> Result<Option<StoredSession>, SecretServiceError> {
    let found = service
        .search_items(HashMap::from([(ATTRIBUTE_APPLICATION, APPLICATION)]))
        .map_err(failed)?;
    let mut items: Vec<_> = found.unlocked.into_iter().chain(found.locked).collect();
    let Some(item) = items.pop() else {
        return Ok(None);
    };
    if !items.is_empty() {
        return Err(SecretServiceError::Ambiguous);
    }
    if item.is_locked().map_err(failed)? {
        match prompting {
            Prompting::Allowed => item.unlock().map_err(failed)?,
            Prompting::Never => return Err(SecretServiceError::Locked),
        }
    }
    let attributes = item.get_attributes().map_err(failed)?;
    let account = attributes
        .get(ATTRIBUTE_ACCOUNT)
        .filter(|account| !account.is_empty())
        .cloned()
        .ok_or(SecretServiceError::Unreadable("no account attribute"))?;
    let secret = Zeroizing::new(item.get_secret().map_err(failed)?);
    let stored: Stored = serde_json::from_slice(&secret)
        .map_err(|_| SecretServiceError::Unreadable("not the JSON pdrive writes"))?;
    let Stored {
        uid,
        access_token,
        refresh_token,
        key_passphrase,
        client_uid,
    } = stored;
    let access_token = AccessToken::new(access_token);
    let refresh_token = RefreshToken::new(refresh_token);
    let key_passphrase = Zeroizing::new(key_passphrase);
    let key_passphrase = KeyPassphrase::new(
        BASE64
            .decode(key_passphrase.as_bytes())
            .map_err(|_| SecretServiceError::Unreadable("key passphrase is not base64"))?,
    );
    let client_uid = ClientUid::new(client_uid)
        .map_err(|_| SecretServiceError::Unreadable("malformed client UID"))?;
    Ok(Some(StoredSession {
        account: AccountName::new(account),
        session: Session::new(
            Uid::new(uid),
            access_token,
            refresh_token,
            key_passphrase,
            client_uid,
        ),
    }))
}

/// Writes the session as the pdrive item of `account`: the existing item is updated in place,
/// in whichever collection it is (a refresh never makes a second item); a first one goes to the
/// default collection. Durable when it returns: the service writes its keyring file before
/// answering.
fn write(
    service: &SecretService,
    prompting: Prompting,
    account: &AccountName,
    session: &Session,
) -> Result<(), SecretServiceError> {
    let key_passphrase = Zeroizing::new(BASE64.encode(session.key_passphrase().expose_secret()));
    let secret = Zeroizing::new(
        serde_json::to_vec(&StoredRef {
            uid: session.uid().expose_secret(),
            access_token: session.access_token().expose_secret(),
            refresh_token: session.refresh_token().expose_secret(),
            key_passphrase: &key_passphrase,
            client_uid: session.client_uid().as_str(),
        })
        .map_err(|_| SecretServiceError::Failed("cannot serialize the session".to_owned()))?,
    );
    let attributes = HashMap::from([
        (ATTRIBUTE_APPLICATION, APPLICATION),
        (ATTRIBUTE_ACCOUNT, account.as_str()),
    ]);
    let found = service.search_items(attributes.clone()).map_err(failed)?;
    let items: Vec<_> = found.unlocked.into_iter().chain(found.locked).collect();
    match items.as_slice() {
        [item] => {
            if item.is_locked().map_err(failed)? {
                match prompting {
                    Prompting::Allowed => item.unlock().map_err(failed)?,
                    Prompting::Never => return Err(SecretServiceError::Locked),
                }
            }
            item.set_secret(&secret, CONTENT_TYPE).map_err(failed)
        }
        [] => {
            let collection = service
                .get_default_collection()
                .map_err(|error| match error {
                    dbus_secret_service::Error::NoResult => SecretServiceError::NoDefaultCollection,
                    other => failed(other),
                })?;
            if collection.is_locked().map_err(failed)? {
                match prompting {
                    Prompting::Allowed => collection.unlock().map_err(failed)?,
                    // `create_item` on a locked collection would wait on a dialog nobody sees.
                    Prompting::Never => return Err(SecretServiceError::Locked),
                }
            }
            collection
                .create_item(
                    &format!("pdrive: Proton session of {}", account.as_str()),
                    attributes,
                    &secret,
                    true,
                    CONTENT_TYPE,
                )
                .map(|_| ())
                .map_err(failed)
        }
        _ => Err(SecretServiceError::Ambiguous),
    }
}

/// The session kept in the Secret Service, for one process at a time.
pub struct SecretServiceStore {
    _lock: SessionLock,
    access: SecretServiceAccess,
    prompting: Prompting,
    account: AccountName,
    session: Session,
}

#[derive(Debug, thiserror::Error)]
pub enum OpenSecretServiceStoreError {
    #[error("Not signed in: run `pdrive login` (or pass --session-file <PATH>).")]
    NotSignedIn,
    #[error(transparent)]
    Keyring(SecretServiceError),
}

impl SecretServiceStore {
    /// The stored session, under `lock`. Connects for the time of the reading only: a daemon
    /// that runs for weeks reconnects at each save instead of keeping a bus connection.
    pub fn open(
        lock: SessionLock,
        access: SecretServiceAccess,
        prompting: Prompting,
    ) -> Result<Self, OpenSecretServiceStoreError> {
        let service = connect(access).map_err(OpenSecretServiceStoreError::Keyring)?;
        let stored = find(&service, prompting)
            .map_err(OpenSecretServiceStoreError::Keyring)?
            .ok_or(OpenSecretServiceStoreError::NotSignedIn)?;
        Ok(Self {
            _lock: lock,
            access,
            prompting,
            account: stored.account,
            session: stored.session,
        })
    }

    #[must_use]
    pub fn account(&self) -> &AccountName {
        &self.account
    }
}

impl SessionStore for SecretServiceStore {
    fn load(&mut self) -> Result<Session, LoadSessionError> {
        Ok(self.session.clone())
    }

    fn save(&mut self, session: &Session) -> Result<(), SaveSessionError> {
        connect(self.access)
            .and_then(|service| write(&service, self.prompting, &self.account, session))
            .map_err(|error| SaveSessionError(Box::new(error)))?;
        self.session = session.clone();
        Ok(())
    }
}

/// The session stored now, if any (to keep its `ClientUID` across a new sign-in, or to see that
/// another account is signed in). Under `lock`, like every use of the item.
pub fn stored(
    _lock: &SessionLock,
    access: SecretServiceAccess,
    prompting: Prompting,
) -> Result<Option<StoredSession>, SecretServiceError> {
    find(&connect(access)?, prompting)
}

/// Stores the session of a new sign-in, replacing the item of the same account.
pub fn store(
    _lock: &SessionLock,
    access: SecretServiceAccess,
    account: &AccountName,
    session: &Session,
) -> Result<(), SecretServiceError> {
    write(&connect(access)?, Prompting::Allowed, account, session)
}

/// Removes every pdrive item (`pdrive logout`). `true` if there was one.
pub fn remove(
    _lock: &SessionLock,
    access: SecretServiceAccess,
) -> Result<bool, SecretServiceError> {
    let service = connect(access)?;
    let found = service
        .search_items(HashMap::from([(ATTRIBUTE_APPLICATION, APPLICATION)]))
        .map_err(failed)?;
    let items: Vec<_> = found.unlocked.into_iter().chain(found.locked).collect();
    for item in &items {
        item.delete().map_err(failed)?;
    }
    Ok(!items.is_empty())
}
