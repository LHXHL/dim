use std::sync::Mutex;
use tokio::sync::oneshot;

pub struct Hold {
    pub arrived: oneshot::Receiver<()>,
    pub validating: oneshot::Receiver<()>,
    _release: oneshot::Sender<()>,
}

pub(super) struct Gate {
    validating: oneshot::Sender<()>,
    release: oneshot::Receiver<()>,
}

static HOLDS: Mutex<Vec<(String, oneshot::Sender<()>, Gate)>> = Mutex::new(Vec::new());

pub fn hold(id: &str) -> Hold {
    let (enter, arrived) = oneshot::channel();
    let (start, validating) = oneshot::channel();
    let (release, wait) = oneshot::channel();
    HOLDS.lock().unwrap().push((
        id.into(),
        enter,
        Gate {
            validating: start,
            release: wait,
        },
    ));
    Hold {
        arrived,
        validating,
        _release: release,
    }
}

pub(super) fn arrive(id: &str) -> Option<Gate> {
    let mut holds = HOLDS.lock().unwrap();
    let index = holds.iter().position(|(held, ..)| held == id)?;
    let (_, enter, gate) = holds.swap_remove(index);
    let _ = enter.send(());
    Some(gate)
}

impl Gate {
    pub(super) async fn pause(self) {
        let _ = self.validating.send(());
        let _ = self.release.await;
    }
}
