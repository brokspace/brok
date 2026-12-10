//! An embedding model that is loaded when a text needs it and freed after a
//! while without use (brokspace/brok#72).
//!
//! The model is the largest thing indexing holds (about 0.5 GB with the
//! quantized weights). Opening the index, searching by keywords and finding
//! that nothing changed need no vectors, and a daemon sits idle most of the
//! day, so the `low` profile and `embeddings.unload_after_secs` keep the
//! model out of memory until a text has to be embedded.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use anyhow::Result;

use super::{EmbedKind, Embedder};

/// How a model is loaded (again, after it was freed).
pub type Loader = Box<dyn Fn() -> Result<Arc<dyn Embedder>> + Send + Sync>;

/// An [`Embedder`] that loads its model on first use and can free it when idle.
///
/// [`Embedder::dims`] and [`Embedder::model_id`] are known without the model.
pub struct LazyEmbedder {
    dims: usize,
    model_id: String,
    load: Loader,
    idle: Option<Duration>,
    state: Mutex<State>,
    /// This embedder, for the thread that waits for the idle time.
    me: Weak<LazyEmbedder>,
}

#[derive(Default)]
struct State {
    model: Option<Arc<dyn Embedder>>,
    /// When a text was last embedded (or the model loaded).
    last_used: Option<Instant>,
    /// Texts being embedded now: the model is not freed meanwhile.
    busy: usize,
    /// Whether a thread is waiting for the idle time to pass.
    watching: bool,
    /// Times the model was loaded (tests and diagnostics).
    loads: usize,
}

impl LazyEmbedder {
    /// An embedder that calls `load` when first needed. With `idle` set, the
    /// model is dropped after that long without a text to embed and loaded
    /// again by the next one.
    pub fn new(dims: usize, model_id: &str, idle: Option<Duration>, load: Loader) -> Arc<Self> {
        Arc::new_cyclic(|me| Self {
            dims,
            model_id: model_id.to_owned(),
            load,
            idle,
            state: Mutex::default(),
            me: me.clone(),
        })
    }

    /// Whether the model is in memory now.
    pub fn is_loaded(&self) -> bool {
        self.state().model.is_some()
    }

    /// How many times the model was loaded.
    pub fn loads(&self) -> usize {
        self.state().loads
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The model, loading it first if needed; marks it busy until the
    /// returned guard is dropped.
    fn acquire(&self) -> Result<Use<'_>> {
        let mut state = self.state();
        let model = match &state.model {
            Some(model) => Arc::clone(model),
            None => {
                let model = (self.load)()?;
                state.model = Some(Arc::clone(&model));
                state.loads += 1;
                model
            }
        };
        state.busy += 1;
        state.last_used = Some(Instant::now());
        if let Some(idle) = self.idle.filter(|_| !state.watching) {
            state.watching = true;
            let weak = self.me.clone();
            let spawned = std::thread::Builder::new().name("brok-model-idle".into()).spawn(move || watch(&weak, idle));
            if spawned.is_err() {
                // Without the watcher the model simply stays loaded.
                state.watching = false;
            }
        }
        drop(state);
        Ok(Use { owner: self, model })
    }
}

/// A model in use: it is not freed while this exists.
struct Use<'a> {
    owner: &'a LazyEmbedder,
    model: Arc<dyn Embedder>,
}

impl Drop for Use<'_> {
    fn drop(&mut self) {
        let mut state = self.owner.state();
        state.busy = state.busy.saturating_sub(1);
        state.last_used = Some(Instant::now());
    }
}

/// Frees the model once `idle` has passed without use, then ends. Holds the
/// embedder only while it looks, so dropping the index lets it go.
fn watch(embedder: &Weak<LazyEmbedder>, idle: Duration) {
    loop {
        let wait = {
            let Some(embedder) = embedder.upgrade() else { return };
            let mut state = embedder.state();
            let since = state.last_used.map_or(idle, |t| t.elapsed());
            if state.busy == 0 && since >= idle {
                let model = state.model.take();
                state.watching = false;
                drop(state);
                drop(model);
                crate::os::release_freed_memory();
                tracing::info!("embedding model unloaded after {}s without use", idle.as_secs());
                return;
            }
            // Busy: look again in a moment; otherwise when the time is up.
            if state.busy > 0 { idle.min(Duration::from_secs(1)) } else { idle - since }
        };
        std::thread::sleep(wait.max(Duration::from_millis(5)));
    }
}

impl Embedder for LazyEmbedder {
    fn dims(&self) -> usize {
        self.dims
    }

    fn model_id(&self) -> &str {
        &self.model_id
    }

    fn embed(&self, texts: &[String], kind: EmbedKind) -> Result<Vec<Vec<f32>>> {
        let held = self.acquire()?;
        held.model.embed(texts, kind)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    struct Fixed {
        pause: Duration,
    }

    impl Embedder for Fixed {
        fn dims(&self) -> usize {
            2
        }
        fn model_id(&self) -> &str {
            "fixed"
        }
        fn embed(&self, texts: &[String], _kind: EmbedKind) -> Result<Vec<Vec<f32>>> {
            std::thread::sleep(self.pause);
            Ok(texts.iter().map(|_| vec![1.0, 0.0]).collect())
        }
    }

    fn lazy(idle: Option<Duration>, pause: Duration) -> (Arc<LazyEmbedder>, Arc<AtomicUsize>) {
        let loaded = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&loaded);
        let load: Loader = Box::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(Arc::new(Fixed { pause }) as Arc<dyn Embedder>)
        });
        (LazyEmbedder::new(2, "fixed", idle, load), loaded)
    }

    fn wait_until(what: &str, condition: impl Fn() -> bool) {
        let started = Instant::now();
        while !condition() {
            assert!(started.elapsed() < Duration::from_secs(5), "{what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn nothing_is_loaded_until_a_text_needs_it() {
        let (model, loaded) = lazy(None, Duration::ZERO);
        assert_eq!((model.dims(), model.model_id()), (2, "fixed"));
        assert!(!model.is_loaded());
        assert_eq!(loaded.load(Ordering::SeqCst), 0);
        let texts = vec!["a".to_owned(), "b".to_owned()];
        assert_eq!(model.embed(&texts, EmbedKind::Document).unwrap().len(), 2);
        model.embed(&texts, EmbedKind::Query).unwrap();
        assert!(model.is_loaded());
        assert_eq!(loaded.load(Ordering::SeqCst), 1, "loaded once, then reused");
    }

    #[test]
    fn without_a_time_to_unload_the_model_stays() {
        let (model, _) = lazy(None, Duration::ZERO);
        model.embed(&["a".to_owned()], EmbedKind::Document).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        assert!(model.is_loaded());
    }

    #[test]
    fn an_idle_model_is_freed_and_loaded_again_when_needed() {
        let (model, loaded) = lazy(Some(Duration::from_millis(60)), Duration::ZERO);
        let texts = vec!["a".to_owned()];
        model.embed(&texts, EmbedKind::Document).unwrap();
        assert!(model.is_loaded());
        wait_until("the idle model was not freed", || !model.is_loaded());
        assert_eq!(model.embed(&texts, EmbedKind::Document).unwrap(), vec![vec![1.0, 0.0]]);
        assert_eq!(loaded.load(Ordering::SeqCst), 2);
        assert_eq!(model.loads(), 2);
    }

    #[test]
    fn a_model_at_work_is_not_freed() {
        // The text takes longer than the idle time.
        let (model, loaded) = lazy(Some(Duration::from_millis(30)), Duration::from_millis(200));
        model.embed(&["a".to_owned()], EmbedKind::Document).unwrap();
        assert_eq!(loaded.load(Ordering::SeqCst), 1);
        // Used just now: still there, and freed only after the idle time.
        assert!(model.is_loaded());
        wait_until("the model was not freed after the work", || !model.is_loaded());
    }

    #[test]
    fn a_failed_load_is_reported_and_tried_again() {
        let tries = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&tries);
        let load: Loader = Box::new(move || {
            if counter.fetch_add(1, Ordering::SeqCst) == 0 {
                anyhow::bail!("model file is damaged");
            }
            Ok(Arc::new(Fixed { pause: Duration::ZERO }) as Arc<dyn Embedder>)
        });
        let model = LazyEmbedder::new(2, "fixed", None, load);
        let texts = vec!["a".to_owned()];
        assert!(model.embed(&texts, EmbedKind::Document).unwrap_err().to_string().contains("damaged"));
        assert!(!model.is_loaded());
        assert!(model.embed(&texts, EmbedKind::Document).is_ok());
    }
}
