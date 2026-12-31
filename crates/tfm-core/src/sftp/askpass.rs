//! How ssh asks tfm. ssh starts the program in `SSH_ASKPASS` with the question as its argument, and
//! reads the answer from what it prints. That program is tfm itself: it passes the question on to
//! the tfm that started ssh, over a channel that only this user can open.

use crate::ops::Secret;
use std::io::{self, Read, Write};
use std::process::ExitCode;
use std::time::Duration;

/// Says where the channel is, and proves that the question comes from the ssh that tfm started.
pub const VARIABLE: &str = "TFM_ASKPASS";

/// No question is nearly as long.
const MAX_TEXT: u32 = 64 * 1024;

#[cfg(unix)]
mod system {
    use std::io;
    use std::os::unix::net::{UnixListener, UnixStream};

    pub type Stream = UnixStream;

    pub struct Listener {
        listener: UnixListener,
        /// Only the user can enter it.
        dir: tempfile::TempDir,
    }

    impl Listener {
        pub fn new() -> io::Result<Listener> {
            let dir = tempfile::Builder::new().prefix("tfm-").tempdir()?;
            let listener = UnixListener::bind(dir.path().join("ask"))?;
            listener.set_nonblocking(true)?;
            Ok(Listener { listener, dir })
        }

        pub fn address(&self) -> io::Result<String> {
            let path = self.dir.path().join("ask");
            path.into_os_string().into_string().map_err(|_| {
                io::Error::other("The name of the folder for temporary files isn't text.")
            })
        }

        pub fn accept(&self) -> io::Result<Stream> {
            self.listener.accept().map(|(stream, _)| stream)
        }
    }

    pub fn connect(address: &str) -> io::Result<Stream> {
        UnixStream::connect(address)
    }
}

#[cfg(not(unix))]
mod system {
    use std::io;
    use std::net::{Ipv4Addr, TcpListener, TcpStream};

    pub type Stream = TcpStream;

    /// Only this computer can reach it, and only with the token does it answer.
    pub struct Listener(TcpListener);

    impl Listener {
        pub fn new() -> io::Result<Listener> {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
            listener.set_nonblocking(true)?;
            Ok(Listener(listener))
        }

        pub fn address(&self) -> io::Result<String> {
            self.0.local_addr().map(|a| a.to_string())
        }

        pub fn accept(&self) -> io::Result<Stream> {
            self.0.accept().map(|(stream, _)| stream)
        }
    }

    pub fn connect(address: &str) -> io::Result<Stream> {
        TcpStream::connect(address)
    }
}

/// Where the questions of one ssh arrive.
pub struct Channel {
    listener: system::Listener,
    token: String,
}

/// A question that waits for its answer.
pub struct Question {
    pub text: String,
    stream: system::Stream,
}

impl Channel {
    pub fn new() -> io::Result<Channel> {
        let mut bytes = [0u8; 16];
        getrandom::fill(&mut bytes).map_err(|e| io::Error::other(e.to_string()))?;
        let token = bytes.iter().map(|b| format!("{b:02x}")).collect();
        Ok(Channel { listener: system::Listener::new()?, token })
    }

    /// The value of [`VARIABLE`] for ssh.
    pub fn variable(&self) -> io::Result<String> {
        Ok(format!("{} {}", self.listener.address()?, self.token))
    }

    /// The next question, if there is one now.
    pub fn poll(&self) -> Option<Question> {
        let stream = self.listener.accept().ok()?;
        // Whoever has no token, or doesn't go on, gets no answer.
        self.receive(stream).ok().flatten()
    }

    fn receive(&self, mut stream: system::Stream) -> io::Result<Option<Question>> {
        // On some systems it is like the listener at first.
        stream.set_nonblocking(false)?;
        stream.set_read_timeout(Some(Duration::from_secs(2)))?;
        let mut token = vec![0; self.token.len()];
        stream.read_exact(&mut token)?;
        if token != self.token.as_bytes() {
            return Ok(None);
        }
        let mut length = [0; 4];
        stream.read_exact(&mut length)?;
        let length = u32::from_be_bytes(length);
        if length > MAX_TEXT {
            return Ok(None);
        }
        let mut text = vec![0; length as usize];
        stream.read_exact(&mut text)?;
        Ok(Some(Question { text: String::from_utf8_lossy(&text).into_owned(), stream }))
    }
}

impl Question {
    /// Without an answer, ssh gives up. If ssh is gone already, nothing happens.
    pub fn answer(mut self, answer: &Secret) {
        let _ = self.stream.write_all(format!("+{}", answer.0).as_bytes());
    }
}

/// If ssh started this program to ask something, does that and returns how to end.
pub fn answer_if_asked() -> Option<ExitCode> {
    let channel = std::env::var(VARIABLE).ok()?;
    let question = std::env::args_os().nth(1).unwrap_or_default();
    let answered = ask(&channel, &question.to_string_lossy()).is_ok_and(|()| true);
    Some(if answered { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

fn ask(channel: &str, question: &str) -> io::Result<()> {
    let (address, token) =
        channel.rsplit_once(' ').ok_or_else(|| io::Error::other("no address"))?;
    let mut stream = system::connect(address)?;
    let length = question.len() as u32;
    stream.write_all(&[token.as_bytes(), &length.to_be_bytes(), question.as_bytes()].concat())?;
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer)?;
    let answer = answer.strip_prefix(b"+").ok_or_else(|| io::Error::other("no answer"))?;
    let mut out = io::stdout();
    out.write_all(answer)?;
    out.write_all(b"\n")?;
    out.flush()
}
