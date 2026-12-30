//! Files on servers, through the system's `ssh` and version 3 of the SFTP protocol.

pub mod address;
pub mod askpass;
pub mod client;
pub mod hosts;
pub mod prompt;
pub mod remote;
pub mod ssh;
mod wire;

use client::Client;
use ssh::{Resolved, Running};
use std::collections::HashMap;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

/// A server that tfm is signed in to. Dropping it ends the connection.
pub struct Connection {
    client: Client,
    resolved: Resolved,
    ssh: Mutex<Option<Running>>,
}

impl Connection {
    fn new(client: Client, resolved: Resolved, ssh: Option<Running>) -> Connection {
        Connection { client, resolved, ssh: Mutex::new(ssh) }
    }

    /// A connection that doesn't come from ssh, for tests.
    pub fn from_client(client: Client, resolved: Resolved) -> Connection {
        Connection::new(client, resolved, None)
    }

    /// Ends the connection, also for operations that still use it.
    fn close(&self) {
        self.client.close();
        self.ssh.lock().unwrap_or_else(PoisonError::into_inner).take();
    }

    pub fn client(&self) -> &Client {
        &self.client
    }

    pub fn resolved(&self) -> &Resolved {
        &self.resolved
    }
}

type Connections = HashMap<String, Arc<Connection>>;

/// The servers that tfm is connected to, by their names in paths. Clones share them.
#[derive(Clone, Default)]
pub struct Remotes(Arc<Mutex<Connections>>);

impl Remotes {
    fn with<T>(&self, f: impl FnOnce(&mut Connections) -> T) -> T {
        f(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }

    pub fn insert(&self, name: &str, connection: Connection) {
        // The old one is dropped without holding up others.
        let _old = self.with(|all| all.insert(name.into(), Arc::new(connection)));
    }

    pub fn get(&self, name: &str) -> io::Result<Arc<Connection>> {
        let found = self.with(|all| all.get(name).cloned());
        found.filter(|c| !c.client.is_closed()).ok_or_else(|| {
            let error = Disconnected { server: name.into(), lost: false, aside: None };
            io::Error::new(io::ErrorKind::NotConnected, error)
        })
    }

    pub fn is_connected(&self, name: &str) -> bool {
        self.get(name).is_ok()
    }

    /// The servers with a connection, in alphabetical order.
    pub fn names(&self) -> Vec<String> {
        let mut names: Vec<_> = self.with(|all| {
            all.iter().filter(|(_, c)| !c.client.is_closed()).map(|(n, _)| n.clone()).collect()
        });
        names.sort();
        names
    }

    /// The folder of a server where the user's files are.
    pub fn home(&self, name: &str) -> io::Result<Vec<u8>> {
        let connection = self.get(name)?;
        let home = connection.client.real_path(b".");
        home.map_err(|e| if connection.client.is_closed() { lost(name) } else { e })
    }

    pub fn disconnect(&self, name: &str) {
        if let Some(old) = self.with(|all| all.remove(name)) {
            old.close();
        }
    }

    pub fn disconnect_all(&self) {
        for (_, old) in self.with(std::mem::take) {
            old.close();
        }
    }
}

/// The reason of an error that a new connection would solve.
#[derive(Debug)]
struct Disconnected {
    server: String,
    /// Whether there was a connection.
    lost: bool,
    /// See [`set_aside`].
    aside: Option<PathBuf>,
}

impl fmt::Display for Disconnected {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let server = &self.server;
        if self.lost {
            write!(f, "The connection to {server} was lost.")
        } else {
            write!(f, "Not connected to {server}.")
        }
    }
}

impl std::error::Error for Disconnected {}

fn lost(server: &str) -> io::Error {
    lost_with(server, None)
}

fn lost_with(server: &str, aside: Option<PathBuf>) -> io::Error {
    let error = Disconnected { server: server.into(), lost: true, aside };
    io::Error::new(io::ErrorKind::ConnectionAborted, error)
}

/// An error that left the old file under another name.
#[derive(Debug)]
struct SetAside {
    reason: io::Error,
    name: PathBuf,
}

impl fmt::Display for SetAside {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.reason.fmt(f)
    }
}

impl std::error::Error for SetAside {}

/// The name that a file to replace may have now, if replacing it failed halfway.
pub fn set_aside(e: &io::Error) -> Option<&Path> {
    let error = e.get_ref()?;
    if let Some(error) = error.downcast_ref::<Disconnected>() {
        return error.aside.as_deref();
    }
    error.downcast_ref::<SetAside>().map(|e| &*e.name)
}

/// The server to connect to again, if something failed only because of that.
pub fn disconnected_server(e: &io::Error) -> Option<&str> {
    let error = e.get_ref()?.downcast_ref::<Disconnected>()?;
    Some(&error.server)
}
