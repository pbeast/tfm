//! Requests to an SFTP server. Any number of threads can use a [`Client`] at once: requests have
//! numbers, and one thread hands out the replies.

use super::wire::*;
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;

pub use super::wire::Attrs;

/// What every server has to support for one read or write.
const CHUNK: usize = 32 * 1024;
/// Requests under way for one file, so that a slow line doesn't have to wait for each reply.
const WINDOW: usize = 64;
/// OpenSSH's own limit.
const MAX_PACKET: usize = 256 * 1024;

const POSIX_RENAME: &str = "posix-rename@openssh.com";
const FSYNC: &str = "fsync@openssh.com";

const READING: u32 = 1;
/// Writing, creating, and failing if the file exists.
const CREATING: u32 = 2 | 8 | 32;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirEntry {
    pub name: Vec<u8>,
    pub attrs: Attrs,
}

type Reply = (u8, Vec<u8>);

/// The requests that wait for a reply, or `None` once the connection is closed.
type Waiting = Mutex<Option<HashMap<u32, Sender<Reply>>>>;

pub struct Client {
    output: Mutex<Box<dyn Write + Send>>,
    waiting: Arc<Waiting>,
    next: AtomicU32,
    extensions: HashSet<String>,
}

fn lock<T: ?Sized>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn closed() -> io::Error {
    io::Error::new(io::ErrorKind::ConnectionAborted, "The connection to the server was lost.")
}

fn no_sftp() -> io::Error {
    let text = "The server sent text instead of SFTP. A login script there may print something.";
    io::Error::new(io::ErrorKind::InvalidData, text)
}

/// The type of the next packet and what follows it.
fn receive(input: &mut dyn Read) -> io::Result<Reply> {
    let mut length = [0; 4];
    input.read_exact(&mut length)?;
    let length = u32::from_be_bytes(length) as usize;
    if length == 0 || length > MAX_PACKET {
        return Err(invalid());
    }
    let mut kind = [0];
    input.read_exact(&mut kind)?;
    let mut body = vec![0; length - 1];
    input.read_exact(&mut body)?;
    Ok((kind[0], body))
}

fn send(output: &mut dyn Write, kind: u8, body: &[u8]) -> io::Result<()> {
    let mut packet = Vec::with_capacity(body.len() + 5);
    packet.extend((body.len() as u32 + 1).to_be_bytes());
    packet.push(kind);
    packet.extend(body);
    output.write_all(&packet)?;
    output.flush()
}

/// A request whose reply hasn't been looked at.
struct Pending(Receiver<Reply>);

impl Pending {
    /// The body of the reply, which has to be of this type. A status is an error.
    fn wait(self, wanted: u8) -> io::Result<Vec<u8>> {
        let (kind, body) = self.0.recv().map_err(|_| closed())?;
        match kind {
            _ if kind == wanted => Ok(body),
            STATUS => Err(status(&body)?.unwrap_or_else(invalid)),
            _ => Err(invalid()),
        }
    }

    /// For requests that only succeed or fail.
    fn done(self) -> io::Result<()> {
        status(&self.wait(STATUS)?)?.map_or(Ok(()), Err)
    }
}

/// The error in a status, or `None` for success.
fn status(body: &[u8]) -> io::Result<Option<io::Error>> {
    let mut fields = Fields(body);
    let code = fields.u32()?;
    let text = String::from_utf8_lossy(fields.string().unwrap_or_default());
    let text: String = text.chars().map(|c| if c.is_control() { '\u{fffd}' } else { c }).collect();
    let kind = match code {
        0 => return Ok(None),
        1 => io::ErrorKind::UnexpectedEof,
        2 => io::ErrorKind::NotFound,
        3 => io::ErrorKind::PermissionDenied,
        6 | 7 => return Ok(Some(closed())),
        8 => io::ErrorKind::Unsupported,
        _ => io::ErrorKind::Other,
    };
    let silent = text.is_empty() || text == "Failure";
    let text = if silent { "The server refused this without saying why.".into() } else { text };
    Ok(Some(io::Error::new(kind, text)))
}

fn is_end(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::UnexpectedEof
}

impl Client {
    /// Greets the server. The connection ends when the client is dropped and `output` with it.
    pub fn start(
        mut input: Box<dyn Read + Send>,
        mut output: Box<dyn Write + Send>,
    ) -> io::Result<Client> {
        send(&mut *output, INIT, &3u32.to_be_bytes()).map_err(|_| closed())?;
        let (kind, body) = receive(&mut *input).map_err(|e| match e.kind() {
            io::ErrorKind::InvalidData => no_sftp(),
            _ => closed(),
        })?;
        if kind != VERSION {
            return Err(no_sftp());
        }
        let mut fields = Fields(&body);
        if fields.u32()? < 3 {
            return Err(io::Error::other("The server's SFTP version is too old."));
        }
        let mut extensions = HashSet::new();
        while !fields.0.is_empty() {
            extensions.insert(String::from_utf8_lossy(fields.string()?).into_owned());
            fields.string()?;
        }

        let waiting: Arc<Waiting> = Arc::new(Mutex::new(Some(HashMap::new())));
        let replies = waiting.clone();
        thread::spawn(move || {
            while let Ok((kind, body)) = receive(&mut *input) {
                let Some((id, rest)) = body.split_first_chunk() else { break };
                let id = u32::from_be_bytes(*id);
                let request = lock(&replies).as_mut().and_then(|w| w.remove(&id));
                if let Some(request) = request {
                    // Nobody may be interested any more.
                    let _ = request.send((kind, rest.to_vec()));
                }
            }
            // Wakes everyone who waits.
            lock(&replies).take();
        });
        Ok(Client { output: Mutex::new(output), waiting, next: AtomicU32::new(0), extensions })
    }

    /// Ends all requests, also those that the server never answers.
    pub fn close(&self) {
        lock(&self.waiting).take();
    }

    pub fn is_closed(&self) -> bool {
        lock(&self.waiting).is_none()
    }

    pub fn has(&self, extension: &str) -> bool {
        self.extensions.contains(extension)
    }

    fn request(&self, kind: u8, fill: impl FnOnce(Body) -> Body) -> io::Result<Pending> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (sender, receiver) = mpsc::channel();
        lock(&self.waiting).as_mut().ok_or_else(closed)?.insert(id, sender);
        let body = fill(Body::default().u32(id));
        if send(&mut **lock(&self.output), kind, &body.0).is_err() {
            // Nothing gets there any more, so nobody needs to wait for a reply.
            lock(&self.waiting).take();
            return Err(closed());
        }
        Ok(Pending(receiver))
    }

    fn on_path(&self, kind: u8, path: &[u8]) -> io::Result<Pending> {
        self.request(kind, |b| b.string(path))
    }

    fn one_name(&self, kind: u8, path: &[u8]) -> io::Result<Vec<u8>> {
        let body = self.on_path(kind, path)?.wait(NAME)?;
        let mut fields = Fields(&body);
        if fields.u32()? == 0 {
            return Err(invalid());
        }
        fields.string().map(<[u8]>::to_vec)
    }

    pub fn real_path(&self, path: &[u8]) -> io::Result<Vec<u8>> {
        self.one_name(REALPATH, path)
    }

    /// Where a link leads, as it is stored.
    pub fn read_link(&self, path: &[u8]) -> io::Result<Vec<u8>> {
        self.one_name(READLINK, path)
    }

    /// Everything in a folder, without "." and "..".
    pub fn list(&self, dir: &[u8]) -> io::Result<Vec<DirEntry>> {
        let handle = self.handle(self.on_path(OPENDIR, dir)?)?;
        let mut entries = Vec::new();
        loop {
            let body = match self.request(READDIR, |b| b.string(&handle.id))?.wait(NAME) {
                Ok(body) => body,
                Err(e) if is_end(&e) => return Ok(entries),
                Err(e) => return Err(e),
            };
            let mut fields = Fields(&body);
            for _ in 0..fields.u32()? {
                let name = fields.string()?.to_vec();
                // The same as text for people.
                fields.string()?;
                let attrs = fields.attrs()?;
                if name != b"." && name != b".." {
                    entries.push(DirEntry { name, attrs });
                }
            }
        }
    }

    /// Follows links.
    pub fn stat(&self, path: &[u8]) -> io::Result<Attrs> {
        Fields(&self.on_path(STAT, path)?.wait(ATTRS)?).attrs()
    }

    pub fn lstat(&self, path: &[u8]) -> io::Result<Attrs> {
        Fields(&self.on_path(LSTAT, path)?.wait(ATTRS)?).attrs()
    }

    /// Like `stat` for each, but without waiting for one after the other.
    pub fn stat_all(&self, paths: &[Vec<u8>]) -> Vec<io::Result<Attrs>> {
        let requests: Vec<_> = paths.iter().map(|p| self.on_path(STAT, p)).collect();
        let attrs = |request: io::Result<Pending>| Fields(&request?.wait(ATTRS)?).attrs();
        requests.into_iter().map(attrs).collect()
    }

    pub fn set_attrs(&self, path: &[u8], attrs: &Attrs) -> io::Result<()> {
        self.request(SETSTAT, |b| b.string(path).attrs(attrs))?.done()
    }

    pub fn make_dir(&self, path: &[u8], mode: u32) -> io::Result<()> {
        let attrs = Attrs { mode: Some(mode), ..Attrs::default() };
        self.request(MKDIR, |b| b.string(path).attrs(&attrs))?.done()
    }

    pub fn remove_dir(&self, path: &[u8]) -> io::Result<()> {
        self.on_path(RMDIR, path)?.done()
    }

    /// Removes a file or a link.
    pub fn remove(&self, path: &[u8]) -> io::Result<()> {
        self.on_path(REMOVE, path)?.done()
    }

    /// Fails if `to` exists.
    pub fn rename(&self, from: &[u8], to: &[u8]) -> io::Result<()> {
        self.request(RENAME, |b| b.string(from).string(to))?.done()
    }

    /// Replaces `to` if it exists. Only for servers that have this extension.
    pub fn posix_rename(&self, from: &[u8], to: &[u8]) -> io::Result<()> {
        self.request(EXTENDED, |b| b.string(POSIX_RENAME.as_bytes()).string(from).string(to))?
            .done()
    }

    pub fn symlink(&self, target: &[u8], link: &[u8]) -> io::Result<()> {
        // OpenSSH has them in this order, unlike the standard, and others follow it.
        self.request(SYMLINK, |b| b.string(target).string(link))?.done()
    }

    fn handle(&self, request: Pending) -> io::Result<Handle<'_>> {
        let id = Fields(&request.wait(HANDLE)?).string()?.to_vec();
        Ok(Handle { client: self, id, open: true })
    }

    fn open_with(&self, path: &[u8], flags: u32, attrs: Attrs) -> io::Result<Handle<'_>> {
        self.handle(self.request(OPEN, |b| b.string(path).u32(flags).attrs(&attrs))?)
    }

    pub fn open(&self, path: &[u8]) -> io::Result<RemoteReader<'_>> {
        let handle = self.open_with(path, READING, Attrs::default())?;
        let size = self.on_path(FSTAT, &handle.id)?;
        Ok(RemoteReader {
            handle,
            size: Some(size),
            received: 0,
            requested: 0,
            window: 2,
            requests: VecDeque::new(),
            data: Vec::new(),
            used: 0,
            ended: false,
        })
    }

    /// Creates a file, and fails if there is one.
    pub fn create_new(&self, path: &[u8], mode: u32) -> io::Result<RemoteWriter<'_>> {
        let attrs = Attrs { mode: Some(mode), ..Attrs::default() };
        let handle = self.open_with(path, CREATING, attrs)?;
        Ok(RemoteWriter { handle, offset: 0, requests: VecDeque::new() })
    }
}

/// An open file or folder on the server.
struct Handle<'a> {
    client: &'a Client,
    id: Vec<u8>,
    open: bool,
}

impl Handle<'_> {
    fn close(&mut self) -> io::Result<Pending> {
        self.open = false;
        self.client.on_path(CLOSE, &self.id)
    }
}

impl Drop for Handle<'_> {
    fn drop(&mut self) {
        if self.open {
            let _ = self.close();
        }
    }
}

/// Reads a file from its start.
pub struct RemoteReader<'a> {
    handle: Handle<'a>,
    /// The request for the size of the file at the start.
    size: Option<Pending>,
    received: u64,
    /// Up to where the file was asked for.
    requested: u64,
    /// How many requests may be under way. Grows, so that small files take only a few.
    window: usize,
    /// Offset, length and request, in the order of the file.
    requests: VecDeque<(u64, u32, Pending)>,
    data: Vec<u8>,
    used: usize,
    ended: bool,
}

impl RemoteReader<'_> {
    fn ask(&self, offset: u64, length: u32) -> io::Result<(u64, u32, Pending)> {
        let id = &self.handle.id;
        let request = self.handle.client.request(READ, |b| b.string(id).u64(offset).u32(length))?;
        Ok((offset, length, request))
    }

    fn next_data(&mut self) -> io::Result<()> {
        while self.requests.len() < self.window {
            let request = self.ask(self.requested, CHUNK as u32)?;
            self.requests.push_back(request);
            self.requested += CHUNK as u64;
        }
        self.window = (self.window * 2).min(WINDOW);
        let Some((offset, length, request)) = self.requests.pop_front() else { return Ok(()) };
        let body = match request.wait(DATA) {
            Ok(body) => body,
            Err(e) if is_end(&e) => {
                self.ended = true;
                self.requests.clear();
                return self.check_size();
            }
            Err(e) => return Err(e),
        };
        let data = Fields(&body).string()?;
        let got = data.len() as u32;
        if got == 0 || got > length {
            return Err(invalid());
        }
        if got < length {
            let rest = self.ask(offset + u64::from(got), length - got)?;
            self.requests.push_front(rest);
        }
        self.data = data.to_vec();
        self.received += u64::from(got);
        self.used = 0;
        Ok(())
    }

    /// Fails if the server has ended the file before its end. A file may shrink or grow meanwhile,
    /// and some servers don't tell its size.
    fn check_size(&mut self) -> io::Result<()> {
        let size = |request: Pending| Fields(&request.wait(ATTRS)?).attrs().map(|a| a.size);
        let expected = self.size.take().and_then(|r| size(r).ok().flatten()).unwrap_or(0);
        if self.received >= expected {
            return Ok(());
        }
        let now = size(self.handle.client.on_path(FSTAT, &self.handle.id)?)?;
        if now.is_some_and(|now| self.received >= now) {
            return Ok(());
        }
        Err(io::Error::other("The server ended the file too early."))
    }
}

impl Read for RemoteReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.used == self.data.len() && !self.ended {
            self.next_data()?;
        }
        let rest = &self.data[self.used..];
        let n = rest.len().min(buf.len());
        buf[..n].copy_from_slice(&rest[..n]);
        self.used += n;
        Ok(n)
    }
}

/// Writes a new file from its start. It is complete only after [`RemoteWriter::finish`].
pub struct RemoteWriter<'a> {
    handle: Handle<'a>,
    offset: u64,
    requests: VecDeque<Pending>,
}

impl RemoteWriter<'_> {
    /// Waits until everything is on the server, and returns the size of the file there.
    pub fn finish(mut self) -> io::Result<u64> {
        self.flush()?;
        let client = self.handle.client;
        let id = self.handle.id.clone();
        if client.has(FSYNC) {
            let request = client.request(EXTENDED, |b| b.string(FSYNC.as_bytes()).string(&id))?;
            match request.done() {
                Err(e) if e.kind() == io::ErrorKind::Unsupported => {}
                result => result?,
            }
        }
        let attrs = Fields(&client.on_path(FSTAT, &id)?.wait(ATTRS)?).attrs()?;
        self.handle.close()?.done()?;
        attrs.size.ok_or_else(invalid)
    }
}

impl Write for RemoteWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let part = &buf[..buf.len().min(CHUNK)];
        if part.is_empty() {
            return Ok(0);
        }
        if self.requests.len() >= WINDOW
            && let Some(request) = self.requests.pop_front()
        {
            request.done()?;
        }
        let (id, offset) = (&self.handle.id, self.offset);
        let request =
            self.handle.client.request(WRITE, |b| b.string(id).u64(offset).string(part))?;
        self.requests.push_back(request);
        self.offset += part.len() as u64;
        Ok(part.len())
    }

    /// Waits until the server has confirmed everything.
    fn flush(&mut self) -> io::Result<()> {
        while let Some(request) = self.requests.pop_front() {
            request.done()?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sftp::wire::{ATTRS, DATA, HANDLE, OPEN, READ, STAT, STATUS, VERSION};
    use std::io::{PipeReader, PipeWriter, pipe};
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    /// The server's side of a connection.
    struct Peer {
        input: PipeReader,
        output: PipeWriter,
    }

    impl Peer {
        /// The type of the next packet and what follows it.
        fn receive(&mut self) -> Option<(u8, Vec<u8>)> {
            let mut head = [0; 5];
            self.input.read_exact(&mut head).ok()?;
            let length = u32::from_be_bytes(head[..4].try_into().unwrap()) as usize;
            let mut body = vec![0; length - 1];
            self.input.read_exact(&mut body).ok()?;
            Some((head[4], body))
        }

        fn send(&mut self, kind: u8, body: &[u8]) {
            let length = body.len() as u32 + 1;
            self.output.write_all(&length.to_be_bytes()).unwrap();
            self.output.write_all(&[kind]).unwrap();
            self.output.write_all(body).unwrap();
        }
    }

    /// A client whose server does what `script` says, after greeting it without extensions.
    fn client(script: impl FnOnce(&mut Peer) + Send + 'static) -> Client {
        let (input, their_output) = pipe().unwrap();
        let (their_input, output) = pipe().unwrap();
        thread::spawn(move || {
            let mut peer = Peer { input: their_input, output: their_output };
            peer.receive().unwrap();
            peer.send(VERSION, &3u32.to_be_bytes());
            script(&mut peer);
        });
        Client::start(Box::new(input), Box::new(output)).unwrap()
    }

    fn sized(id: &[u8], size: u64) -> Vec<u8> {
        [id, &1u32.to_be_bytes(), &size.to_be_bytes()].concat()
    }

    fn string(bytes: &[u8]) -> Vec<u8> {
        [&(bytes.len() as u32).to_be_bytes(), bytes].concat()
    }

    #[test]
    fn replies_in_another_order_reach_their_requests() {
        let client = client(|peer| {
            let (one, two) = (peer.receive().unwrap(), peer.receive().unwrap());
            assert_eq!((one.0, two.0), (STAT, STAT));
            for (_, body) in [two, one] {
                // The size is the last letter of the path.
                peer.send(ATTRS, &sized(&body[..4], u64::from(*body.last().unwrap())));
            }
            peer.receive();
        });
        thread::scope(|s| {
            for name in [b"/a", b"/b"] {
                let client = &client;
                s.spawn(move || {
                    let size = client.stat(name).unwrap().size;
                    assert_eq!(size, Some(u64::from(name[1])));
                });
            }
        });
    }

    #[test]
    fn a_short_read_is_continued() {
        let content: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
        let sent = content.clone();
        let client = client(move |peer| {
            while let Some((kind, body)) = peer.receive() {
                let id = &body[..4];
                match kind {
                    OPEN => peer.send(HANDLE, &[id, &string(b"h")[..]].concat()),
                    READ => {
                        let offset = u64::from_be_bytes(body[9..17].try_into().unwrap()) as usize;
                        let wanted = u32::from_be_bytes(body[17..21].try_into().unwrap()) as usize;
                        match sent.get(offset..) {
                            Some(rest) if !rest.is_empty() => {
                                let data = string(&rest[..rest.len().min(1000).min(wanted)]);
                                peer.send(DATA, &[id, &data[..]].concat());
                            }
                            _ => peer.send(STATUS, &status(id, 1, "")),
                        }
                    }
                    _ => peer.send(STATUS, &status(id, 0, "")),
                }
            }
        });
        let mut got = Vec::new();
        client.open(b"/f").unwrap().read_to_end(&mut got).unwrap();
        assert!(got == content, "{} bytes instead of {}", got.len(), content.len());
    }

    fn status(id: &[u8], code: u32, message: &str) -> Vec<u8> {
        [id, &code.to_be_bytes(), &string(message.as_bytes()), &string(b"")].concat()
    }

    #[test]
    fn text_instead_of_sftp_is_explained() {
        let (input, mut their_output) = pipe().unwrap();
        let (_their_input, output) = pipe().unwrap();
        their_output.write_all(b"Welcome to web!\n").unwrap();
        let e = Client::start(Box::new(input), Box::new(output)).err().unwrap();
        assert_eq!(
            e.to_string(),
            "The server sent text instead of SFTP. A login script there may print something."
        );
    }

    #[test]
    fn a_closed_connection_ends_all_waiting_requests() {
        let client = client(|peer| {
            peer.receive();
            peer.receive();
        });
        let (sender, results) = mpsc::channel();
        thread::scope(|s| {
            for _ in 0..2 {
                let (client, sender) = (&client, sender.clone());
                s.spawn(move || sender.send(client.stat(b"/").unwrap_err().kind()).unwrap());
            }
            for _ in 0..2 {
                let kind = results.recv_timeout(Duration::from_secs(1)).unwrap();
                assert_eq!(kind, io::ErrorKind::ConnectionAborted);
            }
        });
        assert!(client.is_closed());
        assert_eq!(client.stat(b"/").unwrap_err().kind(), io::ErrorKind::ConnectionAborted);
    }

    #[test]
    fn an_older_server_without_extensions_works() {
        let client = client(|peer| {
            let (_, body) = peer.receive().unwrap();
            peer.send(ATTRS, &sized(&body[..4], 7));
            peer.receive();
        });
        assert!(!client.has("posix-rename@openssh.com"));
        assert_eq!(client.stat(b"/").unwrap().size, Some(7));
    }

    #[test]
    fn a_servers_message_cannot_disturb_the_terminal() {
        let client = client(|peer| {
            let (_, body) = peer.receive().unwrap();
            peer.send(STATUS, &status(&body[..4], 4, "no\x1b[2J space"));
            peer.receive();
        });
        assert_eq!(client.stat(b"/").unwrap_err().to_string(), "no\u{fffd}[2J space");
    }

    #[test]
    fn a_reply_that_is_cut_off_is_an_error() {
        let client = client(|peer| {
            let (_, body) = peer.receive().unwrap();
            // Says that a size follows, but it doesn't.
            peer.send(ATTRS, &[&body[..4], &1u32.to_be_bytes()].concat());
            peer.receive();
        });
        assert_eq!(client.stat(b"/").unwrap_err().kind(), io::ErrorKind::InvalidData);
    }
}
