//! A shared wall-clock budget across recovery, optimization and emission.
use crate::Task;
use anyhow::{Result, ensure};
use std::cell::RefCell;
use std::marker::PhantomData;
use std::rc::Rc;
use std::time::{Duration, Instant};

const DEFAULT_DEVIRT_TIMEOUT_SECS: u64 = 180;

thread_local! {
    static CURRENT_TASK: RefCell<Option<Task>> = const { RefCell::new(None) };
}

/// A nested task binding for synchronous analysis on the calling worker.
/// The guard cannot move to another thread; budgets retain their own task clone.
#[must_use]
pub(crate) struct TaskScope {
    previous: Option<Task>,
    thread: PhantomData<Rc<()>>,
}

impl Drop for TaskScope {
    fn drop(&mut self) {
        CURRENT_TASK.with(|slot| {
            *slot.borrow_mut() = self.previous.take();
        });
    }
}

pub(crate) fn task_scope(task: &Task) -> TaskScope {
    let previous = CURRENT_TASK.with(|slot| slot.replace(Some(task.clone())));
    TaskScope { previous, thread: PhantomData }
}

/// Preserve the host cancellation sentinel through the static recovery chain.
pub(crate) fn check_task() -> Result<()> {
    let task = CURRENT_TASK.with(|slot| slot.borrow().clone());
    if let Some(task) = task {
        task.check()?;
    }
    Ok(())
}

#[derive(Clone)]
pub(crate) struct Budget {
    started: Instant,
    limit: Duration,
    task: Option<Task>,
}
impl Budget {
    pub fn new() -> Result<Self> {
        check_task()?;
        Ok(Self { started: Instant::now(), limit: Duration::from_secs(DEFAULT_DEVIRT_TIMEOUT_SECS), task: CURRENT_TASK.with(|slot| slot.borrow().clone()) })
    }
    pub fn check(&self, stage: &str, detail: impl std::fmt::Display) -> Result<()> {
        if let Some(task) = &self.task {
            task.check()?;
        }
        let elapsed = self.started.elapsed();
        ensure!(elapsed < self.limit, "devirt timed out after {:.1}s (limit {}s), stage={stage}: {detail}", elapsed.as_secs_f64(), self.limit.as_secs());
        Ok(())
    }
}
