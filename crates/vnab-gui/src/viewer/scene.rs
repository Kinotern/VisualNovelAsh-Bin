//! One worker and at most one pending request/result per procedural preview.
use std::sync::{Arc, Condvar, Mutex};
use vnab_core::{
    Task,
    browse::Frame,
    scene::{Request, Scene},
};

struct Mailbox {
    request: Option<(u64, Request)>,
    result: Option<(u64, Result<Frame, String>)>,
    stop: bool,
    active: Option<Task>,
}
struct Shared {
    mailbox: Mutex<Mailbox>,
    ready: Condvar,
}
pub(super) struct State {
    shared: Arc<Shared>,
    pub time: f64,
    pub speed: f64,
    pub seed: u64,
    generation: u64,
    sent: Option<(u64, u64, u64)>,
    fps: f64,
}
impl State {
    pub fn new(scene: Scene) -> Self {
        let fps = f64::from(scene.fps.clamp(1, 120));
        let shared = Arc::new(Shared { mailbox: Mutex::new(Mailbox { request: None, result: None, stop: false, active: None }), ready: Condvar::new() });
        let worker = shared.clone();
        std::thread::spawn(move || {
            #[cfg(windows)]
            let mut renderer = vnab_scene::Renderer::new(scene.size, 1280).map_err(|e| format!("{e:#}"));
            loop {
                let (generation, request, task) = {
                    let mut m = worker.mailbox.lock().unwrap_or_else(|e| e.into_inner());
                    while m.request.is_none() && !m.stop {
                        m = worker.ready.wait(m).unwrap_or_else(|e| e.into_inner())
                    }
                    if m.stop {
                        return;
                    }
                    let (generation, request) = m.request.take().unwrap();
                    let task = Task::silent();
                    m.active = Some(task.clone());
                    (generation, request, task)
                };
                let result = (|| -> anyhow::Result<Frame> {
                    task.check()?;
                    let sample = scene.source.sample(request, &task)?;
                    #[cfg(windows)]
                    {
                        renderer.as_mut().map_err(|e| anyhow::anyhow!("{e}"))?.render(&sample, scene.source.as_ref(), &task)
                    }
                    #[cfg(not(windows))]
                    {
                        let _ = sample;
                        anyhow::bail!("Procedural GPU preview currently requires Windows")
                    }
                })()
                .map_err(|e| format!("{e:#}"));
                let mut m = worker.mailbox.lock().unwrap_or_else(|e| e.into_inner());
                m.active = None;
                if m.stop {
                    return;
                }
                m.result = Some((generation, result));
            }
        });
        Self { shared, time: 0., speed: 1., seed: 1, generation: 0, sent: None, fps }
    }
    pub fn seek(&mut self, time: f64) {
        self.time = time.clamp(0., 3600.);
        self.generation += 1;
        self.sent = None;
        let mut m = self.shared.mailbox.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(task) = &m.active {
            task.cancel()
        }
        m.request = None;
        m.result = None;
    }
    pub fn reroll(&mut self) {
        self.seed = self.seed.wrapping_add(1);
        self.seek(self.time)
    }
    pub fn pending(&self) -> bool {
        let m = self.shared.mailbox.lock().unwrap_or_else(|e| e.into_inner());
        m.active.is_some() || m.request.is_some() || m.result.is_some()
    }
    pub fn tick(&mut self, dt: f64, playing: bool) -> Option<Result<Frame, String>> {
        if playing {
            self.time = (self.time + dt * self.speed).min(3600.)
        }
        // Quantize presentation requests, not delta time. Source replay advances
        // every fixed logical tick even if the worker skipped intermediate draws.
        let time = (self.time * self.fps).floor() / self.fps;
        let key = (self.generation, time.to_bits(), self.seed);
        let mut m = self.shared.mailbox.lock().unwrap_or_else(|e| e.into_inner());
        if self.sent != Some(key) {
            m.request = Some((self.generation, Request { time, seed: self.seed }));
            self.sent = Some(key);
            self.shared.ready.notify_one()
        }
        m.result.take().filter(|(generation, _)| *generation == self.generation).map(|(_, result)| result)
    }
}
impl Drop for State {
    fn drop(&mut self) {
        let mut m = self.shared.mailbox.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(task) = &m.active {
            task.cancel()
        }
        m.stop = true;
        m.request = None;
        m.result = None;
        self.shared.ready.notify_one()
    }
}
