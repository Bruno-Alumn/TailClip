//! Saves a file on a thread of its own, so nobody waits for the disk, and until it is there.

use crate::{log, save_over};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::Duration;

/// How soon a file that couldn't be saved is tried again, and how long that gets if it keeps failing.
const AGAIN: [Duration; 2] = if cfg!(test) { [Duration::from_millis(20), Duration::from_millis(40)] } else { [Duration::from_secs(5), Duration::from_secs(300)] };

pub struct Saver {
    label: String,
    /// Something changed that the file doesn't have yet, and someone is about to write it.
    unsaved: AtomicBool,
    /// Held while writing, so two threads never write at once.
    last: Mutex<Last>,
    /// Ends the wait for the next try. Apart from the rest, as what waits doesn't keep that.
    over: Arc<Over>,
}

/// The failure that is over, or a later one: nobody is to try again for it.
#[derive(Default)]
struct Over(Mutex<u64>, Condvar);

impl Over {
    fn with(&self, failure: u64) {
        *self.0.lock().unwrap() = failure;
        self.1.notify_all();
    }

    /// Whether `failure` isn't over after this time.
    fn goes_on(&self, failure: u64, wait: Duration) -> bool {
        self.1.wait_timeout_while(self.0.lock().unwrap(), wait, |over| *over < failure).unwrap().1.timed_out()
    }
}

struct Last {
    /// Writes what belongs on disk now. None if there is nothing to save any more.
    writer: Box<dyn FnMut() -> Option<std::io::Result<()>> + Send>,
    /// The file doesn't have what it should: the disk is full, or another program holds on to it.
    failed: bool,
    /// How often that began. Each time, a thread tries again until it's over.
    failures: u64,
    /// That thread is there.
    trying: bool,
    stopped: bool,
}

impl Saver {
    pub fn new(path: PathBuf, now: impl Fn() -> Option<Vec<u8>> + Send + Sync + 'static) -> Arc<Self> {
        let label = path.display().to_string();
        Self::with_writer(label, move || now().map(|data| save_over(&path, &data)))
    }

    pub(crate) fn with_writer(label: String, writer: impl FnMut() -> Option<std::io::Result<()>> + Send + 'static) -> Arc<Self> {
        Arc::new(Self {
            label,
            unsaved: AtomicBool::new(false),
            last: Mutex::new(Last { writer: Box::new(writer), failed: false, failures: 0, trying: false, stopped: false }),
            over: Default::default(),
        })
    }

    /// Saves right away, but on another thread. What changes until it gets to the disk is written
    /// along. `needed` is what `now` can't do without: it stays until then.
    pub fn soon(self: &Arc<Self>, needed: impl Clone + Send + 'static) {
        if self.unsaved.swap(true, Ordering::SeqCst) {
            return;
        }
        let (this, kept) = (self.clone(), needed.clone());
        let write = std::thread::Builder::new().spawn(move || {
            this.flush();
            drop(kept);
        });
        if write.is_err() {
            self.flush();
        }
    }

    /// Writes what isn't on the disk yet, and waits for it. That happens by itself a moment after
    /// `soon`; this is for an app that is about to end.
    pub fn flush(self: &Arc<Self>) {
        let mut last = self.last.lock().unwrap();
        if !self.unsaved.swap(false, Ordering::SeqCst) && !last.failed {
            return;
        }
        self.write(&mut last);
        if last.failed && !last.trying {
            last.failures += 1;
            // Only weakly: what nobody uses any more isn't kept for this.
            let (this, over, failure) = (Arc::downgrade(self), self.over.clone(), last.failures);
            last.trying = std::thread::Builder::new().spawn(move || Self::try_again(&this, &over, failure)).is_ok();
        }
    }

    fn try_again(this: &Weak<Self>, over: &Over, failure: u64) {
        let mut wait = AGAIN[0];
        while over.goes_on(failure, wait) {
            wait = AGAIN[1].min(wait * 2);
            let Some(this) = this.upgrade() else { return };
            let mut last = this.last.lock().unwrap();
            if last.failed && last.failures == failure {
                this.unsaved.store(false, Ordering::SeqCst);
                this.write(&mut last);
            }
        }
    }

    /// Nothing is written from now on.
    pub fn stop(&self) {
        let mut last = self.last.lock().unwrap();
        last.stopped = true;
        self.write(&mut last);
    }

    fn write(&self, last: &mut Last) {
        let before = last.failed;
        let result = (!last.stopped).then(|| (last.writer)()).flatten();
        let any = result.is_some();
        let error = result.and_then(Result::err);
        last.failed = error.is_some();
        match error {
            Some(e) if !before => log(format!("couldn't save {}, trying again: {e}", self.label)),
            None if before => {
                last.trying = false;
                self.over.with(last.failures);
                if any {
                    log(format!("{} is saved after all", self.label));
                }
            }
            _ => {}
        }
    }
}

impl Drop for Saver {
    fn drop(&mut self) {
        self.over.with(u64::MAX);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::Instant;

    /// A file that can't be saved as long as there is a folder in the way.
    fn blocked() -> (PathBuf, PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("tailclip-save-{}", uuid::Uuid::new_v4()));
        let (file, block) = (dir.join("a.json"), dir.join("a.tmp"));
        fs::create_dir_all(&block).unwrap();
        (dir, file, block)
    }

    fn until(what: &str, done: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(Instant::now() < end, "{what}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn what_cannot_be_saved_is_tried_again_until_it_is() {
        let (dir, file, block) = blocked();
        let text = Arc::new(Mutex::new("one"));
        let now = text.clone();
        let saver = Saver::new(file.clone(), move || Some(now.lock().unwrap().as_bytes().to_vec()));
        for round in ["one", "two"] {
            fs::create_dir_all(&block).unwrap();
            *text.lock().unwrap() = round;
            saver.soon(());
            until("it is being tried again", || Arc::weak_count(&saver) > 0);
            // Nothing else changes, and nobody asks for it.
            fs::remove_dir(&block).unwrap();
            until("it is saved", || fs::read_to_string(&file).is_ok_and(|t| t == round));
            until("nobody tries any more", || Arc::weak_count(&saver) == 0);
        }
        // What changes meanwhile doesn't wait for the next try, and nor does an app that ends.
        fs::create_dir_all(&block).unwrap();
        saver.unsaved.store(true, Ordering::SeqCst);
        saver.flush();
        *text.lock().unwrap() = "three";
        fs::remove_dir(&block).unwrap();
        saver.flush();
        assert_eq!(fs::read_to_string(&file).unwrap(), "three");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_failure_gets_its_thread_later_if_there_was_none_to_be_had() {
        let (dir, file, block) = blocked();
        let saver = Saver::new(file.clone(), || Some(b"one".to_vec()));
        // As it is once starting one has failed.
        saver.last.lock().unwrap().failed = true;
        saver.soon(());
        until("it is being tried again", || saver.last.lock().unwrap().trying);
        fs::remove_dir(&block).unwrap();
        until("it is saved", || file.exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn nobody_waits_for_a_try_that_is_not_needed_any_more() {
        let over = Arc::new(Over::default());
        assert!(over.goes_on(1, Duration::from_millis(1)));
        let waits = over.clone();
        let waiting = std::thread::spawn(move || waits.goes_on(1, Duration::from_secs(300)));
        over.with(1);
        until("it ends", || waiting.is_finished());
        assert!(!waiting.join().unwrap());
        assert!(!over.goes_on(1, Duration::from_secs(300)), "also if it was over before");
        assert!(over.goes_on(2, Duration::from_millis(1)), "the next failure is another matter");
    }

    #[test]
    fn nothing_is_tried_again_after_the_end() {
        let (dir, file, block) = blocked();
        let saver = Saver::new(file.clone(), || Some(b"one".to_vec()));
        saver.soon(());
        until("it is being tried again", || Arc::weak_count(&saver) > 0);
        saver.stop();
        fs::remove_dir(&block).unwrap();
        saver.soon(());
        until("nobody tries any more", || Arc::weak_count(&saver) == 0 && Arc::strong_count(&saver) == 1);
        assert!(!file.exists());

        // Nor for something that is gone.
        fs::create_dir_all(&block).unwrap();
        let saver = Saver::new(file.clone(), || Some(b"one".to_vec()));
        saver.soon(());
        until("it is being tried again", || Arc::weak_count(&saver) > 0);
        let gone = Arc::downgrade(&saver);
        drop(saver);
        until("it is let go", || gone.upgrade().is_none());
        fs::remove_dir(&block).unwrap();
        std::thread::sleep(AGAIN[1] * 3);
        assert!(!file.exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn soon_during_active_flush_triggers_follow_up_write() {
        let entered = Arc::new(std::sync::Barrier::new(2));
        let proceed = Arc::new(std::sync::Barrier::new(2));
        let value = Arc::new(Mutex::new(1u32));
        let seen = Arc::new(Mutex::new(Vec::<u32>::new()));
        let (e, p, v, s) = (entered.clone(), proceed.clone(), value.clone(), seen.clone());
        let saver = Saver::with_writer("coalesce".into(), move || {
            let cur = *v.lock().unwrap();
            let first = s.lock().unwrap().is_empty();
            if first {
                e.wait();
                p.wait();
            }
            s.lock().unwrap().push(cur);
            Some(Ok(()))
        });
        saver.soon(());
        entered.wait();
        *value.lock().unwrap() = 2;
        saver.soon(());
        proceed.wait();
        until("second write observed", || seen.lock().unwrap().contains(&2));
        assert_eq!(*seen.lock().unwrap(), vec![1, 2]);
    }
}
