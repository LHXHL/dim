use std::{
    collections::HashMap,
    sync::{Mutex, OnceLock},
};
use tokio::sync::watch;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContentStart {
    Fail,
    Withhold,
}

fn faults() -> &'static Mutex<HashMap<String, ContentStart>> {
    static FAULTS: OnceLock<Mutex<HashMap<String, ContentStart>>> = OnceLock::new();
    FAULTS.get_or_init(Mutex::default)
}

pub fn arm_content_start(name: &str, start: ContentStart) {
    faults().lock().unwrap().insert(name.to_owned(), start);
}

pub fn clear_content_start(name: &str) {
    faults().lock().unwrap().remove(name);
}

pub(crate) fn content_start(name: &str) -> Option<ContentStart> {
    faults().lock().unwrap().get(name).copied()
}

fn views() -> &'static watch::Sender<u64> {
    static VIEWS: OnceLock<watch::Sender<u64>> = OnceLock::new();
    VIEWS.get_or_init(|| watch::channel(0).0)
}

pub fn view_changes() -> watch::Receiver<u64> {
    views().subscribe()
}

pub(crate) fn view_replaced() {
    views().send_modify(|version| *version += 1);
}
