//! When to read the subscribed properties, and on which thread.
//!
//! One task keeps the timetable of all subscriptions and hands everything
//! that is due to a thread that may block, as one batch: a job per reading
//! would cost far more than the reading itself. Getters are user code, so one
//! that blocks must not hold up the others: if a batch takes too long, another
//! thread takes over its remaining readings, and a getter known to be slow is
//! read in a batch of its own.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use tokio::sync::{Notify, Semaphore};
use tokio::task::AbortHandle;
use tokio::time::Instant;

/// Readings due at the same tick are read together.
const TICK: Duration = Duration::from_millis(2);
/// After this time another thread takes over the rest of a batch.
const TAKEOVER: Duration = Duration::from_millis(10);
/// A reading that takes longer gets a batch of its own next time.
const SLOW: Duration = Duration::from_millis(1);
const MAX_THREADS: usize = 256;
const MAX_SLOW_THREADS: usize = 192;

/// What the timetable calls; dropped by its owner to end the readings.
pub(super) trait Sampled: Send + Sync + 'static {
    /// Read the property and remember its value.
    fn sample(&self);
    /// Hand the remembered values to the client.
    fn publish(&self);
}

/// What to do with a property when its time has come; at the same time in this
/// order, so that what was just read is published at once.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Action {
    Sample,
    /// An entry of its own, so that a value that was read is handed over in
    /// time even while the getter is busy with the next reading.
    Publish,
    SampleAndPublish,
}

struct Entry {
    target: Weak<dyn Sampled>,
    action: Action,
    ticker: Ticker,
    slow: bool,
}

struct Ticker {
    due: Instant,
    period: Duration,
}

impl Ticker {
    /// Sets the next time after `now`; missed ticks are skipped, the rhythm stays.
    fn advance(&mut self, now: Instant) {
        let late = now.saturating_duration_since(self.due).as_nanos();
        let ticks = late / self.period.as_nanos() + 1;
        // a period is at most ten years, so it fits
        let ahead = self.period.as_nanos() * ticks - late;
        self.due = now + Duration::from_nanos(u64::try_from(ahead).unwrap_or(u64::MAX));
    }
}

impl Entry {
    /// Returns false when the subscription has ended.
    fn run(&mut self) -> bool {
        let Some(target) = self.target.upgrade() else {
            return false;
        };
        let now = Instant::now();
        self.ticker.advance(now);
        if self.action != Action::Publish {
            target.sample();
            self.slow = now.elapsed() > SLOW;
        }
        if self.action != Action::Sample {
            target.publish();
        }
        true
    }
}

/// The number keeps entries with the same time and action apart.
type Entries = BTreeMap<(Instant, Action, u64), Entry>;

struct Timetable {
    /// The entries and how many were ever inserted.
    entries: Mutex<(Entries, u64)>,
    changed: Notify,
    /// For all readings; tokio has 512 threads, which requests need as well.
    threads: Arc<Semaphore>,
    /// For slow getters, so that they cannot take all of the above.
    slow_threads: Arc<Semaphore>,
}

impl Default for Timetable {
    fn default() -> Self {
        Timetable {
            entries: Mutex::default(),
            changed: Notify::new(),
            threads: Arc::new(Semaphore::new(MAX_THREADS)),
            slow_threads: Arc::new(Semaphore::new(MAX_SLOW_THREADS)),
        }
    }
}

impl Timetable {
    fn insert(&self, entry: Entry) {
        let mut guard = self.entries.lock().unwrap();
        let (entries, counter) = &mut *guard;
        *counter += 1;
        let key = (entry.ticker.due, entry.action, *counter);
        entries.insert(key, entry);
        // Ended subscriptions with long intervals would pile up otherwise.
        if *counter % 10_000 == 0 {
            entries.retain(|_, entry| entry.target.strong_count() > 0);
        }
        let is_next = entries
            .first_key_value()
            .is_some_and(|(first, _)| *first == key);
        drop(guard);
        if is_next {
            self.changed.notify_one();
        }
    }

    /// Removes what is due; also returns when the next entry is due.
    fn take_due(&self, now: Instant) -> (Vec<Entry>, Option<Instant>) {
        let entries = &mut self.entries.lock().unwrap().0;
        let later = entries.split_off(&(now, Action::SampleAndPublish, u64::MAX));
        let due = std::mem::replace(entries, later).into_values().collect();
        (due, entries.first_key_value().map(|(key, _)| key.0))
    }
}

/// Reads properties at their intervals until it is dropped.
#[derive(Default)]
pub(super) struct Sampler {
    timetable: Arc<Timetable>,
    task: Mutex<Option<AbortHandle>>,
}

impl Sampler {
    /// Needs a tokio runtime. `monitor == None` reads right before publishing.
    pub(super) fn add(
        &self,
        runtime: &tokio::runtime::Handle,
        target: Weak<dyn Sampled>,
        monitor: Option<Duration>,
        publish: Duration,
    ) {
        let now = Instant::now();
        let insert = |action, period| {
            let due = now + period;
            self.timetable.insert(Entry {
                target: Weak::clone(&target),
                action,
                ticker: Ticker { due, period },
                slow: false,
            });
        };
        match monitor {
            Some(monitor) => {
                insert(Action::Sample, monitor);
                insert(Action::Publish, publish);
            }
            None => insert(Action::SampleAndPublish, publish),
        }
        self.keep_running(runtime);
    }

    /// The task ends with the runtime on which it was started; then it goes on
    /// with this one.
    pub(super) fn keep_running(&self, runtime: &tokio::runtime::Handle) {
        let mut task = self.task.lock().unwrap();
        if task.as_ref().is_none_or(AbortHandle::is_finished) {
            let timetable = Arc::clone(&self.timetable);
            *task = Some(runtime.spawn(run(timetable)).abort_handle());
        }
    }
}

impl Drop for Sampler {
    fn drop(&mut self) {
        if let Some(task) = self.task.lock().unwrap().take() {
            task.abort();
        }
    }
}

async fn run(timetable: Arc<Timetable>) {
    loop {
        let (due, next) = timetable.take_due(Instant::now());
        let (slow, fast): (Vec<_>, Vec<_>) = due.into_iter().partition(|entry| entry.slow);
        for entry in slow {
            tokio::spawn(read_slow(Batch::new(&timetable, [entry].into())));
        }
        if !fast.is_empty() {
            tokio::spawn(read_batch(Batch::new(&timetable, fast.into())));
        }
        tokio::time::sleep(TICK).await;
        let changed = timetable.changed.notified();
        match next {
            Some(next) => {
                let _ = tokio::time::timeout_at(next, changed).await;
            }
            None => changed.await,
        }
    }
}

/// Entries that are due. Those that are not read, because the runtime ends, go
/// back to the timetable for the next one.
struct Batch {
    timetable: Arc<Timetable>,
    entries: Mutex<VecDeque<Entry>>,
}

impl Batch {
    fn new(timetable: &Arc<Timetable>, entries: VecDeque<Entry>) -> Arc<Self> {
        Arc::new(Batch {
            timetable: Arc::clone(timetable),
            entries: Mutex::new(entries),
        })
    }

    fn next(&self) -> Option<Entry> {
        self.entries.lock().unwrap().pop_front()
    }
}

impl Drop for Batch {
    fn drop(&mut self) {
        while let Some(entry) = self.next() {
            self.timetable.insert(entry);
        }
    }
}

async fn read_slow(batch: Arc<Batch>) {
    let timetable = Arc::clone(&batch.timetable);
    let _slow = timetable.slow_threads.acquire().await;
    let reading = start_reading(batch).await;
    let _ = reading.await;
}

async fn read_batch(batch: Arc<Batch>) {
    loop {
        let reading = start_reading(Arc::clone(&batch)).await;
        if matches!(tokio::time::timeout(TAKEOVER, reading).await, Ok(Ok(()))) {
            return;
        }
        // That thread is stuck with one entry, or a destructor panicked; leave
        // the others to a new one.
        if batch.entries.lock().unwrap().is_empty() {
            return;
        }
    }
}

async fn start_reading(batch: Arc<Batch>) -> tokio::task::JoinHandle<()> {
    let thread = Arc::clone(&batch.timetable.threads).acquire_owned().await;
    tokio::task::spawn_blocking(move || {
        let _thread = thread;
        while let Some(mut entry) = batch.next() {
            if entry.run() {
                batch.timetable.insert(entry);
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Default)]
    struct Probe {
        sampled: AtomicUsize,
        published: AtomicUsize,
        blocks: Duration,
    }

    impl Sampled for Probe {
        fn sample(&self) {
            self.sampled.fetch_add(1, Ordering::SeqCst);
            std::thread::sleep(self.blocks);
        }
        fn publish(&self) {
            self.published.fetch_add(1, Ordering::SeqCst);
        }
    }

    const MS: Duration = Duration::from_millis(1);

    fn add(sampler: &Sampler, probe: &Arc<Probe>, monitor: Option<Duration>, publish: Duration) {
        let target = Arc::downgrade(probe) as Weak<dyn Sampled>;
        sampler.add(&tokio::runtime::Handle::current(), target, monitor, publish);
    }

    #[test]
    fn a_late_tick_is_skipped_and_the_rhythm_stays() {
        let first = Instant::now();
        let mut ticker = Ticker {
            due: first,
            period: 10 * MS,
        };
        ticker.advance(first);
        assert_eq!(ticker.due, first + 10 * MS);
        ticker.advance(first + 37 * MS);
        assert_eq!(ticker.due, first + 40 * MS);
    }

    #[tokio::test]
    async fn intervals_are_kept_and_readings_end_with_their_owner() {
        let sampler = Sampler::default();
        let both = Arc::new(Probe::default());
        let publish_only = Arc::new(Probe::default());
        let ended = Arc::new(Probe::default());
        add(&sampler, &both, Some(10 * MS), 50 * MS);
        add(&sampler, &publish_only, None, 20 * MS);
        add(&sampler, &ended, Some(5 * MS), 5 * MS);
        drop(ended);
        tokio::time::sleep(1000 * MS).await;
        let counts = |p: &Probe| {
            let sampled = p.sampled.load(Ordering::SeqCst);
            (sampled, p.published.load(Ordering::SeqCst))
        };
        // never too often; a busy machine may skip some
        let (sampled, published) = counts(&both);
        assert!((50..=101).contains(&sampled), "{sampled}");
        assert!((10..=21).contains(&published), "{published}");
        let (sampled, published) = counts(&publish_only);
        assert!((25..=51).contains(&sampled), "{sampled}");
        assert_eq!(sampled, published);

        drop(sampler);
        tokio::time::sleep(50 * MS).await;
        let before = counts(&both);
        tokio::time::sleep(100 * MS).await;
        assert_eq!(counts(&both), before);
    }

    #[tokio::test]
    async fn blocking_getters_do_not_hold_up_the_others() {
        let sampler = Sampler::default();
        let blocked = Arc::new(Probe {
            blocks: 2000 * MS,
            ..Probe::default()
        });
        for _ in 0..20 {
            add(&sampler, &blocked, Some(20 * MS), 20 * MS);
        }
        let quick = Arc::new(Probe::default());
        add(&sampler, &quick, Some(20 * MS), 20 * MS);
        tokio::time::sleep(1000 * MS).await;
        let sampled = quick.sampled.load(Ordering::SeqCst);
        assert!(sampled >= 20, "{sampled}");
        assert_eq!(blocked.sampled.load(Ordering::SeqCst), 20, "one at a time");
    }

    /// Whatever the order in which they were put back.
    #[tokio::test]
    async fn a_property_is_read_before_it_is_published() {
        let timetable = Timetable::default();
        let probe = Arc::new(Probe::default());
        let due = Instant::now();
        for action in [Action::Publish, Action::Sample] {
            timetable.insert(Entry {
                target: Arc::downgrade(&probe) as Weak<dyn Sampled>,
                action,
                ticker: Ticker { due, period: MS },
                slow: false,
            });
        }
        let (entries, next) = timetable.take_due(due);
        assert!(entries[0].action == Action::Sample && entries.len() == 2);
        assert!(next.is_none());
    }

    /// Due at the same time, they would have to wait for each other in a batch.
    #[tokio::test]
    async fn slow_getters_are_read_apart() {
        let sampler = Sampler::default();
        let slow = Arc::new(Probe {
            blocks: 30 * MS,
            ..Probe::default()
        });
        for _ in 0..40 {
            add(&sampler, &slow, None, 500 * MS);
        }
        // The first round at 500 ms finds out which ones are slow, and takes
        // 400 ms for it. The second one at 1000 ms has to be quick.
        tokio::time::sleep(1150 * MS).await;
        let sampled = slow.sampled.load(Ordering::SeqCst);
        assert!(sampled >= 75, "{sampled}");
    }

    #[tokio::test]
    async fn ended_subscriptions_with_long_intervals_do_not_pile_up() {
        let sampler = Sampler::default();
        for _ in 0..30_000 {
            let probe = Arc::new(Probe::default());
            add(&sampler, &probe, None, MS * 3_600_000);
        }
        let entries = sampler.timetable.entries.lock().unwrap().0.len();
        assert!(entries < 10_001, "{entries}");
    }

    #[tokio::test]
    async fn ended_subscriptions_leave_the_timetable() {
        let sampler = Sampler::default();
        for _ in 0..100 {
            let probe = Arc::new(Probe::default());
            add(&sampler, &probe, Some(5 * MS), 5 * MS);
        }
        tokio::time::sleep(200 * MS).await;
        assert_eq!(sampler.timetable.entries.lock().unwrap().0.len(), 0);
    }
}
