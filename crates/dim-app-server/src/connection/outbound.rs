use crate::connection::close::{CloseReason, CloseRecorder, OutputChannel};
use crate::protocol::Outbound;
use std::sync::Arc;
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, mpsc, oneshot};
use tokio_util::sync::CancellationToken;

pub(crate) const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;
const MAX_QUEUED_FRAMES: usize = 1024;
const MAX_OUTPUT_BYTES: usize = 32 * 1024 * 1024;
const MAX_PROGRESS_FRAMES: usize = 256;
const MAX_PROGRESS_BYTES: usize = 4 * 1024 * 1024;
const MAX_SUBSCRIPTION_FRAMES: usize = 1024;
const MAX_SUBSCRIPTION_BYTES: usize = 32 * 1024 * 1024;

pub(crate) struct Frame {
    pub bytes: Vec<u8>,
    pub written: Option<oneshot::Sender<()>>,
    pub after_write: Option<Box<dyn FnOnce() + Send>>,
    _slot: Option<OwnedSemaphorePermit>,
    _budget: Option<OwnedSemaphorePermit>,
}
impl Frame {
    pub fn finish(self) {
        let Self {
            written,
            after_write,
            _slot,
            _budget,
            ..
        } = self;
        drop(_slot);
        drop(_budget);
        if let Some(ack) = written {
            let _ = ack.send(());
        }
        if let Some(after_write) = after_write {
            after_write();
        }
    }
}
#[derive(Clone, Copy, Debug)]
pub(crate) enum Admission {
    TooLarge,
    Full {
        queued_frames: usize,
        queued_bytes: usize,
    },
    Closed,
}
struct Allowance {
    frames: Arc<Semaphore>,
    bytes: Arc<Semaphore>,
    frame_capacity: usize,
    byte_capacity: usize,
}
impl Allowance {
    fn new(frames: usize, bytes: usize) -> Self {
        Self {
            frames: Arc::new(Semaphore::new(frames)),
            bytes: Arc::new(Semaphore::new(bytes)),
            frame_capacity: frames,
            byte_capacity: bytes,
        }
    }
    fn queued(&self) -> (usize, usize) {
        (
            self.frame_capacity - self.frames.available_permits(),
            self.byte_capacity - self.bytes.available_permits(),
        )
    }
}
pub(crate) struct Sender {
    queue: mpsc::UnboundedSender<Frame>,
    reliable: Allowance,
    held: Allowance,
    progress: Allowance,
    progress_freed: Arc<Notify>,
    subscription: Allowance,
    closed: CancellationToken,
    close: CloseRecorder,
}
impl Sender {
    pub fn new(
        closed: CancellationToken,
        close: CloseRecorder,
    ) -> (Self, mpsc::UnboundedReceiver<Frame>) {
        let (queue, receiver) = mpsc::unbounded_channel();
        (
            Self {
                queue,
                reliable: Allowance::new(MAX_QUEUED_FRAMES, MAX_OUTPUT_BYTES),
                held: Allowance::new(MAX_QUEUED_FRAMES, MAX_OUTPUT_BYTES),
                progress: Allowance::new(MAX_PROGRESS_FRAMES, MAX_PROGRESS_BYTES),
                progress_freed: Arc::new(Notify::new()),
                subscription: Allowance::new(MAX_SUBSCRIPTION_FRAMES, MAX_SUBSCRIPTION_BYTES),
                closed,
                close,
            },
            receiver,
        )
    }
    pub fn send(
        &self,
        value: Outbound,
        acknowledge: bool,
    ) -> Result<Option<oneshot::Receiver<()>>, ()> {
        let result = match self.admit(&self.reliable, &value, acknowledge) {
            Ok((frame, receiver)) => self.push(frame).then_some(receiver).ok_or(()),
            Err(admission) => {
                self.record(OutputChannel::Reliable, admission);
                Err(())
            }
        };
        if result.is_err() {
            self.closed.cancel();
        }
        result
    }
    pub fn offer(&self, value: Outbound) -> bool {
        if let Ok((mut frame, _)) = self.admit(&self.progress, &value, false) {
            let freed = self.progress_freed.clone();
            frame.after_write = Some(Box::new(move || freed.notify_waiters()));
            self.push(frame)
        } else {
            false
        }
    }
    pub fn offer_tool_live(&self, value: Outbound) -> Result<oneshot::Receiver<()>, Admission> {
        let (mut frame, written) = self.admit(&self.progress, &value, true)?;
        let freed = self.progress_freed.clone();
        frame.after_write = Some(Box::new(move || freed.notify_waiters()));
        if self.push(frame) {
            Ok(written.expect("acknowledged live frame"))
        } else {
            Err(Admission::Closed)
        }
    }
    pub fn progress_freed(&self) -> tokio::sync::futures::Notified<'_> {
        self.progress_freed.notified()
    }
    pub fn offer_subscription(&self, value: Outbound) -> Result<(), Admission> {
        if self.closed.is_cancelled() {
            return Err(Admission::Closed);
        }
        let (frame, _) = self.admit(&self.subscription, &value, false)?;
        if self.push(frame) {
            Ok(())
        } else {
            Err(Admission::Closed)
        }
    }
    pub fn push_marker(
        &self,
        value: Outbound,
        after_write: impl FnOnce() + Send + 'static,
    ) -> bool {
        let Ok(bytes) = serde_json::to_vec(&value) else {
            return false;
        };
        self.queue
            .send(Frame {
                bytes,
                written: None,
                after_write: Some(Box::new(after_write)),
                _slot: None,
                _budget: None,
            })
            .is_ok()
    }
    pub fn hold(&self, value: Outbound) -> Result<Frame, Admission> {
        let result = self
            .admit(&self.held, &value, false)
            .map(|(frame, _)| frame);
        if let Err(admission) = &result
            && matches!(admission, Admission::Full { .. })
        {
            self.record(OutputChannel::Held, *admission);
            self.closed.cancel();
        }
        result
    }
    pub fn push(&self, frame: Frame) -> bool {
        self.queue.send(frame).is_ok()
    }
    fn record(&self, channel: OutputChannel, admission: Admission) {
        match admission {
            Admission::Full {
                queued_frames,
                queued_bytes,
            } => self.close.record(CloseReason::OutputFull {
                channel,
                queued_frames,
                queued_bytes,
            }),
            Admission::TooLarge => self.close.record(CloseReason::FrameTooLarge {
                channel,
                limit_bytes: MAX_FRAME_BYTES,
            }),
            Admission::Closed => {}
        }
    }
    fn admit(
        &self,
        allowance: &Allowance,
        value: &Outbound,
        acknowledge: bool,
    ) -> Result<(Frame, Option<oneshot::Receiver<()>>), Admission> {
        if self.closed.is_cancelled() {
            return Err(Admission::Closed);
        }
        let slot = allowance.frames.clone().try_acquire_owned().map_err(|_| {
            let (queued_frames, queued_bytes) = allowance.queued();
            Admission::Full {
                queued_frames,
                queued_bytes,
            }
        })?;
        let permit = allowance
            .bytes
            .clone()
            .try_acquire_many_owned(0)
            .map_err(|_| {
                let (queued_frames, queued_bytes) = allowance.queued();
                Admission::Full {
                    queued_frames,
                    queued_bytes,
                }
            })?;
        let mut bytes = LimitedBytes {
            bytes: Vec::new(),
            max_frame_bytes: MAX_FRAME_BYTES.min(allowance.byte_capacity),
            budget: allowance.bytes.clone(),
            permit,
        };
        serde_json::to_writer(&mut bytes, value).map_err(|error| match error.io_error_kind() {
            Some(std::io::ErrorKind::InvalidInput) => Admission::TooLarge,
            _ => {
                let (queued_frames, queued_bytes) = allowance.queued();
                Admission::Full {
                    queued_frames,
                    queued_bytes,
                }
            }
        })?;
        let (written, receiver) = if acknowledge {
            let (tx, rx) = oneshot::channel();
            (Some(tx), Some(rx))
        } else {
            (None, None)
        };
        Ok((
            Frame {
                bytes: bytes.bytes,
                written,
                after_write: None,
                _slot: Some(slot),
                _budget: Some(bytes.permit),
            },
            receiver,
        ))
    }
}

struct LimitedBytes {
    bytes: Vec<u8>,
    max_frame_bytes: usize,
    budget: Arc<Semaphore>,
    permit: OwnedSemaphorePermit,
}
impl std::io::Write for LimitedBytes {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.len() > self.max_frame_bytes - self.bytes.len() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "outbound frame exceeds channel limit",
            ));
        }
        let permit = self
            .budget
            .clone()
            .try_acquire_many_owned(bytes.len() as u32)
            .map_err(|_| std::io::Error::other("connection output budget exhausted"))?;
        self.permit.merge(permit);
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn notice() -> Outbound {
        Outbound::message("probe".to_owned(), serde_json::Map::new())
    }

    #[tokio::test]
    async fn admission_rejections_record_the_queue_that_refused_them() {
        let closed = CancellationToken::new();
        let close = CloseRecorder::default();
        let (sender, _queue) = Sender::new(closed.clone(), close.clone());
        let mut held = Vec::new();
        for _ in 0..MAX_QUEUED_FRAMES {
            held.push(sender.hold(notice()).expect("an admitted held frame"));
        }
        let refusal = match sender.hold(notice()) {
            Ok(_) => panic!("the held queue accepted a frame past its limit"),
            Err(admission) => admission,
        };
        assert!(matches!(refusal, Admission::Full { .. }), "{refusal:?}");
        assert!(closed.is_cancelled());
        let reason = close.take().expect("a recorded reason");
        let CloseReason::OutputFull {
            channel: OutputChannel::Held,
            queued_frames,
            queued_bytes,
        } = reason
        else {
            panic!("the held queue did not record an admission reason");
        };
        assert_eq!(queued_frames, MAX_QUEUED_FRAMES);
        assert!(queued_bytes > 0);
        assert_eq!(held.len(), MAX_QUEUED_FRAMES);
        assert_eq!(close.take(), None, "the first reason is the only one");

        let closed = CancellationToken::new();
        let close = CloseRecorder::default();
        let (sender, _queue) = Sender::new(closed.clone(), close.clone());
        let oversized = Outbound::message("x".repeat(MAX_FRAME_BYTES), serde_json::Map::new());
        sender.send(oversized, false).expect_err("too large");
        assert!(closed.is_cancelled());
        assert_eq!(
            close.take(),
            Some(CloseReason::FrameTooLarge {
                channel: OutputChannel::Reliable,
                limit_bytes: MAX_FRAME_BYTES,
            })
        );

        let closed = CancellationToken::new();
        let close = CloseRecorder::default();
        let (sender, _queue) = Sender::new(closed.clone(), close.clone());
        closed.cancel();
        sender.send(notice(), false).expect_err("already closed");
        assert_eq!(close.take(), None, "a closed connection adds no reason");
    }

    #[tokio::test]
    async fn progress_offers_stop_at_the_frame_allowance_and_resume_after_a_read() {
        let closed = CancellationToken::new();
        let (sender, mut queue) = Sender::new(closed, CloseRecorder::default());
        for _ in 0..MAX_PROGRESS_FRAMES {
            assert!(sender.offer(notice()));
        }
        assert!(!sender.offer(notice()), "the progress allowance is full");
        assert!(!sender.offer(notice()), "a refused offer changes nothing");
        assert!(queue.recv().await.is_some(), "a queued progress frame");
        assert!(sender.offer(notice()), "a written frame frees its slot");
    }

    #[tokio::test]
    async fn tool_live_offers_use_progress_allowance_without_closing_when_full() {
        let closed = CancellationToken::new();
        let close = CloseRecorder::default();
        let (sender, mut queue) = Sender::new(closed.clone(), close.clone());
        let mut acks = Vec::new();
        for _ in 0..MAX_PROGRESS_FRAMES {
            acks.push(sender.offer_tool_live(notice()).expect("progress slot"));
        }
        assert!(matches!(
            sender.offer_tool_live(notice()),
            Err(Admission::Full { .. })
        ));
        assert!(!closed.is_cancelled());
        assert_eq!(close.take(), None);
        let freed = sender.progress_freed();
        tokio::pin!(freed);
        freed.as_mut().enable();
        let frame = queue.recv().await.expect("queued live frame");
        frame.finish();
        freed.await;
        acks.remove(0).await.expect("write acknowledgement");
        assert!(sender.offer_tool_live(notice()).is_ok());
    }

    #[tokio::test]
    async fn tool_live_oversized_frame_is_too_large_and_finish_releases_budget_before_notifying() {
        let closed = CancellationToken::new();
        let close = CloseRecorder::default();
        let (sender, mut queue) = Sender::new(closed.clone(), close.clone());
        let sender = Arc::new(sender);
        let oversized = Outbound::message("x".repeat(MAX_PROGRESS_BYTES), serde_json::Map::new());
        assert!(matches!(
            sender.offer_tool_live(oversized),
            Err(Admission::TooLarge)
        ));
        assert!(!closed.is_cancelled());
        assert_eq!(close.take(), None);

        let three_mib = Outbound::message("a".repeat(3 * 1024 * 1024), serde_json::Map::new());
        let two_mib = || Outbound::message("b".repeat(2 * 1024 * 1024), serde_json::Map::new());
        let ack = sender
            .offer_tool_live(three_mib)
            .expect("3 MiB fits in 4 MiB progress budget");
        assert!(matches!(
            sender.offer_tool_live(two_mib()),
            Err(Admission::Full { .. })
        ));
        let freed = sender.progress_freed();
        tokio::pin!(freed);
        freed.as_mut().enable();
        let mut frame = queue.recv().await.expect("queued 3 MiB frame");
        let original = frame.after_write.take().expect("progress after_write");
        let sender_in_hook = sender.clone();
        frame.after_write = Some(Box::new(move || {
            assert!(
                sender_in_hook.offer_tool_live(two_mib()).is_ok(),
                "progress budget must be released before notifying waiters"
            );
            original();
        }));
        frame.finish();
        freed.await;
        ack.await.expect("write acknowledgement");
        assert!(queue.recv().await.is_some());
    }
}
