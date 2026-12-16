//! Work kept off the interface thread, so that a part that takes a second to
//! compute does not stop the window.
//!
//! The editor's graph never leaves the interface thread. A job evaluates a
//! clone of it and makes the preview's triangles; the graph then adopts what
//! the job found, except for nodes edited in the meantime, and another job
//! follows for those. Until then the window shows the preview before.

use crate::document::PreviewChoices;
use crate::viewport::Scene;
use node_graph::{Graph, NodeId};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::Duration;

/// How long a frame waits for work it has just started. Most parts are done
/// by then, and the same frame shows them.
pub const QUICK: Duration = Duration::from_millis(8);

/// Runs `f` on a thread of its own and repaints the window when it ends. If
/// `f` panics, the receiver is disconnected.
pub fn spawn<T: Send + 'static>(ctx: &egui::Context, f: impl FnOnce() -> T + Send + 'static) -> Receiver<T> {
    struct Wake(egui::Context);
    impl Drop for Wake {
        fn drop(&mut self) {
            self.0.request_repaint();
        }
    }
    let (tx, rx) = mpsc::channel();
    let wake = Wake(ctx.clone());
    std::thread::spawn(move || {
        // Dropped in reverse order: the result is there when the window wakes.
        let _wake = wake;
        let tx = tx;
        let _ = tx.send(f());
    });
    rx
}

/// All that the preview depends on.
#[derive(Clone, PartialEq)]
pub struct Request {
    /// `Graph::stamp`.
    pub edit: u64,
    pub selected: Vec<NodeId>,
    pub choices: PreviewChoices,
}

struct Job {
    request: Request,
    stop: Arc<AtomicBool>,
    /// The evaluated clone, and the scene unless the job was stopped.
    done: Receiver<(Graph, Option<Scene>)>,
}

impl Job {
    fn start(graph: &Graph, request: Request, ctx: &egui::Context) -> Job {
        let stop = Arc::new(AtomicBool::new(false));
        let (mut graph, wanted, stopped) = (graph.clone(), request.clone(), Arc::clone(&stop));
        let done = spawn(ctx, move || {
            let finished = graph.evaluate_while(|| !stopped.load(Ordering::Relaxed));
            let scene = finished.then(|| Scene::from_graph(&graph, &wanted.selected, &wanted.choices));
            (graph, scene)
        });
        Job { request, stop, done }
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// What `Preview::update` has to tell.
pub enum News {
    Nothing,
    /// Show this.
    Scene(Scene),
    /// The job panicked. The same request is not tried again.
    Failed,
}

/// Keeps the graph evaluated and its preview up to date, one job at a time.
#[derive(Default)]
pub struct Preview {
    job: Option<Job>,
    shown: Option<Request>,
    failed: Option<Request>,
}

impl Preview {
    /// Takes over what a job has finished, and starts one if `wanted` is not
    /// what is shown. Call every frame. With `stop_outdated`, a job for an
    /// earlier edit is stopped; otherwise it runs to its end, so that a long
    /// drag shows something on the way.
    pub fn update(&mut self, graph: &mut Graph, wanted: &Request, stop_outdated: bool, ctx: &egui::Context) -> News {
        let mut news = News::Nothing;
        let mut patience = Duration::ZERO;
        loop {
            if let Some(job) = &self.job {
                match job.done.recv_timeout(patience) {
                    Ok((evaluated, scene)) => {
                        graph.adopt(evaluated);
                        if let Some(scene) = scene {
                            self.shown = Some(job.request.clone());
                            news = News::Scene(scene);
                        }
                        self.job = None;
                    }
                    Err(RecvTimeoutError::Timeout) => {
                        if stop_outdated && job.request.edit != wanted.edit {
                            job.stop.store(true, Ordering::Relaxed);
                        }
                        return news;
                    }
                    Err(RecvTimeoutError::Disconnected) => {
                        self.failed = self.job.take().map(|j| j.request.clone());
                        return News::Failed;
                    }
                }
            }
            if [&self.shown, &self.failed].into_iter().any(|r| r.as_ref() == Some(wanted)) {
                return news;
            }
            self.job = Some(Job::start(graph, wanted.clone(), ctx));
            patience = QUICK;
        }
    }

    /// Drops work for a graph that has been replaced, or its scene would
    /// still be shown.
    pub fn forget(&mut self) {
        self.job = None;
    }

    /// Whether computing the part as of this `Graph::stamp` panicked, so that
    /// there is no use waiting for it.
    pub fn failed_on(&self, edit: u64) -> bool {
        self.failed.as_ref().is_some_and(|r| r.edit == edit)
    }

    pub fn is_busy(&self) -> bool {
        self.job.is_some()
    }
}
