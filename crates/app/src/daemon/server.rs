//! The player's side of the socket.

use std::fs;
use std::io;
use std::net::Shutdown;
use std::os::unix::fs::FileTypeExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::Mode;
use rustix::process::umask;

use super::{Answer, ExeId, Hello, Request, start, wire};
use crate::consts::SOCKET_FILE_NAME;
use crate::event::{AppEvent, Asked, FrontEvent, FrontId, Opened, Reply};
use crate::link::{TerminalInfo, ToCore};
use crate::worker::Worker;

/// How long a process that connects may take to introduce itself. Its terminal can take a
/// second to answer what it can do.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
/// Wait after a connection that could not be served, such as for too many open files, which would
/// fail again at once.
const ACCEPT_RETRY: Duration = Duration::from_millis(100);

/// What a process that connects is compared with.
pub struct Identity {
    pub exe: ExeId,
    pub config_file: PathBuf,
    pub config_explicit: bool,
}

/// The socket of a player that starts: who connects already waits for its answers.
pub struct Listener {
    listener: UnixListener,
    path: PathBuf,
}

impl Listener {
    /// Only with the data dir's lock held, which makes a socket found there a leftover, and before
    /// other threads run.
    pub fn bind(data_dir: &Path) -> io::Result<Self> {
        let path = data_dir.join(SOCKET_FILE_NAME);
        if fs::symlink_metadata(&path).is_ok_and(|file| file.file_type().is_socket()) {
            fs::remove_file(&path)?;
        }
        // From the start for this user alone, as a connection made before a change of mode stays.
        // The mask is the whole process's, which has no other thread yet.
        let mask = umask(Mode::RWXG | Mode::RWXO | Mode::XUSR);
        let listener = UnixListener::bind(&path);
        umask(mask);
        Ok(Self { listener: listener?, path })
    }

    /// Leaves the connection queued for the server to accept.
    pub fn client_waiting(&self, timeout: Duration) -> bool {
        let mut fds = [PollFd::new(&self.listener, PollFlags::IN)];
        let timeout = Timespec::try_from(timeout).unwrap();
        !matches!(poll(&mut fds, Some(&timeout)), Ok(0))
    }
}

pub struct Server {
    path: PathBuf,
    /// The threads writing to terminals; each ends once its terminal's sender is gone.
    writers: Arc<Mutex<Vec<Worker>>>,
}

impl Server {
    pub fn start(
        Listener { listener, path }: Listener,
        identity: Identity,
        tx: Sender<AppEvent>,
    ) -> io::Result<Self> {
        let writers = Arc::<Mutex<Vec<Worker>>>::default();
        let server = Self { path, writers: Arc::clone(&writers) };
        let identity = Arc::new(identity);
        // Left to process exit, as nothing interrupts `accept`.
        thread::Builder::new().name("listen".into()).spawn(move || {
            for stream in listener.incoming() {
                let served = stream.and_then(|stream| {
                    let connection = Connection {
                        stream,
                        identity: Arc::clone(&identity),
                        writers: Arc::clone(&writers),
                        tx: tx.clone(),
                    };
                    thread::Builder::new().name("terminal".into()).spawn(|| connection.run())
                });
                if let Err(err) = served {
                    tracing::warn!("cannot serve a connection: {err}");
                    thread::sleep(ACCEPT_RETRY);
                }
            }
        })?;
        Ok(server)
    }

    /// Takes the socket away; only while the lock is still held, as the next player's would go
    /// otherwise.
    pub fn close(&self) {
        if let Err(err) = fs::remove_file(&self.path) {
            tracing::warn!("cannot remove the socket: {err}");
        }
    }

    /// Waits until terminals got their last messages.
    pub fn finish(self, deadline: Instant) {
        let writers = std::mem::take(&mut *lock(&self.writers));
        for writer in writers {
            writer.finish(deadline);
        }
    }
}

fn lock(writers: &Mutex<Vec<Worker>>) -> std::sync::MutexGuard<'_, Vec<Worker>> {
    writers.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Connection {
    stream: UnixStream,
    identity: Arc<Identity>,
    writers: Arc<Mutex<Vec<Worker>>>,
    tx: Sender<AppEvent>,
}

impl Connection {
    fn run(mut self) {
        if let Err(err) = self.serve() {
            tracing::warn!("a connection ended: {err}");
        }
        let _ = self.stream.shutdown(Shutdown::Both);
    }

    fn serve(&mut self) -> io::Result<()> {
        self.stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
        let Some(hello) = wire::receive::<Hello>(&mut self.stream)? else { return Ok(()) };
        if let Some(reason) = self.identity.refuse(&hello) {
            tracing::info!(reason, "refused a terminal");
            return wire::send(&mut self.stream, &Answer::Refused(reason));
        }
        if hello.exe != self.identity.exe {
            return match self.identity.restarts(&hello.program) {
                Ok(()) => self.restart(hello.program),
                Err(err) => wire::send(&mut self.stream, &Answer::Refused(format!("{err:#}"))),
            };
        }
        match hello.request {
            Request::Attach => {
                let id = FrontId::next();
                let play = hello.play;
                match self.ask(Asked::Attach { id, regardless: hello.resumed, play }) {
                    Some(Reply::Agreed) => {}
                    Some(Reply::Outdated) => match self.identity.restarts(&hello.program) {
                        Ok(()) => return self.restart(hello.program),
                        Err(err) => {
                            tracing::warn!("no restart, though it would help: {err:#}");
                            let regardless = true;
                            if self.ask(Asked::Attach { id, regardless, play }).is_none() {
                                return Ok(());
                            }
                        }
                    },
                    None => return Ok(()),
                }
                let info = wire::send(&mut self.stream, &Answer::Welcome)
                    .and_then(|()| wire::receive(&mut self.stream));
                match info {
                    Ok(Some(info)) => self.attach(id, info),
                    info => {
                        self.ask(Asked::Gone(id));
                        info.map(drop)
                    }
                }
            }
            Request::Keep { play } => {
                if self.ask(Asked::Keep { play }).is_some() {
                    wire::send(&mut self.stream, &Answer::Welcome)?;
                }
                Ok(())
            }
        }
    }

    /// `None` if the player ends instead.
    fn ask(&self, asked: Asked) -> Option<Reply> {
        let (answer, answered) = mpsc::channel();
        self.tx.send(AppEvent::Asked(asked, answer)).ok()?;
        answered.recv().ok()
    }

    fn restart(&mut self, program: PathBuf) -> io::Result<()> {
        tracing::info!(program = %program.display(), "restarts for a terminal");
        wire::send(&mut self.stream, &Answer::Restarting)?;
        self.ask(Asked::Restart { program });
        // Held until the other side leaves or this process image goes, which tells it when to
        // ask again.
        self.stream.set_read_timeout(None)?;
        io::copy(&mut self.stream, &mut io::sink()).map(drop)
    }

    fn attach(&mut self, id: FrontId, info: TerminalInfo) -> io::Result<()> {
        self.stream.set_read_timeout(None)?;
        let (terminal, messages) = mpsc::channel();
        let mut stream = self.stream.try_clone()?;
        let writer = Worker::spawn("to-terminal", move || {
            for message in messages {
                if wire::send_to_terminal(&mut stream, &message).is_err() {
                    break;
                }
            }
            // Ends the reading below too.
            let _ = stream.shutdown(Shutdown::Both);
        })?;
        {
            let mut writers = lock(&self.writers);
            writers.retain(|writer| !writer.ended());
            writers.push(writer);
        }
        tracing::info!(?id, "a terminal attached");
        if self.tx.send(AppEvent::Opened(Box::new(Opened { id, info, terminal }))).is_err() {
            return Ok(());
        }
        let result = loop {
            match wire::receive::<ToCore>(&mut self.stream) {
                Ok(Some(message)) => {
                    let event = AppEvent::Front(id, FrontEvent::Terminal(message));
                    if self.tx.send(event).is_err() {
                        break Ok(());
                    }
                }
                Ok(None) => break Ok(()),
                Err(err) => break Err(err),
            }
        };
        tracing::info!(?id, "a terminal left");
        let _ = self.tx.send(AppEvent::Front(id, FrontEvent::Terminal(ToCore::Closed)));
        // Killed with input unread, a process resets the connection.
        result.or_else(|err| match err.kind() {
            io::ErrorKind::ConnectionReset | io::ErrorKind::UnexpectedEof => Ok(()),
            _ => Err(err),
        })
    }
}

impl Identity {
    fn refuse(&self, hello: &Hello) -> Option<String> {
        if let Some(config) = &hello.config
            && !same_file(config, &self.config_file)
        {
            let used = self.config_file.display();
            return Some(format!("the player of this data dir uses the config file {used}"));
        }
        if hello.exe == self.exe {
            return None;
        }
        if hello.resumed {
            return Some("the player was updated; start the app again to show it".into());
        }
        // The file may have been replaced once more since that process started.
        let replaced = !ExeId::of(&hello.program).is_ok_and(|exe| exe == hello.exe);
        replaced.then(|| "this program was updated just now; start it again".into())
    }

    /// Asked of `program` itself, as builds differ in what they take.
    fn restarts(&self, program: &Path) -> anyhow::Result<()> {
        start::check(program, self.config_explicit.then_some(&*self.config_file))
    }
}

fn same_file(a: &Path, b: &Path) -> bool {
    let resolved = |path: &Path| fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    a == b || resolved(a) == resolved(b)
}
