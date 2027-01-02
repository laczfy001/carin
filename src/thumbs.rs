//! Képek kicsinyítése két háttérszálon, hogy a lista görgetése ne akadjon.
use gtk::gdk_pixbuf::Pixbuf;
use gtk::{gdk, glib, prelude::*};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};

pub type Flag = Arc<AtomicBool>;

struct Req {
    id: u64,
    path: PathBuf,
    px: i32,
    drop: Flag,
}
struct Raw {
    w: i32,
    h: i32,
    stride: usize,
    alpha: bool,
    data: glib::Bytes,
    full: (i32, i32),
}

/// Kész kép és az eredeti mérete.
#[derive(Clone)]
pub struct Thumb {
    pub tex: gdk::Texture,
    pub full: (i32, i32),
}
type Callback = Box<dyn FnOnce(Option<Thumb>)>;

pub struct Thumbs {
    /// A hálózati képek külön szálon töltődnek, hogy egy elnémult meghajtó a helyieket ne tartsa fel.
    queue: [Arc<(Mutex<Vec<Req>>, Condvar)>; 2],
    waiting: RefCell<HashMap<u64, (String, Callback)>>,
    cache: RefCell<HashMap<String, Thumb>>,
    order: RefCell<VecDeque<String>>,
    next: Cell<u64>,
    /// A tárolt képek mérete bájtban.
    held: Cell<usize>,
}

/// Ennyi memóriát foglalhatnak a megjegyzett képek.
const KEEP: usize = 64 << 20;

fn load(path: &PathBuf, px: i32) -> Option<Raw> {
    let (kind, w, h) = Pixbuf::file_info(path)?;
    // A JPEG kicsinyítve olvasható, a többit előbb teljes méretben ki kell bontani.
    let max = if kind.name().is_some_and(|n| n == "jpeg") { 250_000_000 } else { 80_000_000 };
    if w <= 0 || h <= 0 || w as i64 * h as i64 > max {
        return None;
    }
    let p = if w > px || h > px { Pixbuf::from_file_at_scale(path, px, px, true) } else { Pixbuf::from_file(path) }.ok()?;
    // Az elforgatva tárolt fotónál a felbontás is fordítva értendő.
    let turned = p.option("orientation").is_some_and(|o| matches!(o.as_str(), "5" | "6" | "7" | "8"));
    let p = p.apply_embedded_orientation().unwrap_or(p);
    Some(Raw { w: p.width(), h: p.height(), stride: p.rowstride() as usize, alpha: p.has_alpha(), data: p.read_pixel_bytes(), full: if turned { (h, w) } else { (w, h) } })
}

impl Thumbs {
    pub fn new() -> Rc<Self> {
        let queue: [Arc<(Mutex<Vec<Req>>, Condvar)>; 2] = Default::default();
        let (tx, rx) = async_channel::unbounded::<(u64, Option<Raw>)>();
        for n in [0, 0, 1] {
            let (q, tx) = (queue[n].clone(), tx.clone());
            std::thread::spawn(move || loop {
                let mut g = q.0.lock().unwrap();
                // A legutóbb kért kép az első: az látszik éppen a képernyőn.
                let r = loop {
                    match g.pop() {
                        Some(r) => break r,
                        None => g = q.1.wait(g).unwrap(),
                    }
                };
                drop(g);
                let out = if r.drop.load(Ordering::Relaxed) { None } else { load(&r.path, r.px) };
                if tx.send_blocking((r.id, out)).is_err() {
                    return;
                }
            });
        }
        let me = Rc::new(Self { queue, waiting: RefCell::default(), cache: RefCell::default(), order: RefCell::default(), next: Cell::new(1), held: Cell::new(0) });
        let weak = Rc::downgrade(&me);
        glib::spawn_future_local(async move {
            while let Ok((id, raw)) = rx.recv().await {
                let Some(me) = weak.upgrade() else { return };
                let Some((key, cb)) = me.waiting.borrow_mut().remove(&id) else { continue };
                let t = raw.map(|r| {
                    let f = if r.alpha { gdk::MemoryFormat::R8g8b8a8 } else { gdk::MemoryFormat::R8g8b8 };
                    Thumb { tex: gdk::MemoryTexture::new(r.w, r.h, f, &r.data, r.stride).upcast(), full: r.full }
                });
                if let Some(t) = &t {
                    let cost = |t: &Thumb| t.tex.width() as usize * t.tex.height() as usize * 4;
                    let mut now = me.held.get() + cost(t);
                    match me.cache.borrow_mut().insert(key.clone(), t.clone()) {
                        // Ugyanazt kétszer is kérhették.
                        Some(old) => now -= cost(&old),
                        None => me.order.borrow_mut().push_back(key),
                    }
                    while now > KEEP {
                        let Some(old) = me.order.borrow_mut().pop_front() else { break };
                        if let Some(t) = me.cache.borrow_mut().remove(&old) {
                            now -= cost(&t);
                        }
                    }
                    me.held.set(now);
                }
                cb(t);
            }
        });
        me
    }

    pub fn get(&self, path: PathBuf, stamp: u64, px: i32, cb: impl FnOnce(Option<Thumb>) + 'static) -> Flag {
        let drop = Flag::default();
        let key = format!("{px}|{stamp}|{}", path.display());
        let hit = self.cache.borrow().get(&key).cloned();
        if let Some(t) = hit {
            cb(Some(t));
            return drop;
        }
        let id = self.next.replace(self.next.get() + 1);
        self.waiting.borrow_mut().insert(id, (key, Box::new(cb)));
        let q = &self.queue[crate::slow::mount_of(&gtk::gio::File::for_path(&path)).is_some() as usize];
        q.0.lock().unwrap().push(Req { id, path, px, drop: drop.clone() });
        q.1.notify_one();
        drop
    }
}
