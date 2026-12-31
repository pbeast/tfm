//! The system's own `sftp-server`, started directly, so that no network and no account is needed.
//! A proxy can stand between it and the client, to make things go wrong. Also used by `tfm`.
#![allow(dead_code)]

use std::io::{Read, Write, pipe};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use tfm_core::sftp::Connection;
use tfm_core::sftp::client::Client;
use tfm_core::sftp::ssh::Resolved;

pub const VERSION: u8 = 2;
pub const OPEN: u8 = 3;
pub const READ: u8 = 5;
pub const WRITE: u8 = 6;
pub const READDIR: u8 = 12;
pub const RENAME: u8 = 18;
pub const STATUS: u8 = 101;
pub const NAME: u8 = 104;

/// What happens to a request on its way to the server.
pub enum Fate {
    Pass,
    /// The server doesn't get it, and this is the answer: a type, and what follows the number.
    Answer(u8, Vec<u8>),
    /// The connection ends.
    Cut,
}

fn sftp_server() -> std::process::Child {
    let places = ["/usr/libexec/sftp-server", "/usr/lib/openssh/sftp-server"];
    let program = places.iter().find(|p| Path::new(p).exists()).expect("no sftp-server");
    // It ends when its input does.
    Command::new(program).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap()
}

pub fn client() -> Client {
    let mut child = sftp_server();
    let (output, input) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
    thread::spawn(move || child.wait());
    Client::start(Box::new(input), Box::new(output)).unwrap()
}

fn receive(from: &mut dyn Read) -> Option<(u8, Vec<u8>)> {
    let mut head = [0; 5];
    from.read_exact(&mut head).ok()?;
    let length = u32::from_be_bytes(head[..4].try_into().unwrap()) as usize;
    let mut body = vec![0; length - 1];
    from.read_exact(&mut body).ok()?;
    Some((head[4], body))
}

fn send(to: &mut dyn Write, kind: u8, body: &[u8]) -> Option<()> {
    let mut packet = (body.len() as u32 + 1).to_be_bytes().to_vec();
    packet.push(kind);
    packet.extend(body);
    to.write_all(&packet).ok()
}

pub fn string(bytes: &[u8]) -> Vec<u8> {
    [&(bytes.len() as u32).to_be_bytes(), bytes].concat()
}

pub fn status(code: u32, message: &str) -> Fate {
    let body = [&code.to_be_bytes(), &string(message.as_bytes())[..], &string(b"")].concat();
    Fate::Answer(STATUS, body)
}

/// A client whose requests go through `fate`, which gets the type and what follows the number.
/// Without `extensions`, the server seems to have none.
pub fn client_through(
    extensions: bool,
    mut fate: impl FnMut(u8, &[u8]) -> Fate + Send + 'static,
) -> Client {
    let mut child = sftp_server();
    let (mut to_server, mut from_server) =
        (child.stdin.take().unwrap(), child.stdout.take().unwrap());
    let (client_input, to_client) = pipe().unwrap();
    let (mut from_client, client_output) = pipe().unwrap();
    let to_client = Arc::new(Mutex::new(Some(to_client)));
    let replies = to_client.clone();
    thread::spawn(move || {
        while let Some((kind, body)) = receive(&mut from_server) {
            let body = if kind == VERSION && !extensions { &body[..4] } else { &body[..] };
            let mut to = replies.lock().unwrap();
            if to.as_mut().and_then(|to| send(to, kind, body)).is_none() {
                break;
            }
        }
        replies.lock().unwrap().take();
    });
    thread::spawn(move || {
        let hello = receive(&mut from_client).unwrap();
        send(&mut to_server, hello.0, &hello.1);
        while let Some((kind, body)) = receive(&mut from_client) {
            let done = match fate(kind, &body[4..]) {
                Fate::Pass => send(&mut to_server, kind, &body),
                Fate::Answer(kind, answer) => {
                    let body = [&body[..4], &answer].concat();
                    to_client.lock().unwrap().as_mut().and_then(|to| send(to, kind, &body))
                }
                Fate::Cut => None,
            };
            if done.is_none() {
                break;
            }
        }
        to_client.lock().unwrap().take();
        let _ = child.kill();
        let _ = child.wait();
    });
    Client::start(Box::new(client_input), Box::new(client_output)).unwrap()
}

/// A connection to a server that calls itself `host`.
pub fn connection(host: &str, client: Client) -> Connection {
    let resolved = Resolved {
        user: "pavel".into(),
        host: host.into(),
        port: 22,
        strict: false,
        keys: Vec::new(),
        alias: None,
        attempts: 3,
        detaches: false,
    };
    Connection::from_client(client, resolved)
}
