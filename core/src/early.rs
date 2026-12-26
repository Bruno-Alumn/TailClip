//! Connections made while something that was copied is still being read, so that the clip needn't
//! wait for them (docs/design/protocol.md, "Connecting early").

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use ureq::unversioned::resolver::DefaultResolver;
use ureq::unversioned::transport::{Buffers, ConnectionDetails, Connector, LazyBuffers, NextTimeout, Transport};

/// Phones hang up on a connection that says nothing for 5 s.
const HOLD: Duration = Duration::from_secs(4);
/// How long a connection takes at most if nothing gets lost, even through a relay far away.
const USUAL: Duration = Duration::from_millis(300);

/// At most one connection for each address.
#[derive(Default)]
pub(crate) struct Early {
    all: Mutex<HashMap<String, Call>>,
    changed: Condvar,
    count: std::sync::atomic::AtomicU64,
}

struct Call {
    id: u64,
    begun: Instant,
    /// The connection, once it is made.
    made: Option<TcpStream>,
    /// How many are being made. The first that is there counts.
    tries: u8,
    /// A clip waits for it.
    wanted: bool,
}

impl Early {
    /// Has `connect` make a connection to `addr`, on a thread of its own, unless there is one or
    /// one is being made. It is closed if nobody takes it in time.
    pub fn open(self: &Arc<Self>, addr: String, connect: impl FnOnce(&str) -> Option<TcpStream> + Send + 'static) {
        let mine = self.count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        {
            let mut all = self.all.lock().unwrap();
            if all.contains_key(&addr) {
                return;
            }
            all.insert(addr.clone(), Call { id: mine, begun: Instant::now(), made: None, tries: 1, wanted: false });
        }
        self.make(addr, mine, connect);
    }

    /// Makes a connection for a call that counts it as one of its tries.
    fn make(self: &Arc<Self>, addr: String, mine: u64, connect: impl FnOnce(&str) -> Option<TcpStream> + Send + 'static) {
        let (early, to) = (Arc::clone(self), addr.clone());
        let started = std::thread::Builder::new().spawn(move || {
            let made = connect(&to);
            let mut all = early.all.lock().unwrap();
            // Another try may have been faster, and the clip gone with it.
            let Some(call) = all.get_mut(&to).filter(|c| c.id == mine && c.made.is_none()) else { return };
            call.tries -= 1;
            if made.is_none() && call.tries > 0 {
                return;
            }
            if made.is_some() {
                call.made = made;
                early.changed.notify_all();
                let still = |all: &mut HashMap<String, Call>| all.get(&to).is_some_and(|c| c.id == mine);
                let (after, waited) = early.changed.wait_timeout_while(all, HOLD, still).unwrap();
                if !waited.timed_out() {
                    return;
                }
                all = after;
            }
            all.remove(&to);
            early.changed.notify_all();
        });
        if started.is_err() {
            self.all.lock().unwrap().remove(&addr);
            self.changed.notify_all();
        }
    }

    /// The connection to `addr`, for one request. One that is still being made has a head start,
    /// but its first packets may have been lost, and are only repeated after a second or two: so if it
    /// takes longer than usual, another try is made with `connect`, and the first that is there is it.
    /// None if another clip waits already, which gets it.
    pub fn take(self: &Arc<Self>, addr: &str, connect: impl FnOnce(&str) -> Option<TcpStream> + Send + 'static) -> Option<TcpStream> {
        let mut all = self.all.lock().unwrap();
        let call = all.get_mut(addr)?;
        if std::mem::replace(&mut call.wanted, true) {
            return None;
        }
        let (mine, usual) = (call.id, USUAL.saturating_sub(call.begun.elapsed()));
        let making = |all: &mut HashMap<String, Call>| all.get(addr).is_some_and(|c| c.id == mine && c.made.is_none());
        let (mut all, waited) = self.changed.wait_timeout_while(all, usual, making).unwrap();
        if waited.timed_out() {
            all.get_mut(addr)?.tries += 1;
            drop(all);
            self.make(addr.into(), mine, connect);
            all = self.all.lock().unwrap();
        }
        let mut all = self.changed.wait_while(all, making).unwrap();
        if all.get(addr)?.id != mine {
            return None;
        }
        let made = all.remove(addr)?.made;
        self.changed.notify_all();
        made
    }
}

/// An agent like `agent`, with the same limits, that makes its one call on `connection`. With `by`,
/// the answer has to start by then, however long the request takes to be sent.
pub(crate) fn on(connection: TcpStream, agent: &ureq::Agent, by: Option<Instant>) -> ureq::Agent {
    ureq::Agent::with_parts(agent.config().clone(), Made(Mutex::new(Some(connection)), by), DefaultResolver::default())
}

#[derive(Debug)]
struct Made(Mutex<Option<TcpStream>>, Option<Instant>);

impl Connector for Made {
    type Out = OnMade;

    fn connect(&self, to: &ConnectionDetails, _: Option<()>) -> Result<Option<OnMade>, ureq::Error> {
        let buffers = LazyBuffers::new(to.config.input_buffer_size(), to.config.output_buffer_size());
        Ok(self.0.lock().unwrap().take().map(|s| OnMade { stream: s, buffers, by: self.1 }))
    }
}

/// What ureq does over a connection of its own, which it doesn't let others use. A new minor
/// version of ureq may change what this has to look like.
#[derive(Debug)]
struct OnMade {
    stream: TcpStream,
    buffers: LazyBuffers,
    by: Option<Instant>,
}

impl Transport for OnMade {
    fn buffers(&mut self) -> &mut dyn Buffers {
        &mut self.buffers
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), ureq::Error> {
        let (end, reason) = (self.end(timeout.for_write()), timeout.reason);
        let mut sent = 0;
        // The system's limit is for one write, and starts again with each piece that gets away.
        while sent < amount {
            limit(self.stream.set_write_timeout(left(end, reason)?))?;
            match self.stream.write(&self.buffers.output()[sent..amount]) {
                Ok(0) => return Err(io::Error::from(io::ErrorKind::WriteZero).into()),
                Ok(n) => sent += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(failed(e, reason)),
            }
        }
        Ok(())
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, ureq::Error> {
        let (end, reason) = (self.end(timeout.for_read()), timeout.reason);
        let read = loop {
            limit(self.stream.set_read_timeout(left(end, reason)?))?;
            match self.stream.read(self.buffers.input_append_buf()) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                read => break read.map_err(|e| failed(e, reason))?,
            }
        };
        self.by = None;
        self.buffers.input_appended(read);
        Ok(read > 0)
    }

    /// Only asked to use a connection again, which nothing here does.
    fn is_open(&mut self) -> bool {
        false
    }
}

impl OnMade {
    /// When something that may take `timeout` has to be done, if ever.
    fn end(&self, timeout: NextTimeout) -> Option<Instant> {
        Instant::now().checked_add(*timeout.after).into_iter().chain(self.by).min()
    }
}

/// The time left until `end`. An error if there is none.
fn left(end: Option<Instant>, reason: ureq::Timeout) -> Result<Option<Duration>, ureq::Error> {
    let left = end.map(|end| end.saturating_duration_since(Instant::now()));
    if left.is_some_and(|l| l.is_zero()) { Err(ureq::Error::Timeout(reason)) } else { Ok(left) }
}

/// macOS turns a time limit down once the other side has hung up. Its answer may still be there.
fn limit(set: io::Result<()>) -> io::Result<()> {
    set.or_else(|e| if cfg!(target_os = "macos") && e.kind() == io::ErrorKind::InvalidInput { Ok(()) } else { Err(e) })
}

fn failed(e: io::Error, reason: ureq::Timeout) -> ureq::Error {
    match e.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => ureq::Error::Timeout(reason),
        _ => e.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn a_clip_waits_for_the_connection_that_is_being_made() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let to = listener.local_addr().unwrap();
        let early = Arc::new(Early::default());
        assert!(early.take("a", |_| None).is_none(), "none was asked for");
        let slow = Duration::from_millis(300);
        for made in [true, false] {
            let start = Instant::now();
            early.open("a".into(), move |_| {
                std::thread::sleep(slow);
                TcpStream::connect(to).ok().filter(|_| made)
            });
            early.open("a".into(), |_| unreachable!("one is on its way"));
            assert!(start.elapsed() < slow, "it doesn't hold up who asked");
            assert_eq!(early.take("a", |_| None).is_some(), made);
            assert!(start.elapsed() >= slow && start.elapsed() < HOLD);
            assert!(early.take("a", |_| unreachable!()).is_none(), "it is for one request");
            assert!(early.all.lock().unwrap().is_empty());
        }
    }

    /// It takes as long as a connection to another continent, and the clip is ready before it is there.
    #[test]
    fn a_connection_that_takes_as_long_as_usual_is_the_only_one() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let to = listener.local_addr().unwrap();
        let early = Arc::new(Early::default());
        let begun = Instant::now();
        early.open("a".into(), move |_| {
            std::thread::sleep(Duration::from_millis(100));
            TcpStream::connect(to).ok()
        });
        let second = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let made = early.take("a", {
            let second = Arc::clone(&second);
            move |_| {
                second.store(true, std::sync::atomic::Ordering::Relaxed);
                None
            }
        });
        assert!(made.is_some());
        // On a busy computer, it may take longer than usual after all.
        assert!(!second.load(std::sync::atomic::Ordering::Relaxed) || begun.elapsed() >= USUAL);
    }

    /// The early connection's first packets got lost, or it is on its way for much too long.
    #[test]
    fn a_clip_tries_again_while_the_early_connection_hangs() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let to = listener.local_addr().unwrap();
        let early = Arc::new(Early::default());
        for late in [true, false] {
            let gone = Arc::new(std::sync::atomic::AtomicBool::new(false));
            early.open("a".into(), {
                let gone = Arc::clone(&gone);
                move |_| {
                    std::thread::sleep(Duration::from_secs(2));
                    gone.store(true, std::sync::atomic::Ordering::Relaxed);
                    TcpStream::connect(to).ok().filter(|_| late)
                }
            });
            assert!(early.take("a", move |_| TcpStream::connect(to).ok()).is_some());
            assert!(!gone.load(std::sync::atomic::Ordering::Relaxed), "it didn't wait for the early one");
            // Which is of no use to anyone by the time that it is there.
            std::thread::sleep(Duration::from_millis(2_500));
            assert!(early.all.lock().unwrap().is_empty());
        }
        // The other way round, a try that fails doesn't end the wait for the early one.
        early.open("a".into(), move |_| {
            std::thread::sleep(Duration::from_millis(500));
            TcpStream::connect(to).ok()
        });
        assert!(early.take("a", |_| None).is_some());
    }

    #[test]
    fn a_second_clip_makes_a_connection_of_its_own_at_once() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let to = listener.local_addr().unwrap();
        let early = Arc::new(Early::default());
        early.open("a".into(), move |_| {
            std::thread::sleep(Duration::from_secs(2));
            TcpStream::connect(to).ok()
        });
        let first = std::thread::spawn({
            let early = Arc::clone(&early);
            move || early.take("a", |_| None).is_some()
        });
        std::thread::sleep(Duration::from_millis(100));
        // Waiting would only take away from the time that it has to make one.
        let start = Instant::now();
        assert!(early.take("a", |_| unreachable!()).is_none());
        assert!(start.elapsed() < Duration::from_secs(1), "{:?}", start.elapsed());
        assert!(first.join().unwrap(), "the first still gets it");
    }
}
