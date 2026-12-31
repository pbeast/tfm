//! Passwords and passphrases for servers: where they are saved, and which question gets one.

use crate::ops::Secret;
use crate::sftp::prompt::Prompt;
use crate::sftp::ssh::{Ask, Resolved};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// How the user knows the place.
pub const STORE_NAME: &str =
    if cfg!(windows) { "Windows Credential Manager" } else { "the Keychain" };

/// What a secret is for.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum SecretKey {
    Password { user: String, host: String, port: u16 },
    Passphrase { key: PathBuf },
}

impl SecretKey {
    pub fn password(server: &Resolved) -> SecretKey {
        let Resolved { user, host, port, .. } = server;
        SecretKey::Password { user: user.clone(), host: host.to_lowercase(), port: *port }
    }

    /// The name of the entry in the store.
    #[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
    fn account(&self) -> String {
        match self {
            SecretKey::Password { user, host, port } => format!("{user}@{host}:{port}"),
            SecretKey::Passphrase { key } => format!("key:{}", key.display()),
        }
    }
}

pub trait SecretStore: Send + Sync {
    fn get(&self, key: &SecretKey) -> Result<Option<Secret>, String>;
    fn set(&self, key: &SecretKey, secret: &Secret) -> Result<(), String>;
    /// Does nothing if there is none.
    fn delete(&self, key: &SecretKey) -> Result<(), String>;
}

/// The user's Keychain, or Windows Credential Manager.
pub struct SystemStore;

#[cfg(any(windows, target_os = "macos"))]
impl SystemStore {
    fn entry(key: &SecretKey) -> Result<keyring::Entry, String> {
        keyring::Entry::new("tfm", &key.account()).map_err(|e| e.to_string())
    }
}

#[cfg(any(windows, target_os = "macos"))]
impl SecretStore for SystemStore {
    fn get(&self, key: &SecretKey) -> Result<Option<Secret>, String> {
        match SystemStore::entry(key)?.get_password() {
            Ok(secret) => Ok(Some(Secret(secret))),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }

    fn set(&self, key: &SecretKey, secret: &Secret) -> Result<(), String> {
        SystemStore::entry(key)?.set_password(&secret.0).map_err(|e| e.to_string())
    }

    fn delete(&self, key: &SecretKey) -> Result<(), String> {
        match SystemStore::entry(key)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(e.to_string()),
        }
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
impl SecretStore for SystemStore {
    fn get(&self, _key: &SecretKey) -> Result<Option<Secret>, String> {
        Ok(None)
    }

    fn set(&self, _key: &SecretKey, _secret: &Secret) -> Result<(), String> {
        Err("tfm can't save passwords on this system yet.".into())
    }

    fn delete(&self, _key: &SecretKey) -> Result<(), String> {
        Ok(())
    }
}

/// Keeps secrets for as long as it exists.
#[derive(Default)]
pub struct MemoryStore(Mutex<HashMap<SecretKey, Secret>>);

impl MemoryStore {
    fn all(&self) -> MutexGuard<'_, HashMap<SecretKey, Secret>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn len(&self) -> usize {
        self.all().len()
    }

    pub fn is_empty(&self) -> bool {
        self.all().is_empty()
    }
}

impl SecretStore for MemoryStore {
    fn get(&self, key: &SecretKey) -> Result<Option<Secret>, String> {
        Ok(self.all().get(key).cloned())
    }

    fn set(&self, key: &SecretKey, secret: &Secret) -> Result<(), String> {
        self.all().insert(key.clone(), secret.clone());
        Ok(())
    }

    fn delete(&self, key: &SecretKey) -> Result<(), String> {
        self.all().remove(key);
        Ok(())
    }
}

/// The saved secrets, and those that worked since tfm started, for connecting again.
#[derive(Clone)]
pub struct Vault {
    store: Arc<dyn SecretStore>,
    session: Arc<MemoryStore>,
}

impl Vault {
    pub fn new(store: Arc<dyn SecretStore>) -> Vault {
        Vault { store, session: Arc::default() }
    }

    /// If the store can't be read, there is nothing saved, and the user is asked.
    fn get(&self, key: &SecretKey) -> Option<Secret> {
        let known = self.session.get(key).ok().flatten();
        known.or_else(|| self.store.get(key).ok().flatten())
    }

    pub fn forget(&self, key: &SecretKey) -> Result<(), String> {
        self.session.all().remove(key);
        self.store.delete(key)
    }
}

/// What the user typed.
struct Typed {
    secret: Secret,
    save: bool,
    /// How many questions there were by then.
    asked: usize,
    /// For a passphrase: whether ssh doesn't ask again if it is wrong, but tries something else.
    last: bool,
}

/// Answers ssh's questions during one attempt to connect.
pub struct Answers {
    vault: Vault,
    /// The saved ones that were tried.
    used: HashSet<SecretKey>,
    typed: HashMap<SecretKey, Typed>,
    /// The questions so far, except about the server's key.
    asked: Vec<String>,
}

impl Answers {
    pub fn new(vault: Vault) -> Answers {
        Answers { vault, used: HashSet::new(), typed: HashMap::new(), asked: Vec::new() }
    }

    /// What the question is about, if that can be saved.
    fn key(&self, ask: &Ask) -> Option<SecretKey> {
        match &ask.prompt {
            // The server chooses the words of this form. So it counts only as long as the server
            // has asked for nothing else.
            Prompt::Password if ask.text.starts_with('(') => {
                let first = self.asked.iter().all(|text| *text == ask.text);
                first.then(|| SecretKey::password(&ask.resolved))
            }
            Prompt::Password => Some(SecretKey::password(&ask.resolved)),
            Prompt::Passphrase { key } => Some(SecretKey::Passphrase { key: key.into() }),
            Prompt::HostKey { .. } | Prompt::Other => None,
        }
    }

    /// The saved answer, but only once. `None` if the user has to be asked.
    pub fn saved(&mut self, ask: &Ask) -> Option<Secret> {
        let key = self.key(ask);
        if !matches!(ask.prompt, Prompt::HostKey { .. }) {
            self.asked.push(ask.text.clone());
        }
        let key = key.filter(|k| !self.used.contains(k) && !self.typed.contains_key(k))?;
        let secret = self.vault.get(&key)?;
        self.used.insert(key);
        Some(secret)
    }

    pub fn can_save(&self, ask: &Ask) -> bool {
        self.key(ask).is_some()
    }

    /// Whether an earlier answer to the same question didn't work.
    pub fn was_wrong(&self, ask: &Ask) -> bool {
        self.key(ask).is_some_and(|k| self.used.contains(&k) || self.typed.contains_key(&k))
    }

    /// Remembers what the user typed.
    pub fn given(&mut self, ask: &Ask, secret: Secret, save: bool) {
        if let Some(key) = self.key(ask) {
            let before = self.asked.iter().filter(|text| **text == ask.text).count();
            let passphrase = matches!(key, SecretKey::Passphrase { .. });
            // After an empty one, ssh doesn't ask again either.
            let last = passphrase && (before >= ask.resolved.attempts || secret.0.is_empty());
            self.typed.insert(key, Typed { secret, save, asked: self.asked.len(), last });
        }
    }

    /// Keeps what was typed, because it was right.
    pub fn signed_in(self) -> Result<(), String> {
        let mut result = Ok(());
        for (key, Typed { secret, save, asked, last }) in self.typed {
            // Signing in worked with something else, so this may have been wrong.
            if secret.0.is_empty() || (last && self.asked.len() > asked) {
                continue;
            }
            let _ = self.vault.session.set(&key, &secret);
            if save {
                result = result.and(self.vault.store.set(&key, &secret));
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(prompt: Prompt, text: &str) -> Ask {
        let resolved = Resolved {
            user: "deploy".into(),
            host: "Web".into(),
            port: 22,
            strict: false,
            keys: Vec::new(),
            alias: None,
            attempts: 3,
            detaches: false,
        };
        Ask { text: text.into(), prompt, resolved }
    }

    fn password() -> Ask {
        ask(Prompt::Password, "deploy@web's password: ")
    }

    fn interactive() -> Ask {
        ask(Prompt::Password, "(deploy@web) Password: ")
    }

    fn passphrase() -> Ask {
        ask(Prompt::Passphrase { key: "/k".into() }, "Enter passphrase for key '/k': ")
    }

    fn secret(s: &str) -> Secret {
        Secret(s.into())
    }

    fn web() -> SecretKey {
        SecretKey::password(&password().resolved)
    }

    fn vault() -> (Arc<MemoryStore>, Vault) {
        let store = Arc::new(MemoryStore::default());
        (store.clone(), Vault::new(store))
    }

    #[test]
    fn a_saved_password_is_used_once() {
        let (store, vault) = vault();
        store.set(&web(), &secret("pw")).unwrap();
        let mut answers = Answers::new(vault);
        assert!(!answers.was_wrong(&password()));
        assert_eq!(answers.saved(&password()), Some(secret("pw")));
        assert_eq!(answers.saved(&password()), None);
        assert!(answers.was_wrong(&password()) && answers.can_save(&password()));
    }

    #[test]
    fn other_questions_never_get_a_saved_secret() {
        let (store, vault) = vault();
        store.set(&web(), &secret("pw")).unwrap();
        let mut answers = Answers::new(vault);
        let empty = String::new;
        let host = Prompt::HostKey { host: empty(), key_type: empty(), fingerprint: empty() };
        for other in [ask(Prompt::Other, "Code: "), ask(host, "?")] {
            assert_eq!(answers.saved(&other), None);
            assert!(!answers.can_save(&other));
            answers.given(&other, secret("123"), true);
        }
        answers.signed_in().unwrap();
        assert_eq!(store.len(), 1);
    }

    #[test]
    fn nothing_is_saved_before_signing_in() {
        let (store, vault) = vault();
        let mut answers = Answers::new(vault.clone());
        answers.given(&password(), secret("typo"), true);
        drop(answers);
        assert_eq!(store.len(), 0);
        assert_eq!(Answers::new(vault).saved(&password()), None);
    }

    #[test]
    fn a_new_password_replaces_the_wrong_one() {
        let (store, vault) = vault();
        store.set(&web(), &secret("old")).unwrap();
        let mut answers = Answers::new(vault);
        answers.saved(&password());
        answers.given(&password(), secret("typo"), true);
        answers.given(&password(), secret("new"), true);
        answers.given(&passphrase(), secret("phrase"), true);
        answers.signed_in().unwrap();
        assert_eq!(store.get(&web()).unwrap(), Some(secret("new")));
        let key = SecretKey::Passphrase { key: "/k".into() };
        assert_eq!(store.get(&key).unwrap(), Some(secret("phrase")));
    }

    #[test]
    fn a_passphrase_that_may_be_wrong_is_not_saved() {
        // The user types this many passphrases, and then perhaps the password.
        let saved = |phrases: &[&str], then_password: bool| {
            let (store, vault) = vault();
            let mut answers = Answers::new(vault);
            for phrase in phrases {
                assert_eq!(answers.saved(&passphrase()), None);
                answers.given(&passphrase(), secret(phrase), true);
            }
            if then_password {
                answers.saved(&password());
                answers.given(&password(), secret("pw"), true);
            }
            answers.signed_in().unwrap();
            assert_eq!(store.get(&web()).unwrap().is_some(), then_password);
            store.get(&SecretKey::Passphrase { key: "/k".into() }).unwrap().map(|s| s.0)
        };
        // ssh would have asked again. It is a server that wants both, or another key's turn.
        assert_eq!(saved(&["right"], true).as_deref(), Some("right"));
        assert_eq!(saved(&["typo", "right"], true).as_deref(), Some("right"));
        // The third is the last one, whether it was right or not.
        assert_eq!(saved(&["a", "b", "c"], true), None);
        assert_eq!(saved(&["a", "b", "right"], false).as_deref(), Some("right"));
        // Nothing typed: ssh goes on with something else.
        assert_eq!(saved(&[""], true), None);
    }

    #[test]
    fn without_saving_it_is_kept_only_in_memory() {
        let (store, vault) = vault();
        let mut answers = Answers::new(vault.clone());
        answers.given(&password(), secret("pw"), false);
        answers.signed_in().unwrap();
        assert_eq!(store.len(), 0);
        assert_eq!(Answers::new(vault.clone()).saved(&password()), Some(secret("pw")));
        vault.forget(&web()).unwrap();
        assert_eq!(Answers::new(vault).saved(&password()), None);
    }

    #[test]
    fn the_interactive_question_counts_only_as_the_first() {
        let (store, vault) = vault();
        store.set(&web(), &secret("pw")).unwrap();
        let mut answers = Answers::new(vault.clone());
        assert_eq!(answers.saved(&interactive()), Some(secret("pw")));
        // Again after a wrong one.
        assert_eq!(answers.saved(&interactive()), None);
        assert!(answers.can_save(&interactive()) && answers.was_wrong(&interactive()));

        // The server decides about this text, and could ask for something else in the same words.
        let mut answers = Answers::new(vault);
        answers.saved(&ask(Prompt::Other, "(deploy@web) Code: "));
        assert_eq!(answers.saved(&interactive()), None);
        assert!(!answers.can_save(&interactive()));
    }

    #[test]
    fn names_in_the_store() {
        assert_eq!(web().account(), "deploy@web:22");
        assert_eq!(SecretKey::Passphrase { key: "/a b".into() }.account(), "key:/a b");
    }

    #[test]
    #[ignore = "uses the Keychain of whoever runs it"]
    fn system_store_round_trip() {
        let key = SecretKey::Passphrase { key: format!("/tfm-test-{}", std::process::id()).into() };
        assert_eq!(SystemStore.get(&key).unwrap(), None);
        SystemStore.set(&key, &secret("é1")).unwrap();
        SystemStore.set(&key, &secret("é2")).unwrap();
        assert_eq!(SystemStore.get(&key).unwrap(), Some(secret("é2")));
        SystemStore.delete(&key).unwrap();
        SystemStore.delete(&key).unwrap();
        assert_eq!(SystemStore.get(&key).unwrap(), None);
    }
}
