//! Saves a file on a thread of its own, so nobody waits for the disk, and until it is there.

use crate::{log, save_over};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// How soon a file that couldn't be saved is tried again, and how long that gets if it keeps failing.
const AGAIN: [Duration; 2] = if cfg!(test) { [Duration::from_millis(20), Duration::from_millis(40)] } else { [Duration::from_secs(5), Duration::from_secs(300)] };

pub struct Saver {
    path: PathBuf,
    /// What belongs in the file now. None if there is nothing to save any more.
    now: Box<dyn Fn() -> Option<Vec<u8>> + Send + Sync>,
    /// Something changed that the file doesn't have yet, and someone is about to write it.
    unsaved: AtomicBool,
    /// Held while writing, so two threads never write at once.
    last: Mutex<Last>,
}

#[derive(Default)]
struct Last {
    /// The file doesn't have what it should: the disk is full, or another program holds on to it.
    failed: bool,
    /// A thread is there that tries again.
    trying: bool,
    stopped: bool,
}

impl Saver {
    pub fn new(path: PathBuf, now: impl Fn() -> Option<Vec<u8>> + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self { path, now: Box::new(now), unsaved: AtomicBool::new(false), last: Default::default() })
    }

    /// Saves right away, but on another thread. What changes until it gets to the disk is written
    /// along. `needed` is what `now` can't do without: it stays until then.
    pub fn soon(self: &Arc<Self>, needed: impl Send + 'static) {
        if self.unsaved.swap(true, Ordering::SeqCst) {
            return;
        }
        let this = self.clone();
        let write = std::thread::Builder::new().spawn(move || {
            this.flush();
            drop(needed);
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
            // Only weakly: what nobody uses any more isn't kept for this.
            let this = Arc::downgrade(self);
            last.trying = std::thread::Builder::new().spawn(move || {
                let mut wait = AGAIN[0];
                loop {
                    std::thread::sleep(wait);
                    wait = AGAIN[1].min(wait * 2);
                    let Some(this) = this.upgrade() else { return };
                    let mut last = this.last.lock().unwrap();
                    if last.failed {
                        this.unsaved.store(false, Ordering::SeqCst);
                        this.write(&mut last);
                    }
                    if !last.failed {
                        last.trying = false;
                        return;
                    }
                }
            }).is_ok();
        }
    }

    /// Nothing is written from now on.
    pub fn stop(&self) {
        let mut last = self.last.lock().unwrap();
        last.stopped = true;
        last.failed = false;
    }

    fn write(&self, last: &mut Last) {
        let before = last.failed;
        last.failed = false;
        let Some(data) = (!last.stopped).then(|| (self.now)()).flatten() else { return };
        match save_over(&self.path, &data) {
            Ok(()) if before => log(format!("{} is saved after all", self.path.display())),
            Ok(()) => {}
            Err(e) => {
                last.failed = true;
                if !before {
                    log(format!("couldn't save {}, trying again: {e}", self.path.display()));
                }
            }
        }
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
            until("it is being tried again", || saver.last.lock().unwrap().trying);
            // Nothing else changes, and nobody asks for it.
            fs::remove_dir(&block).unwrap();
            until("it is saved", || fs::read_to_string(&file).is_ok_and(|t| t == round));
            until("nobody tries any more", || !saver.last.lock().unwrap().trying);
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
    fn nothing_is_tried_again_after_the_end() {
        let (dir, file, block) = blocked();
        let saver = Saver::new(file.clone(), || Some(b"one".to_vec()));
        saver.soon(());
        until("it is being tried again", || saver.last.lock().unwrap().trying);
        saver.stop();
        fs::remove_dir(&block).unwrap();
        saver.soon(());
        until("nobody tries any more", || !saver.last.lock().unwrap().trying && Arc::strong_count(&saver) == 1);
        assert!(!file.exists());

        // Nor for something that is gone.
        fs::create_dir_all(&block).unwrap();
        let saver = Saver::new(file.clone(), || Some(b"one".to_vec()));
        saver.soon(());
        until("it is being tried again", || saver.last.lock().unwrap().trying);
        let gone = Arc::downgrade(&saver);
        drop(saver);
        until("it is let go", || gone.upgrade().is_none());
        fs::remove_dir(&block).unwrap();
        std::thread::sleep(AGAIN[1] * 3);
        assert!(!file.exists());
        let _ = fs::remove_dir_all(dir);
    }
}
