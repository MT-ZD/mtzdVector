//! Memo of effect geometry (outline rings, extrusions, group silhouettes),
//! keyed by a hash of what the geometry depends on (outlines, stroke
//! geometry, each step's width / position / corners / offset), never by
//! colours. A colour change recomputes nothing; changing one step of a
//! stack reuses the steps before it; a group reuses the silhouettes of its
//! unchanged children.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex};

use kurbo::{BezPath, PathEl};

use crate::boolean::Polys;

/// Entries kept before the memo starts over (each can be large).
const CAP: usize = 384;

/// Area after a step, and the step's ring.
pub type StepGeo = Arc<(Polys, Polys)>;

static AREAS: Mutex<Option<HashMap<u64, Arc<Polys>>>> = Mutex::new(None);
static STEPS: Mutex<Option<HashMap<u64, StepGeo>>> = Mutex::new(None);
static PATHS: Mutex<Option<HashMap<u64, Arc<BezPath>>>> = Mutex::new(None);
thread_local! {
    /// Ring steps computed on this thread (memo misses), for tests.
    pub static STEP_MISSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Whether `key` is a step already computed.
pub fn has_step(key: u64) -> bool {
    STEPS.lock().unwrap().as_ref().is_some_and(|m| m.contains_key(&key))
}

// ---------------------------------------------------------------------------
// Background ring chains: while a shape is edited, its outline rings are
// worked out on another thread and the canvas shows the ones it had until
// they're ready, so dragging inside a big group with outlines stays smooth.
// ---------------------------------------------------------------------------

/// A computed chain: its final key and every step (see `render::ring_chain`).
pub type Chain = Arc<(u64, Vec<(u64, StepGeo, crate::document::GeoStep, bool)>)>;

/// The chain each shape (by id) showed last.
static LAST: Mutex<Option<HashMap<u64, Chain>>> = Mutex::new(None);
/// Shapes with a chain being computed.
static RUNNING: Mutex<Option<std::collections::HashSet<u64>>> = Mutex::new(None);
/// Bumped when a background chain is done (stale canvas caches rebuild).
static GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Asked to repaint when a background chain is done.
static REPAINT: std::sync::OnceLock<egui::Context> = std::sync::OnceLock::new();

thread_local! {
    /// Background chains are on for this thread (the window's).
    static BACKGROUND: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The caller can show an older chain (the canvas).
    static STALE_OK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// An older chain was shown since `allow_stale` began.
    static STALE_USED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Turns background chains on for the calling thread (the window's; tests
/// and headless renders stay exact); `ctx` repaints when one is done.
pub fn enable_background(ctx: &egui::Context) {
    let _ = REPAINT.set(ctx.clone());
    BACKGROUND.set(true);
}

pub fn generation() -> u64 {
    GENERATION.load(std::sync::atomic::Ordering::Acquire)
}

/// Runs `f` letting ring chains come from the background (older ones meanwhile).
/// Returns its result and whether an older chain was used.
pub fn allow_stale<T>(f: impl FnOnce() -> T) -> (T, bool) {
    let (ok, used) = (STALE_OK.replace(true), STALE_USED.replace(false));
    let r = f();
    let stale = STALE_USED.replace(used);
    STALE_OK.set(ok);
    if stale {
        STALE_USED.set(true);
    }
    (r, stale)
}

/// The chain `id` should show for `key`: computed here when it's cheap (its
/// steps are memoised), the caller can't take an older one, or there is
/// none; otherwise the older one, while `compute` runs in the background.
pub fn chain(id: u64, key: u64, compute: impl FnOnce() -> Chain + Send + 'static) -> Chain {
    let last = || LAST.lock().unwrap().as_ref().and_then(|m| m.get(&id).cloned());
    let remember = |c: &Chain| {
        let mut g = LAST.lock().unwrap();
        let m = g.get_or_insert_with(HashMap::new);
        if m.len() >= CAP * 4 {
            m.clear();
        }
        m.insert(id, c.clone());
    };
    if let Some(c) = last().filter(|c| c.0 == key) {
        return c;
    }
    if BACKGROUND.get() && STALE_OK.get() && !has_step(key)
        && let Some(old) = last()
    {
        let start = RUNNING.lock().unwrap().get_or_insert_with(Default::default).insert(id);
        if start {
            std::thread::spawn(move || {
                // Done (or failed): the shape can start another.
                struct Done(u64);
                impl Drop for Done {
                    fn drop(&mut self) {
                        if let Ok(mut r) = RUNNING.lock() {
                            r.get_or_insert_with(Default::default).remove(&self.0);
                        }
                        GENERATION.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                        if let Some(ctx) = REPAINT.get() {
                            ctx.request_repaint();
                        }
                    }
                }
                let _done = Done(id);
                let c = compute();
                LAST.lock().unwrap().get_or_insert_with(HashMap::new).insert(id, c);
            });
        }
        STALE_USED.set(true);
        return old;
    }
    let c = compute();
    remember(&c);
    c
}

fn get_or<T: Clone>(map: &Mutex<Option<HashMap<u64, T>>>, key: u64, f: impl FnOnce() -> T) -> T {
    if let Some(v) = map.lock().unwrap().as_ref().and_then(|m| m.get(&key)) {
        return v.clone();
    }
    // Computed without holding the lock (other threads export meanwhile).
    let v = f();
    let mut g = map.lock().unwrap();
    let m = g.get_or_insert_with(HashMap::new);
    if m.len() >= CAP {
        m.clear();
    }
    m.insert(key, v.clone());
    v
}

pub fn area(key: u64, f: impl FnOnce() -> Polys) -> Arc<Polys> {
    get_or(&AREAS, key, || Arc::new(f()))
}

pub fn path(key: u64, f: impl FnOnce() -> BezPath) -> Arc<BezPath> {
    get_or(&PATHS, key, || Arc::new(f()))
}

pub fn step(key: u64, f: impl FnOnce() -> (Polys, Polys)) -> StepGeo {
    get_or(&STEPS, key, || {
        STEP_MISSES.with(|m| m.set(m.get() + 1));
        Arc::new(f())
    })
}

/// Hasher for memo keys.
pub struct Key(std::collections::hash_map::DefaultHasher);

impl Key {
    pub fn new(tag: &str) -> Self {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        tag.hash(&mut h);
        Key(h)
    }

    pub fn u64(mut self, v: u64) -> Self {
        v.hash(&mut self.0);
        self
    }

    pub fn f64(self, v: f64) -> Self {
        self.u64(v.to_bits())
    }

    pub fn str(mut self, s: &str) -> Self {
        s.hash(&mut self.0);
        self
    }

    /// A coordinate, to a millionth (a moved shape's relative coordinates
    /// can differ in the last bits).
    fn coord(mut self, v: f64) -> Self {
        ((v * 1e6).round() as i64).hash(&mut self.0);
        self
    }

    /// An offset (to a millionth).
    pub fn vec(self, v: kurbo::Vec2) -> Self {
        self.coord(v.x).coord(v.y)
    }

    pub fn path(mut self, p: &BezPath) -> Self {
        for el in p.elements() {
            let (tag, pts): (u8, [Option<kurbo::Point>; 3]) = match *el {
                PathEl::MoveTo(a) => (0, [Some(a), None, None]),
                PathEl::LineTo(a) => (1, [Some(a), None, None]),
                PathEl::QuadTo(a, b) => (2, [Some(a), Some(b), None]),
                PathEl::CurveTo(a, b, c) => (3, [Some(a), Some(b), Some(c)]),
                PathEl::ClosePath => (4, [None; 3]),
            };
            tag.hash(&mut self.0);
            for q in pts.into_iter().flatten() {
                self = self.coord(q.x).coord(q.y);
            }
        }
        self
    }

    /// Any serializable value (stroke geometry and the like).
    pub fn json<T: serde::Serialize>(self, v: &T) -> Self {
        let s = serde_json::to_string(v).unwrap_or_default();
        self.str(&s)
    }

    pub fn finish(&self) -> u64 {
        self.0.finish()
    }
}
