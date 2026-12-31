use anyhow::{Result, ensure};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering::Relaxed},
    },
    time::Duration,
};

/// A clip being blurred or converted, or waiting for it.
pub struct Job {
    pub source: PathBuf,
    pub doing: String,
    pub percent: AtomicU32,
    pub stop: AtomicBool,
}

impl Job {
    pub fn new(source: &Path, doing: String) -> Arc<Self> {
        Arc::new(Self { source: source.into(), doing, percent: AtomicU32::new(0), stop: AtomicBool::new(false) })
    }

    pub fn name(&self) -> String {
        self.source.file_stem().unwrap_or_default().to_string_lossy().into_owned()
    }
}

/// Runs one at a time, in the order they were added: blur alone takes all the computer has.
pub struct Queue {
    jobs: Mutex<Vec<Arc<Job>>>,
    changed: Condvar,
}

/// The overlay's and the phones'.
pub static QUEUE: Queue = Queue::new();

struct Leave<'a>(&'a Queue, &'a Arc<Job>);

impl Drop for Leave<'_> {
    fn drop(&mut self) {
        self.0.jobs.lock().unwrap().retain(|j| !Arc::ptr_eq(j, self.1));
        self.0.changed.notify_all();
    }
}

impl Queue {
    const fn new() -> Self {
        Self { jobs: Mutex::new(Vec::new()), changed: Condvar::new() }
    }

    /// Takes a place. `run` has to follow, on a thread that can wait.
    pub fn add(&self, job: &Arc<Job>) {
        self.jobs.lock().unwrap().push(job.clone());
        self.changed.notify_all();
    }

    /// Does the work when it's this one's turn, or fails when it's stopped before.
    pub fn run<T>(&self, job: &Arc<Job>, work: impl FnOnce() -> Result<T>) -> Result<T> {
        let _leave = Leave(self, job);
        let jobs = self.jobs.lock().unwrap();
        drop(self.changed.wait_while(jobs, |jobs| !Arc::ptr_eq(&jobs[0], job) && !job.stop.load(Relaxed)).unwrap());
        ensure!(!job.stop.load(Relaxed), "Stopped");
        work()
    }

    pub fn stop(&self, job: &Job) {
        // Locked, so one that's about to wait can't miss it.
        let _jobs = self.jobs.lock().unwrap();
        job.stop.store(true, Relaxed);
        self.changed.notify_all();
    }

    pub fn stop_all(&self) {
        self.list().iter().for_each(|j| self.stop(j));
    }

    /// The first one is running, the others wait.
    pub fn list(&self) -> Vec<Arc<Job>> {
        self.jobs.lock().unwrap().clone()
    }

    pub fn waits(&self, job: &Arc<Job>) -> bool {
        self.jobs.lock().unwrap().iter().skip(1).any(|j| Arc::ptr_eq(j, job))
    }

    /// Whether a clip has to stay where it is for now.
    pub fn uses(&self, clip: &Path) -> bool {
        self.jobs.lock().unwrap().iter().any(|j| j.source == clip)
    }

    /// Never returns. Tells how far it is twice a second while there's work, and once when there's none left.
    pub fn watch(&self, tell: impl Fn(&[Arc<Job>])) {
        loop {
            drop(self.changed.wait_while(self.jobs.lock().unwrap(), |jobs| jobs.is_empty()).unwrap());
            loop {
                let jobs = self.list();
                tell(&jobs);
                if jobs.is_empty() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(500));
            }
        }
    }
}

/// "Blurring 42%, 2 waiting".
pub fn summary(jobs: &[Arc<Job>]) -> Option<String> {
    let first = jobs.first()?;
    let waiting = if jobs.len() > 1 { format!(", {} waiting", jobs.len() - 1) } else { String::new() };
    Some(format!("{} {}%{waiting}", first.doing, first.percent.load(Relaxed)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;

    #[test]
    fn one_at_a_time_in_order() {
        let queue = Arc::new(Queue::new());
        let jobs: Vec<_> = ["a", "b", "c"].iter().map(|n| Job::new(Path::new(&format!("{n}.mp4")), "Blurring".into())).collect();
        jobs.iter().for_each(|j| queue.add(j));
        let log = Arc::new(Mutex::new(Vec::new()));
        let (go, wait) = channel::<()>();
        let mut wait = Some(wait);
        // The last one's thread is first to ask for its turn.
        let threads: Vec<_> = jobs
            .iter()
            .rev()
            .map(|job| {
                let (queue, job, log) = (queue.clone(), job.clone(), log.clone());
                let hold = if job.name() == "a" { wait.take() } else { None };
                std::thread::spawn(move || {
                    let done = queue.run(&job, || {
                        job.percent.store(42, Relaxed);
                        hold.map(|h| h.recv());
                        log.lock().unwrap().push(job.name());
                        Ok(())
                    });
                    done.is_ok()
                })
            })
            .collect();
        while jobs[0].percent.load(Relaxed) == 0 {
            std::thread::yield_now();
        }
        assert_eq!(summary(&queue.list()).unwrap(), "Blurring 42%, 2 waiting");
        assert!(queue.uses(Path::new("c.mp4")) && !queue.uses(Path::new("d.mp4")) && queue.waits(&jobs[1]) && !queue.waits(&jobs[0]));
        // Stopped while it waits, so it never starts and nobody waits for it.
        queue.stop(&jobs[1]);
        while queue.list().len() == 3 {
            std::thread::yield_now();
        }
        go.send(()).unwrap();
        let done: Vec<_> = threads.into_iter().map(|t| t.join().unwrap()).collect();
        assert_eq!((done, log.lock().unwrap().clone()), (vec![true, false, true], vec!["a".to_string(), "c".to_string()]));
        assert!(queue.list().is_empty() && summary(&queue.list()).is_none());
    }
}
