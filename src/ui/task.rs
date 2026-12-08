//! A background job whose result the UI polls, resilient to a panicking worker.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use eframe::egui;

pub struct Task<T> {
    rx: Option<Receiver<T>>,
}

impl<T> Default for Task<T> {
    fn default() -> Self {
        Self { rx: None }
    }
}

impl<T: Send + 'static> Task<T> {
    pub fn idle() -> Self {
        Self { rx: None }
    }

    pub fn spawn(&mut self, ctx: &egui::Context, work: impl FnOnce() -> T + Send + 'static) {
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("ui-task".into())
            .spawn(move || {
                // A panic drops the sender without sending, which `poll_or` reports.
                if let Ok(result) = catch_unwind(AssertUnwindSafe(work)) {
                    let _ = tx.send(result);
                } else {
                    drop(tx);
                }
                ctx.request_repaint();
            });
        self.rx = spawned.is_ok().then_some(rx);
    }

    pub fn running(&self) -> bool {
        self.rx.is_some()
    }

    /// The finished result, if any. When the worker died without a result,
    /// `on_failure` supplies one and the task becomes idle again.
    pub fn poll_or(&mut self, on_failure: impl FnOnce() -> T) -> Option<T> {
        let rx = self.rx.as_ref()?;
        match rx.try_recv() {
            Ok(result) => {
                self.rx = None;
                Some(result)
            }
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                self.rx = None;
                Some(on_failure())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn wait<T: Send + 'static>(task: &mut Task<T>, fail: impl Fn() -> T) -> T {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(v) = task.poll_or(&fail) {
                return v;
            }
            assert!(Instant::now() < deadline, "task never finished");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn delivers_a_result_and_goes_idle() {
        let ctx = egui::Context::default();
        let mut task = Task::idle();
        task.spawn(&ctx, || 7);
        assert_eq!(wait(&mut task, || 0), 7);
        assert!(!task.running());
    }

    #[test]
    fn a_panicking_worker_resets_the_task() {
        let ctx = egui::Context::default();
        let mut task: Task<i32> = Task::idle();
        task.spawn(&ctx, || panic!("worker failed"));
        assert_eq!(wait(&mut task, || -1), -1);
        assert!(!task.running());
    }
}
