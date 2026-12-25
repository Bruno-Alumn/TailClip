//! Connections made while something that was copied is still being read, so that the clip needn't
//! wait for them (docs/design/protocol.md, "Connecting early").

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;
use ureq::unversioned::resolver::DefaultResolver;
use ureq::unversioned::transport::{Buffers, ConnectionDetails, Connector, LazyBuffers, NextTimeout, Transport};

/// Phones hang up on a connection that says nothing for 5 s.
const HOLD: Duration = Duration::from_secs(4);

/// At most one connection for each address.
#[derive(Default)]
pub(crate) struct Early {
    /// With a number of its own, and the connection once it is made.
    all: Mutex<HashMap<String, (u64, Option<TcpStream>)>>,
    changed: Condvar,
    count: std::sync::atomic::AtomicU64,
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
            all.insert(addr.clone(), (mine, None));
        }
        let (early, to) = (Arc::clone(self), addr.clone());
        let started = std::thread::Builder::new().spawn(move || {
            let made = connect(&to);
            let mut all = early.all.lock().unwrap();
            if made.is_some() {
                all.insert(to.clone(), (mine, made));
                early.changed.notify_all();
                let still = |all: &mut HashMap<String, (u64, Option<TcpStream>)>| all.get(&to).is_some_and(|c| c.0 == mine);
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

    /// The connection to `addr`, for one request. Waits for one that is being made: it has a head
    /// start on any that would be made now.
    pub fn take(&self, addr: &str) -> Option<TcpStream> {
        let coming = |all: &mut HashMap<String, (u64, Option<TcpStream>)>| all.get(addr).is_some_and(|c| c.1.is_none());
        let mut all = self.changed.wait_while(self.all.lock().unwrap(), coming).unwrap();
        let (_, made) = all.remove(addr)?;
        self.changed.notify_all();
        made
    }
}

/// An agent like `agent`, with the same limits, that makes its one call on `connection`.
pub(crate) fn on(connection: TcpStream, agent: &ureq::Agent) -> ureq::Agent {
    ureq::Agent::with_parts(agent.config().clone(), Made(Mutex::new(Some(connection))), DefaultResolver::default())
}

#[derive(Debug)]
struct Made(Mutex<Option<TcpStream>>);

impl Connector for Made {
    type Out = OnMade;

    fn connect(&self, to: &ConnectionDetails, _: Option<()>) -> Result<Option<OnMade>, ureq::Error> {
        let buffers = LazyBuffers::new(to.config.input_buffer_size(), to.config.output_buffer_size());
        Ok(self.0.lock().unwrap().take().map(|s| OnMade { stream: s, buffers }))
    }
}

/// What ureq does over a connection of its own, which it doesn't let others use. A new minor
/// version of ureq may change what this has to look like.
#[derive(Debug)]
struct OnMade {
    stream: TcpStream,
    buffers: LazyBuffers,
}

impl Transport for OnMade {
    fn buffers(&mut self) -> &mut dyn Buffers {
        &mut self.buffers
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), ureq::Error> {
        let timeout = left(timeout.for_write())?;
        limit(self.stream.set_write_timeout(timeout.not_zero().map(|t| *t)))?;
        self.stream.write_all(&self.buffers.output()[..amount]).map_err(|e| failed(e, timeout))
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, ureq::Error> {
        let timeout = left(timeout.for_read())?;
        limit(self.stream.set_read_timeout(timeout.not_zero().map(|t| *t)))?;
        let read = loop {
            match self.stream.read(self.buffers.input_append_buf()) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                read => break read.map_err(|e| failed(e, timeout))?,
            }
        };
        self.buffers.input_appended(read);
        Ok(read > 0)
    }

    /// Only asked to use a connection again, which nothing here does.
    fn is_open(&mut self) -> bool {
        false
    }
}

fn left(timeout: NextTimeout) -> Result<NextTimeout, ureq::Error> {
    if timeout.after.is_zero() { Err(ureq::Error::Timeout(timeout.reason)) } else { Ok(timeout) }
}

/// macOS turns a time limit down once the other side has hung up. Its answer may still be there.
fn limit(set: io::Result<()>) -> io::Result<()> {
    set.or_else(|e| if cfg!(target_os = "macos") && e.kind() == io::ErrorKind::InvalidInput { Ok(()) } else { Err(e) })
}

fn failed(e: io::Error, timeout: NextTimeout) -> ureq::Error {
    match e.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => ureq::Error::Timeout(timeout.reason),
        _ => e.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::time::Instant;

    #[test]
    fn a_clip_waits_for_the_connection_that_is_being_made() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let to = listener.local_addr().unwrap();
        let early = Arc::new(Early::default());
        assert!(early.take("a").is_none(), "none was asked for");
        let slow = Duration::from_millis(300);
        for made in [true, false] {
            let start = Instant::now();
            early.open("a".into(), move |_| {
                std::thread::sleep(slow);
                TcpStream::connect(to).ok().filter(|_| made)
            });
            early.open("a".into(), |_| unreachable!("one is on its way"));
            assert!(start.elapsed() < slow, "it doesn't hold up who asked");
            assert_eq!(early.take("a").is_some(), made);
            assert!(start.elapsed() >= slow && start.elapsed() < HOLD);
            assert!(early.take("a").is_none(), "it is for one request");
            assert!(early.all.lock().unwrap().is_empty());
        }
    }
}
