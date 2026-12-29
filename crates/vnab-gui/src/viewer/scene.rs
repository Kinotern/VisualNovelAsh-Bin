//! One worker and one pending request; explicit inputs freeze the story clock.
use std::sync::{Arc, Condvar, Mutex};
use vnab_core::{
    Task,
    browse::Frame,
    scene::{Input, Request, Scene, Wait},
};
struct Rendered {
    frame: Frame,
    request: Request,
    wait: Option<Wait>,
}
struct Mailbox {
    request: Option<(u64, Request)>,
    result: Option<(u64, Result<Rendered, String>)>,
    stop: bool,
    active: Option<Task>,
}
struct Shared {
    mailbox: Mutex<Mailbox>,
    ready: Condvar,
}
pub(super) struct State {
    shared: Arc<Shared>,
    scene: Scene,
    presented: Option<Request>,
    inputs: Vec<Input>,
    pub time: f64,
    pub speed: f64,
    pub seed: u64,
    pub wait: Option<Wait>,
    generation: u64,
    sent: Option<(u64, u64, u64)>,
    fps: f64,
}
impl State {
    pub fn new(scene: Scene) -> Self {
        let fps = f64::from(scene.fps.clamp(1, 120));
        let shared = Arc::new(Shared { mailbox: Mutex::new(Mailbox { request: None, result: None, stop: false, active: None }), ready: Condvar::new() });
        let worker = shared.clone();
        let source = scene.clone();
        std::thread::spawn(move || {
            #[cfg(windows)]
            let mut renderer = vnab_scene::Renderer::new(source.size, 1280).map_err(|e| format!("{e:#}"));
            loop {
                let (generation, request, task) = {
                    let mut m = worker.mailbox.lock().unwrap_or_else(|e| e.into_inner());
                    while m.request.is_none() && !m.stop {
                        m = worker.ready.wait(m).unwrap_or_else(|e| e.into_inner());
                    }
                    if m.stop {
                        return;
                    }
                    let Some((generation, request)) = m.request.take() else {
                        continue;
                    };
                    let task = Task::silent();
                    m.active = Some(task.clone());
                    (generation, request, task)
                };
                let result = (|| -> anyhow::Result<Rendered> {
                    task.check()?;
                    let sample = source.source.sample(request.clone(), &task)?;
                    #[cfg(windows)]
                    let frame = renderer.as_mut().map_err(|e| anyhow::anyhow!("{e}"))?.render(&sample, source.source.as_ref(), &task)?;
                    #[cfg(not(windows))]
                    let frame = {
                        let _ = &sample;
                        anyhow::bail!("Procedural GPU preview currently requires Windows")
                    };
                    let mut request = request;
                    if let Some(wait) = &sample.wait {
                        request.time = wait.at;
                    }
                    Ok(Rendered { frame, request, wait: sample.wait })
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
        Self { shared, scene, presented: None, inputs: Vec::new(), time: 0., speed: 1., seed: 1, wait: None, generation: 0, sent: None, fps }
    }
    pub fn snapshot(&self) -> Option<(Scene, Request)> {
        self.presented.clone().map(|r| (self.scene.clone(), r))
    }
    pub fn seek(&mut self, time: f64) {
        let time = time.clamp(0., 3600.);
        if time < self.time {
            self.inputs.retain(|input| input.at < time);
        }
        self.invalidate(time);
    }
    fn invalidate(&mut self, time: f64) {
        self.time = time;
        self.generation += 1;
        self.sent = None;
        self.wait = None;
        let mut m = self.shared.mailbox.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(task) = &m.active {
            task.cancel();
        }
        m.request = None;
        m.result = None;
    }
    pub fn restart(&mut self) {
        self.inputs.clear();
        self.seek(0.);
    }
    pub fn advance(&mut self, choice: u32) {
        let Some(wait) = self.wait.as_ref() else {
            return;
        };
        if wait.input >= 4096 || wait.input > self.inputs.len() || (choice as usize) >= wait.choices.len() {
            return;
        }
        let at = wait.at;
        self.inputs.truncate(wait.input);
        self.inputs.push(Input { at, choice });
        self.invalidate(at);
    }
    pub fn reroll(&mut self) {
        self.seed = self.seed.wrapping_add(1);
        self.restart();
    }
    pub fn pending(&self) -> bool {
        let m = self.shared.mailbox.lock().unwrap_or_else(|e| e.into_inner());
        m.active.is_some() || m.request.is_some() || m.result.is_some()
    }
    pub fn tick(&mut self, dt: f64, playing: bool) -> Option<Result<Frame, String>> {
        if playing && self.wait.as_ref().is_none_or(|w| self.time < w.until) {
            self.time = (self.time + dt * self.speed).min(self.wait.as_ref().map_or(3600., |w| w.until));
        }
        let key = (self.generation, (self.time * self.fps).floor().to_bits(), self.seed);
        let mut m = self.shared.mailbox.lock().unwrap_or_else(|e| e.into_inner());
        if self.sent != Some(key) {
            m.request = Some((self.generation, Request { time: self.time, seed: self.seed, inputs: self.inputs.clone() }));
            self.sent = Some(key);
            self.shared.ready.notify_one();
        }
        let result = m.result.take().filter(|(g, _)| *g == self.generation).map(|(_, r)| r);
        drop(m);
        result.map(|r| {
            r.map(|shown| {
                if let Some(wait) = &shown.wait {
                    self.time = wait.at;
                }
                self.wait = shown.wait;
                self.presented = Some(shown.request);
                shown.frame
            })
        })
    }
}
impl Drop for State {
    fn drop(&mut self) {
        let mut m = self.shared.mailbox.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(task) = &m.active {
            task.cancel();
        }
        m.stop = true;
        m.request = None;
        m.result = None;
        self.shared.ready.notify_one();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Empty;
    impl vnab_core::scene::Source for Empty {
        fn sample(&self, _: Request, _: &Task) -> anyhow::Result<vnab_core::scene::Sample> {
            unreachable!()
        }
        fn texture(&self, _: &str, _: &Task) -> anyhow::Result<vnab_core::scene::Texture> {
            unreachable!()
        }
    }
    // No rendering worker is started: these regressions exercise state transitions.
    fn fixture() -> State {
        State {
            shared: Arc::new(Shared { mailbox: Mutex::new(Mailbox { request: None, result: None, stop: false, active: None }), ready: Condvar::new() }),
            scene: Scene { size: [1, 1], fps: 60, source: Arc::new(Empty) },
            presented: None,
            inputs: vec![Input { at: 1., choice: 0 }, Input { at: 2., choice: 1 }],
            time: 3.,
            speed: 1.,
            seed: 5,
            wait: None,
            generation: 0,
            sent: None,
            fps: 60.,
        }
    }
    #[test]
    fn rewind_clears_future_choices() {
        let mut state = fixture();
        state.seek(1.5);
        assert_eq!(state.inputs.len(), 1);
        state.wait = Some(Wait { at: 1.5, until: 1.5, input: 1, label: String::new(), choices: vec!["A".into(), "B".into()] });
        state.advance(0);
        assert_eq!(state.inputs.len(), 2);
        assert_eq!(state.inputs[1].at, 1.5);
        assert_eq!(state.inputs[1].choice, 0);
        state.restart();
        assert!(state.inputs.is_empty());
        let old_seed = state.seed;
        state.reroll();
        assert_eq!(state.seed, old_seed + 1);
        assert!(!state.pending());
    }
    #[test]
    fn export_keeps_last_presented_context() {
        let mut state = fixture();
        let request = Request { time: 1., seed: 3, inputs: vec![Input { at: 0.5, choice: 1 }] };
        state.presented = Some(request);
        state.seek(2.);
        state.seed = 99;
        let (_, shown) = state.snapshot().unwrap();
        assert_eq!(shown.time, 1.);
        assert_eq!(shown.seed, 3);
        assert_eq!(shown.inputs[0].choice, 1);
    }
    #[test]
    fn waits_finish_effects_without_choosing_for_user() {
        let mut state = fixture();
        state.time = 1.;
        state.inputs.clear();
        state.wait = Some(Wait { at: 1., until: 2., input: 0, label: String::new(), choices: vec!["Continue".into()] });
        assert!(state.tick(10., false).is_none());
        assert_eq!(state.time, 1.);
        assert!(state.tick(0.5, true).is_none());
        assert_eq!(state.time, 1.5);
        state.tick(10., true);
        assert_eq!(state.time, 2.);
        state.tick(10., true);
        assert_eq!(state.time, 2.);
        assert!(state.inputs.is_empty());
        let task = Task::silent();
        state.shared.mailbox.lock().unwrap().active = Some(task.clone());
        let generation = state.generation;
        state.seek(1.);
        assert!(task.check().is_err());
        assert!(state.generation > generation);
        state.shared.mailbox.lock().unwrap().result = Some((
            generation,
            Ok(Rendered {
                frame: Frame { width: 1, height: 1, channels: 4, pixels: vec![0; 4], delay_ms: 0 },
                request: Request { time: 3., seed: 5, inputs: Vec::new() },
                wait: None,
            }),
        ));
        assert!(state.tick(0., false).is_none());
        assert!(state.presented.is_none());
    }
}
