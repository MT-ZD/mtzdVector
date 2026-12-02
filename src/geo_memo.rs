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

    pub fn path(mut self, p: &BezPath) -> Self {
        for el in p.elements() {
            let (tag, pts): (u8, &[kurbo::Point]) = match el {
                PathEl::MoveTo(a) => (0, std::slice::from_ref(a)),
                PathEl::LineTo(a) => (1, std::slice::from_ref(a)),
                PathEl::QuadTo(a, b) => {
                    2u8.hash(&mut self.0);
                    for q in [a, b] {
                        q.x.to_bits().hash(&mut self.0);
                        q.y.to_bits().hash(&mut self.0);
                    }
                    continue;
                }
                PathEl::CurveTo(a, b, c) => {
                    3u8.hash(&mut self.0);
                    for q in [a, b, c] {
                        q.x.to_bits().hash(&mut self.0);
                        q.y.to_bits().hash(&mut self.0);
                    }
                    continue;
                }
                PathEl::ClosePath => (4, &[]),
            };
            tag.hash(&mut self.0);
            for q in pts {
                q.x.to_bits().hash(&mut self.0);
                q.y.to_bits().hash(&mut self.0);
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
