use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering};

static SOURCE_PAYLOADS: AtomicUsize = AtomicUsize::new(0);
static STORED_PAYLOADS: AtomicUsize = AtomicUsize::new(0);
static CATALOG_PROJECTIONS: AtomicUsize = AtomicUsize::new(0);
static MANAGEMENT_PROJECTIONS: AtomicUsize = AtomicUsize::new(0);

/// Process-wide diagnostic counters; compare in an isolated flow-test process.
pub fn source_payloads() -> usize {
    SOURCE_PAYLOADS.load(Ordering::Relaxed)
}

pub fn stored_payloads() -> usize {
    STORED_PAYLOADS.load(Ordering::Relaxed)
}

pub fn catalog_projections() -> usize {
    CATALOG_PROJECTIONS.load(Ordering::Relaxed)
}

pub fn management_projections() -> usize {
    MANAGEMENT_PROJECTIONS.load(Ordering::Relaxed)
}

pub(crate) fn catalog_projection() {
    CATALOG_PROJECTIONS.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn management_projection() {
    MANAGEMENT_PROJECTIONS.fetch_add(1, Ordering::Relaxed);
}

/// Clears every process-wide counter for an isolated measurement.
pub fn reset_counters() {
    SOURCE_PAYLOADS.store(0, Ordering::Relaxed);
    STORED_PAYLOADS.store(0, Ordering::Relaxed);
    CATALOG_PROJECTIONS.store(0, Ordering::Relaxed);
    MANAGEMENT_PROJECTIONS.store(0, Ordering::Relaxed);
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ReadWork {
    pub candidate_keys: usize,
    pub candidate_vm_steps: usize,
    pub naming_rows: usize,
    pub stored_payloads: usize,
    pub source_payloads: usize,
}

thread_local! { static WORK: Cell<ReadWork> = Cell::new(ReadWork::default()); }

pub(crate) fn update(change: impl FnOnce(&mut ReadWork)) {
    WORK.with(|cell| {
        let mut work = cell.get();
        let previous_source = work.source_payloads;
        let previous_stored = work.stored_payloads;
        change(&mut work);
        SOURCE_PAYLOADS.fetch_add(
            work.source_payloads.saturating_sub(previous_source),
            Ordering::Relaxed,
        );
        STORED_PAYLOADS.fetch_add(
            work.stored_payloads.saturating_sub(previous_stored),
            Ordering::Relaxed,
        );
        cell.set(work);
    });
}

pub(crate) fn reset() {
    WORK.with(|cell| cell.set(ReadWork::default()));
}
pub(crate) fn get() -> ReadWork {
    WORK.with(Cell::get)
}
