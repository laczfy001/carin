//! Fájlműveletek háttérszálon. A felülettel csatornán beszél, GTK-t nem használ.
//!
//! Alapelvek:
//!  * fájl előbb ideiglenes néven íródik a célmappába, és csak a kész másolat kap végleges nevet;
//!  * áthelyezéskor a forrás csak sikeres és ellenőrzött másolás után törlődik;
//!  * megszakításkor félkész fájl nem marad.

use crate::archive::{self, Fail};
use gtk::gio::{self, prelude::*, FileCopyFlags, FileQueryInfoFlags, FileType, IOErrorEnum};
use crate::i18n::tr;
use gtk::glib;
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Copy,
    Move,
    Trash,
    Delete,
    /// Visszaállítás a kukából az eredeti helyre.
    Restore,
    /// Kitömörítés a célmappába.
    Extract,
    /// Betömörítés: a cél maga a létrejövő csomag.
    Compress,
}

#[derive(Clone, Debug)]
pub struct Job {
    pub kind: Kind,
    pub sources: Vec<String>,
    pub dest: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Choice {
    Overwrite,
    Both,
    Skip,
    Retry,
    Cancel,
}

#[derive(Clone, Copy, Debug)]
pub struct Answer {
    pub choice: Choice,
    pub all: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Side {
    pub size: u64,
    pub modified: i64,
    pub is_dir: bool,
}

#[derive(Debug)]
pub enum Question {
    Conflict { name: String, dest: String, src: Side, dst: Side },
    Error { name: String, text: String },
    /// Jelszóval védett csomag. A beírt jelszó a tárolóba kerül.
    Password { name: String, again: bool, slot: Arc<Mutex<String>> },
}

#[derive(Clone, Debug, Default)]
pub struct Progress {
    pub done: u64,
    pub total: u64,
    pub files_done: u64,
    pub files_total: u64,
    pub current: String,
}

#[derive(Clone, Debug, Default)]
pub struct Summary {
    pub cancelled: bool,
    pub skipped: u64,
    pub failed: u64,
    /// Elemek, amelyek helyén nincs kuka (például hálózati meghajtón).
    pub no_trash: Vec<String>,
}

pub enum Msg {
    Progress(Progress),
    Ask(Question, mpsc::Sender<Answer>),
    Done(Summary),
}

#[derive(Clone)]
pub struct Control {
    pub cancel: gio::Cancellable,
    pub paused: Arc<AtomicBool>,
}

impl Control {
    pub fn new() -> Self {
        Self { cancel: gio::Cancellable::new(), paused: Arc::new(AtomicBool::new(false)) }
    }
    pub fn stop(&self) {
        self.cancel.cancel();
        self.paused.store(false, Ordering::SeqCst);
    }
}

struct Stop;

fn pack_error(e: Fail) -> glib::Error {
    match e {
        Fail::Cancelled => glib::Error::new(IOErrorEnum::Cancelled, tr("Megszakítva")),
        Fail::Missing => glib::Error::new(IOErrorEnum::NotFound, tr("Ehhez a bsdtar program kell. A csomag neve Debianon libarchive-tools, Fedorán bsdtar, Archon libarchive.")),
        Fail::Password => glib::Error::new(IOErrorEnum::PermissionDenied, "passphrase"),
        Fail::Text(t) => glib::Error::new(IOErrorEnum::Failed, &t),
    }
}
const NOFOLLOW: FileQueryInfoFlags = FileQueryInfoFlags::NOFOLLOW_SYMLINKS;
const ATTRS: &str = "standard::type,standard::size,standard::name,standard::display-name,time::modified,id::file,id::filesystem";
const NONE: Option<&gio::Cancellable> = None;

/// A folyamatjelzés külön él, hogy másolás közben a visszahívás is írhassa.
struct Meter {
    tx: async_channel::Sender<Msg>,
    ctl: Control,
    p: RefCell<Progress>,
    last: Cell<Option<Instant>>,
}

impl Meter {
    fn tick(&self, force: bool) {
        let due = self.last.get().is_none_or(|t| t.elapsed() > Duration::from_millis(80));
        if force || due {
            self.last.set(Some(Instant::now()));
            let _ = self.tx.send_blocking(Msg::Progress(self.p.borrow().clone()));
        }
        while self.ctl.paused.load(Ordering::SeqCst) && !self.ctl.cancel.is_cancelled() {
            std::thread::sleep(Duration::from_millis(60));
        }
    }
}

/// Kukában lévő elem: a mögötte álló fájl, a leíró fájlja és az eredeti helye.
fn trashed(f: &gio::File) -> Option<(gio::File, gio::File, Option<gio::File>)> {
    if !f.has_uri_scheme("trash") || !f.parent().is_some_and(|p| p.parent().is_none()) {
        return None;
    }
    let i = f.query_info("standard::target-uri,trash::orig-path", NOFOLLOW, NONE).ok()?;
    let real = gio::File::for_uri(&i.attribute_string("standard::target-uri")?);
    let mut name = real.basename()?.into_os_string();
    name.push(".trashinfo");
    let info = real.parent()?.parent()?.child("info").child(name);
    let orig = i.attribute_byte_string("trash::orig-path").map(|p| gio::File::for_path(p.as_str()));
    Some((real, info, orig))
}

struct Worker {
    kind: Kind,
    m: Meter,
    all_conflicts: Option<Choice>,
    skip_errors: bool,
    sum: Summary,
}

/// Külön szálon elindítja a feladatot.
pub fn spawn(job: Job, ctl: Control, tx: async_channel::Sender<Msg>) {
    std::thread::spawn(move || run(job, ctl, tx));
}

pub fn run(job: Job, ctl: Control, tx: async_channel::Sender<Msg>) {
    let mut w = Worker {
        kind: job.kind,
        m: Meter { tx: tx.clone(), ctl, p: RefCell::default(), last: Cell::new(None) },
        all_conflicts: None,
        skip_errors: false,
        sum: Summary::default(),
    };
    if w.job(&job).is_err() {
        w.sum.cancelled = true;
    }
    w.m.p.borrow_mut().current.clear();
    w.m.tick(true);
    let _ = tx.send_blocking(Msg::Done(w.sum));
}

pub fn display(f: &gio::File) -> String {
    f.basename().map(|b| b.to_string_lossy().into_owned()).unwrap_or_else(|| f.uri().to_string())
}

/// „kép.jpg” → „kép (2).jpg”; a „.tar.gz” egyben marad.
pub fn numbered(name: &str, n: u32) -> String {
    let cut = match name.rfind('.') {
        Some(i) if i > 0 => match name[..i].rfind('.') {
            Some(j) if j > 0 && &name[j..i] == ".tar" => j,
            _ => i,
        },
        _ => name.len(),
    };
    format!("{} ({}){}", &name[..cut], n, &name[cut..])
}

fn unique(dir: &gio::File, name: &Path) -> gio::File {
    let base = name.to_string_lossy();
    let mut n = 2;
    loop {
        let f = dir.child(numbered(&base, n));
        if f.query_info("standard::type", NOFOLLOW, NONE).is_err() {
            return f;
        }
        n += 1;
    }
}

/// Helyi útvonalnál a szimbolikus hivatkozásokat is feloldja.
fn real(f: &gio::File) -> gio::File {
    match f.path().and_then(|p| std::fs::canonicalize(p).ok()) {
        Some(p) if f.is_native() => gio::File::for_path(p),
        _ => f.clone(),
    }
}

fn cancelled(e: &glib::Error) -> bool {
    e.matches(IOErrorEnum::Cancelled)
}

fn side(i: &gio::FileInfo) -> Side {
    Side {
        size: i.size().max(0) as u64,
        modified: i.attribute_uint64("time::modified") as i64,
        is_dir: i.file_type() == FileType::Directory,
    }
}

fn children(dir: &gio::File, c: &gio::Cancellable) -> Result<Vec<PathBuf>, glib::Error> {
    let e = dir.enumerate_children("standard::name", NOFOLLOW, Some(c))?;
    let mut v = vec![];
    while let Some(i) = e.next_file(Some(c))? {
        v.push(i.name());
    }
    Ok(v)
}

/// A tömörítő ezen át látja a megszakítást és jelenti a haladást.
struct Eye<'a> {
    m: &'a Meter,
    start: u64,
    size: u64,
}

impl archive::Watch for Eye<'_> {
    fn cancelled(&self) -> bool {
        self.m.ctl.cancel.is_cancelled()
    }
    fn paused(&self) -> bool {
        self.m.ctl.paused.load(Ordering::SeqCst)
    }
    fn progress(&self, done: u64) {
        self.m.p.borrow_mut().done = self.start + done.min(self.size);
        // Szünetben itt nem várunk: a tömörítőt a hívó állítja meg.
        if !self.paused() {
            self.m.tick(false);
        }
    }
}

impl Worker {
    fn c(&self) -> gio::Cancellable {
        self.m.ctl.cancel.clone()
    }

    fn check(&self) -> Result<(), Stop> {
        self.m.tick(false);
        if self.m.ctl.cancel.is_cancelled() { Err(Stop) } else { Ok(()) }
    }

    fn ask(&self, q: Question) -> Result<Answer, Stop> {
        let (tx, rx) = mpsc::channel();
        self.m.tx.send_blocking(Msg::Ask(q, tx)).map_err(|_| Stop)?;
        match rx.recv() {
            Ok(a) if a.choice != Choice::Cancel => Ok(a),
            _ => {
                self.m.ctl.cancel.cancel();
                Err(Stop)
            }
        }
    }

    /// Hibánál megkérdezi a felhasználót: újra, kihagyás vagy leállítás. `None` = kihagyva.
    fn attempt<T>(&mut self, name: &str, mut f: impl FnMut(&Self) -> Result<T, glib::Error>) -> Result<Option<T>, Stop> {
        loop {
            match f(self) {
                Ok(v) => return Ok(Some(v)),
                Err(e) if cancelled(&e) || self.m.ctl.cancel.is_cancelled() => return Err(Stop),
                Err(e) => {
                    if !self.skip_errors {
                        let a = self.ask(Question::Error { name: name.into(), text: e.message().into() })?;
                        if a.choice == Choice::Retry {
                            continue;
                        }
                        self.skip_errors = a.all;
                    }
                    self.sum.failed += 1;
                    return Ok(None);
                }
            }
        }
    }

    fn scan(&self, f: &gio::File) -> Result<(u64, u64), Stop> {
        self.check()?;
        let Ok(i) = f.query_info(ATTRS, NOFOLLOW, Some(&self.c())) else { return Ok((0, 0)) };
        if i.file_type() != FileType::Directory {
            return Ok((i.size().max(0) as u64, 1));
        }
        let mut t = (0, 0);
        for n in children(f, &self.c()).unwrap_or_default() {
            let s = self.scan(&f.child(n))?;
            t = (t.0 + s.0, t.1 + s.1);
        }
        Ok(t)
    }

    fn add(&self, bytes: u64, files: u64) {
        let mut p = self.m.p.borrow_mut();
        p.done += bytes;
        p.files_done += files;
    }

    fn job(&mut self, job: &Job) -> Result<(), Stop> {
        let sources: Vec<gio::File> = job.sources.iter().map(|u| gio::File::for_uri(u)).collect();
        if job.kind == Kind::Trash {
            self.m.p.borrow_mut().files_total = sources.len() as u64;
            for f in &sources {
                self.check()?;
                let name = display(f);
                self.m.p.borrow_mut().current = name.clone();
                match f.trash(Some(&self.c())) {
                    Err(e) if e.matches(IOErrorEnum::NotSupported) => self.sum.no_trash.push(f.uri().into()),
                    Ok(()) => {}
                    Err(_) => {
                        self.attempt(&name, |w| f.trash(Some(&w.c())))?;
                    }
                }
                self.add(0, 1);
            }
            return Ok(());
        }
        if matches!(job.kind, Kind::Extract | Kind::Compress) {
            return self.pack(job, &sources);
        }
        for f in &sources {
            let (b, n) = self.scan(&trashed(f).map_or(f.clone(), |t| t.0))?;
            let mut p = self.m.p.borrow_mut();
            p.total += b;
            p.files_total += n;
        }
        if job.kind == Kind::Delete {
            for f in &sources {
                self.delete(f)?;
            }
            return Ok(());
        }
        if job.kind == Kind::Restore {
            self.kind = Kind::Move;
            for f in &sources {
                let Some((real, info, Some(orig))) = trashed(f) else {
                    self.attempt(&display(f), |_| -> Result<(), glib::Error> { Err(glib::Error::new(IOErrorEnum::NotFound, tr("Nem tudni, honnan került a kukába."))) })?;
                    continue;
                };
                let (Some(dir), Some(base)) = (orig.parent(), orig.basename()) else { continue };
                let made = self.attempt(&display(&orig), |w| match dir.make_directory_with_parents(Some(&w.c())) {
                    Err(e) if !e.matches(IOErrorEnum::Exists) => Err(e),
                    _ => Ok(()),
                })?;
                if made.is_some() && self.item(&real, &dir, &base)? {
                    let _ = info.delete(NONE);
                }
            }
            return Ok(());
        }
        let Some(dest) = job.dest.as_ref().map(|d| gio::File::for_uri(d)) else { return Ok(()) };
        let rd = real(&dest);
        for f in &sources {
            let bin = trashed(f);
            let own = bin.as_ref().and_then(|t| t.2.as_ref()?.basename());
            let f = bin.as_ref().map_or(f, |t| &t.0);
            let name = display(f);
            let is_dir = f.query_file_type(NOFOLLOW, NONE) == FileType::Directory;
            let rf = real(f);
            if is_dir && (rd.equal(&rf) || rd.has_prefix(&rf)) {
                self.attempt(&name, |_| -> Result<(), glib::Error> {
                    Err(glib::Error::new(IOErrorEnum::Failed, tr("Egy mappa nem kerülhet saját magába.")))
                })?;
                continue;
            }
            let Some(base) = own.or_else(|| f.basename()) else { continue };
            if self.item(f, &dest, &base)? && self.kind == Kind::Move {
                if let Some((_, info, _)) = &bin {
                    let _ = info.delete(NONE);
                }
            }
        }
        Ok(())
    }

    fn pack(&mut self, job: &Job, sources: &[gio::File]) -> Result<(), Stop> {
        let local = |f: &gio::File| f.path().ok_or_else(|| glib::Error::new(IOErrorEnum::NotSupported, tr("Ezen a helyen nem lehet tömöríteni. Másold előbb a saját gépedre.")));
        let Some(dest) = job.dest.as_ref().map(|d| gio::File::for_uri(d)) else { return Ok(()) };
        for f in sources {
            let (b, n) = self.scan(f)?;
            let mut p = self.m.p.borrow_mut();
            p.total += b;
            p.files_total += n;
        }
        if job.kind == Kind::Compress {
            let name = display(&dest);
            self.m.p.borrow_mut().current = name.clone();
            let size = self.m.p.borrow().total;
            self.attempt(&name, |w| {
                let to = local(&dest)?;
                let dir = local(&sources[0].parent().unwrap_or_else(|| dest.clone()))?;
                let names: Vec<_> = sources.iter().filter_map(|f| f.basename()).map(|b| b.into_os_string()).collect();
                archive::compress(&dir, &names, &to, &Eye { m: &w.m, start: 0, size }).map(|_| ()).map_err(pack_error)
            })?;
            return Ok(());
        }
        let mut start = 0;
        for f in sources {
            self.check()?;
            let name = display(f);
            self.m.p.borrow_mut().current = name.clone();
            let size = f.query_info(ATTRS, NOFOLLOW, NONE).map_or(0, |i| i.size().max(0) as u64);
            let slot: Arc<Mutex<String>> = Arc::default();
            let mut again = false;
            loop {
                let need = Cell::new(false);
                let done = self.attempt(&name, |w| {
                    let pw = slot.lock().map(|s| s.clone()).unwrap_or_default();
                    match archive::extract(&local(f)?, &local(&dest)?, Some(&pw).filter(|p| !p.is_empty()).map(|p| p.as_str()), &Eye { m: &w.m, start, size }) {
                        Ok(_) => Ok(()),
                        Err(Fail::Password) => {
                            need.set(true);
                            Ok(())
                        }
                        Err(e) => Err(pack_error(e)),
                    }
                })?;
                if done.is_none() || !need.get() {
                    break;
                }
                let a = self.ask(Question::Password { name: name.clone(), again, slot: slot.clone() })?;
                if a.choice == Choice::Skip {
                    self.sum.skipped += 1;
                    break;
                }
                again = true;
            }
            start += size;
            let mut p = self.m.p.borrow_mut();
            p.done = start;
            p.files_done += 1;
        }
        Ok(())
    }

    fn delete(&mut self, f: &gio::File) -> Result<bool, Stop> {
        self.check()?;
        let name = display(f);
        self.m.p.borrow_mut().current = name.clone();
        let Some(i) = self.attempt(&name, |w| f.query_info(ATTRS, NOFOLLOW, Some(&w.c())))? else { return Ok(false) };
        let dir = i.file_type() == FileType::Directory;
        let mut full = true;
        // A kuka maga törli a mappák tartalmát, abba kívülről nem lehet belenyúlni.
        if dir && !f.has_uri_scheme("trash") {
            let Some(ch) = self.attempt(&name, |w| children(f, &w.c()))? else { return Ok(false) };
            for n in ch {
                full &= self.delete(&f.child(n))?;
            }
        }
        if !full {
            return Ok(false);
        }
        let ok = self.attempt(&name, |w| f.delete(Some(&w.c())))?.is_some();
        if !dir {
            self.add(i.size().max(0) as u64, 1);
        }
        Ok(ok)
    }

    /// Egy elem másolása vagy áthelyezése. Igaz, ha hiánytalanul sikerült.
    fn item(&mut self, src: &gio::File, dir: &gio::File, base: &Path) -> Result<bool, Stop> {
        self.check()?;
        let name = base.to_string_lossy().into_owned();
        self.m.p.borrow_mut().current = name.clone();
        let Some(si) = self.attempt(&name, |w| src.query_info(ATTRS, NOFOLLOW, Some(&w.c())))? else { return Ok(false) };
        let is_dir = si.file_type() == FileType::Directory;
        let mut dst = dir.child(base);
        let mut replace = false;

        let found = self.attempt(&name, |w| match dst.query_info(ATTRS, NOFOLLOW, Some(&w.c())) {
            Ok(i) => Ok(Some(i)),
            Err(e) if e.matches(IOErrorEnum::NotFound) => Ok(None),
            Err(e) => Err(e),
        })?;
        let Some(found) = found else { return Ok(false) };
        if let Some(di) = found {
            let id = |i: &gio::FileInfo| (i.attribute_as_string("id::filesystem"), i.attribute_as_string("id::file"));
            let same = src.equal(&dst) || (id(&si).1.is_some() && id(&si) == id(&di));
            if same && self.kind == Kind::Move {
                self.sum.skipped += 1;
                return Ok(false);
            }
            let dst_dir = di.file_type() == FileType::Directory;
            let choice = if same {
                Choice::Both
            } else {
                match self.all_conflicts {
                    // Fájl sosem írhat felül mappát, és fordítva: ilyenkor mindig kérdezünk.
                    Some(c) if c != Choice::Overwrite || dst_dir == is_dir => c,
                    _ => {
                        let a = self.ask(Question::Conflict {
                            name: name.clone(),
                            dest: dir.parse_name().into(),
                            src: side(&si),
                            dst: side(&di),
                        })?;
                        if a.all {
                            self.all_conflicts = Some(a.choice);
                        }
                        a.choice
                    }
                }
            };
            match choice {
                Choice::Overwrite if dst_dir == is_dir => replace = true,
                Choice::Both => dst = unique(dir, base),
                _ => {
                    self.sum.skipped += 1;
                    let (b, n) = self.scan(src)?;
                    self.add(b, n);
                    return Ok(false);
                }
            }
        }

        if is_dir {
            self.folder(src, &dst, replace, &name)
        } else {
            self.file(src, &dst, replace, &name, si.size().max(0) as u64)
        }
    }

    fn folder(&mut self, src: &gio::File, dst: &gio::File, merge: bool, name: &str) -> Result<bool, Stop> {
        if self.kind == Kind::Move && !merge {
            // Azonos fájlrendszeren egyetlen átnevezés elég.
            let r = self.attempt(name, |w| {
                match src.move_(dst, FileCopyFlags::NOFOLLOW_SYMLINKS | FileCopyFlags::NO_FALLBACK_FOR_MOVE, Some(&w.c()), None) {
                    Ok(()) => Ok(true),
                    Err(e) if e.matches(IOErrorEnum::WouldRecurse) || e.matches(IOErrorEnum::NotSupported) => Ok(false),
                    Err(e) => Err(e),
                }
            })?;
            match r {
                None => return Ok(false),
                Some(true) => {
                    let (b, n) = self.scan(dst)?;
                    self.add(b, n);
                    return Ok(true);
                }
                Some(false) => {}
            }
        }
        if !merge && self.attempt(name, |w| dst.make_directory(Some(&w.c())))?.is_none() {
            return Ok(false);
        }
        let Some(ch) = self.attempt(name, |w| children(src, &w.c()))? else { return Ok(false) };
        let mut full = true;
        for n in ch {
            full &= self.item(&src.child(&n), dst, &n)?;
        }
        if !merge {
            let _ = src.copy_attributes(dst, FileCopyFlags::ALL_METADATA | FileCopyFlags::NOFOLLOW_SYMLINKS, NONE);
        }
        if self.kind == Kind::Move && full {
            full = self.attempt(name, |w| src.delete(Some(&w.c())))?.is_some();
        }
        Ok(full)
    }

    fn file(&mut self, src: &gio::File, dst: &gio::File, replace: bool, name: &str, size: u64) -> Result<bool, Stop> {
        let over = if replace { FileCopyFlags::OVERWRITE } else { FileCopyFlags::NONE };
        let quick = FileCopyFlags::NOFOLLOW_SYMLINKS | FileCopyFlags::NO_FALLBACK_FOR_MOVE | over;
        let start = self.m.p.borrow().done;
        let mv = self.kind == Kind::Move;
        let done = self.attempt(name, |w| {
            w.m.p.borrow_mut().done = start;
            if mv {
                match src.move_(dst, quick, Some(&w.c()), None) {
                    Ok(()) => return Ok(true),
                    Err(e) if e.matches(IOErrorEnum::NotSupported) || e.matches(IOErrorEnum::WouldRecurse) => {}
                    Err(e) => return Err(e),
                }
            }
            w.copy_safely(src, dst, over, start)?;
            Ok(false)
        })?;
        let mut p = self.m.p.borrow_mut();
        p.done = start + size;
        p.files_done += 1;
        drop(p);
        match done {
            None => Ok(false),
            Some(true) => Ok(true),
            Some(false) if mv => Ok(self.attempt(name, |w| src.delete(Some(&w.c())))?.is_some()),
            Some(false) => Ok(true),
        }
    }

    /// Helyi másolás kis adagokban, hogy a folyamatjelző pontos, a megszakítás pedig azonnali legyen.
    /// (A GIO saját másolója egyetlen hívással akár 2 GB-ot is átküld.)
    fn copy_local(&self, src: &Path, tmp: &Path, seen: &mut dyn FnMut(u64)) -> Result<(), glib::Error> {
        use std::io::Read;
        use std::os::unix::fs::OpenOptionsExt;
        let err = |e: std::io::Error| match e.raw_os_error() {
            Some(28) => glib::Error::new(IOErrorEnum::NoSpace, tr("Nincs elég szabad hely a célhelyen.")),
            Some(122) => glib::Error::new(IOErrorEnum::NoSpace, tr("Betelt a tárhelykereted (kvóta).")),
            Some(1 | 13) => glib::Error::new(IOErrorEnum::PermissionDenied, tr("Nincs jogosultságod ehhez.")),
            Some(30) => glib::Error::new(IOErrorEnum::ReadOnly, tr("A célhely csak olvasható.")),
            _ => glib::Error::new(IOErrorEnum::Failed, &e.to_string()),
        };
        let a = std::fs::File::open(src).map_err(err)?;
        let mut b = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(tmp).map_err(err)?;
        let mut n = 0;
        loop {
            if self.m.ctl.cancel.is_cancelled() {
                return Err(glib::Error::new(IOErrorEnum::Cancelled, tr("Megszakítva")));
            }
            let k = std::io::copy(&mut (&a).take(8 << 20), &mut b).map_err(err)?;
            if k == 0 {
                break;
            }
            n += k;
            seen(n);
        }
        if self.kind == Kind::Move {
            // A forrást csak akkor töröljük, ha a másolat már biztosan a lemezen van.
            b.sync_all().map_err(err)?;
        }
        if let Ok(m) = a.metadata() {
            let _ = b.set_permissions(m.permissions());
        }
        Ok(())
    }

    fn copy_safely(&self, src: &gio::File, dst: &gio::File, over: FileCopyFlags, start: u64) -> Result<(), glib::Error> {
        static N: AtomicU32 = AtomicU32::new(0);
        let parent = dst.parent().ok_or_else(|| glib::Error::new(IOErrorEnum::Failed, tr("Nincs célmappa.")))?;
        let tmp = parent.child(format!(".carin-{}-{}.resz", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let flags = FileCopyFlags::NOFOLLOW_SYMLINKS | FileCopyFlags::ALL_METADATA;
        let c = self.c();
        let r = (|| {
            let mut seen = |n: u64| {
                self.m.p.borrow_mut().done = start + n;
                self.m.tick(false);
            };
            match (src.is_native(), src.path(), tmp.path()) {
                (true, Some(a), Some(b)) if tmp.is_native() && a.symlink_metadata().is_ok_and(|m| m.is_file()) => {
                    self.copy_local(&a, &b, &mut seen)?;
                    let _ = src.copy_attributes(&tmp, flags, NONE);
                }
                _ => src.copy(&tmp, flags, Some(&c), Some(&mut |n, _| seen(n.max(0) as u64)))?,
            }
            // Megszakadt hálózatnál is kiderüljön, ha a másolat rövidebb lett.
            let i = tmp.query_info("standard::type,standard::size", NOFOLLOW, Some(&c))?;
            if i.file_type() == FileType::Regular {
                let now = src.query_info("standard::size", NOFOLLOW, Some(&c))?.size();
                if i.size() != now {
                    return Err(glib::Error::new(IOErrorEnum::Failed, tr("A másolat mérete eltér az eredetiétől.")));
                }
            }
            tmp.move_(dst, over | FileCopyFlags::NOFOLLOW_SYMLINKS | FileCopyFlags::NO_FALLBACK_FOR_MOVE, Some(&c), None)
        })();
        if r.is_err() {
            let _ = tmp.delete(NONE);
        }
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{symlink, PermissionsExt};

    struct Dir(PathBuf);
    impl Dir {
        fn new(base: &str) -> Self {
            static N: AtomicU32 = AtomicU32::new(0);
            let p = PathBuf::from(base).join(format!("carin-teszt-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
            fs::create_dir_all(&p).unwrap();
            Dir(p)
        }
        fn w(&self, rel: &str, s: &str) -> PathBuf {
            let p = self.0.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, s).unwrap();
            p
        }
        fn r(&self, rel: &str) -> String {
            fs::read_to_string(self.0.join(rel)).unwrap_or_else(|_| "NINCS".into())
        }
        fn has(&self, rel: &str) -> bool {
            self.0.join(rel).symlink_metadata().is_ok()
        }
        fn names(&self, rel: &str) -> Vec<String> {
            let mut v: Vec<_> = fs::read_dir(self.0.join(rel)).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
            v.sort();
            v
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn uri(p: &Path) -> String {
        gio::File::for_path(p).uri().into()
    }

    fn go(kind: Kind, src: &[&Path], dest: Option<&Path>, mut f: impl FnMut(&Question) -> Answer) -> (Summary, u32) {
        let (tx, rx) = async_channel::unbounded();
        spawn(Job { kind, sources: src.iter().map(|p| uri(p)).collect(), dest: dest.map(uri) }, Control::new(), tx);
        let mut asked = 0;
        loop {
            match rx.recv_blocking().unwrap() {
                Msg::Ask(q, r) => {
                    asked += 1;
                    assert!(asked < 50, "végtelen kérdezés");
                    r.send(f(&q)).unwrap();
                }
                Msg::Done(s) => return (s, asked),
                Msg::Progress(p) => assert!(p.done <= p.total || p.total == 0, "{p:?}"),
            }
        }
    }
    fn a(choice: Choice) -> Answer {
        Answer { choice, all: false }
    }
    fn never(q: &Question) -> Answer {
        panic!("váratlan kérdés: {q:?}")
    }

    #[test]
    fn nevek() {
        assert_eq!(numbered("kép.jpg", 2), "kép (2).jpg");
        assert_eq!(numbered("a.tar.gz", 3), "a (3).tar.gz");
        assert_eq!(numbered(".rejtett", 2), ".rejtett (2)");
        assert_eq!(numbered("mappa", 2), "mappa (2)");
    }

    #[test]
    fn mappa_masolasa_jogokkal_es_hivatkozassal() {
        let d = Dir::new("/tmp");
        let f = d.w("a/x/ő ű.txt", "szöveg");
        fs::set_permissions(&f, fs::Permissions::from_mode(0o640)).unwrap();
        symlink("nem-létezik", d.0.join("a/link")).unwrap();
        fs::create_dir(d.0.join("cel")).unwrap();
        let (s, _) = go(Kind::Copy, &[&d.0.join("a")], Some(&d.0.join("cel")), never);
        assert_eq!((s.failed, s.skipped, s.cancelled), (0, 0, false));
        assert_eq!(d.r("cel/a/x/ő ű.txt"), "szöveg");
        assert_eq!(fs::metadata(d.0.join("cel/a/x/ő ű.txt")).unwrap().permissions().mode() & 0o777, 0o640);
        assert_eq!(fs::read_link(d.0.join("cel/a/link")).unwrap(), PathBuf::from("nem-létezik"));
        assert_eq!(d.r("a/x/ő ű.txt"), "szöveg");
    }

    #[test]
    fn utkozesek() {
        for (ch, eredeti, uj) in [(Choice::Overwrite, "új", "NINCS"), (Choice::Both, "régi", "új"), (Choice::Skip, "régi", "NINCS")] {
            let d = Dir::new("/tmp");
            let f = d.w("f.txt", "új");
            d.w("cel/f.txt", "régi");
            go(Kind::Copy, &[&f], Some(&d.0.join("cel")), |_| a(ch));
            assert_eq!(d.r("cel/f.txt"), eredeti);
            assert_eq!(d.r("cel/f (2).txt"), uj);
            assert_eq!(d.names("cel").len(), if ch == Choice::Both { 2 } else { 1 });
        }
    }

    #[test]
    fn mindre_ervenyes_valasz() {
        let d = Dir::new("/tmp");
        let v: Vec<_> = (0..4).map(|i| { d.w(&format!("cel/{i}"), "régi"); d.w(&format!("{i}"), "új") }).collect();
        let r: Vec<&Path> = v.iter().map(|p| p.as_path()).collect();
        let (_, n) = go(Kind::Copy, &r, Some(&d.0.join("cel")), |_| Answer { choice: Choice::Overwrite, all: true });
        assert_eq!(n, 1);
        assert_eq!(d.r("cel/3"), "új");
    }

    #[test]
    fn mappak_osszefesulese_megtartja_a_regieket() {
        for kind in [Kind::Copy, Kind::Move] {
            let d = Dir::new("/tmp");
            d.w("m/uj", "u");
            d.w("cel/m/regi", "r");
            go(kind, &[&d.0.join("m")], Some(&d.0.join("cel")), |_| a(Choice::Overwrite));
            assert_eq!(d.names("cel/m"), ["regi", "uj"]);
            assert_eq!(d.has("m"), kind == Kind::Copy);
        }
    }

    #[test]
    fn fajl_nem_ir_felul_mappat() {
        let d = Dir::new("/tmp");
        let f = d.w("x", "fájl");
        d.w("cel/x/fontos", "1");
        go(Kind::Move, &[&f], Some(&d.0.join("cel")), |_| Answer { choice: Choice::Overwrite, all: true });
        assert_eq!(d.r("cel/x/fontos"), "1");
        assert_eq!(d.r("x"), "fájl");
    }

    #[test]
    fn onmagaba_es_onmagara() {
        let d = Dir::new("/tmp");
        let f = d.w("a/f.txt", "1");
        fs::create_dir(d.0.join("a/b")).unwrap();
        symlink(d.0.join("a/b"), d.0.join("kerulo")).unwrap();
        for cel in ["a", "a/b", "kerulo"] {
            for k in [Kind::Copy, Kind::Move] {
                let (s, _) = go(k, &[&d.0.join("a")], Some(&d.0.join(cel)), |_| a(Choice::Skip));
                assert_eq!(s.failed, 1);
            }
        }
        assert_eq!(d.names("a"), ["b", "f.txt"]);
        go(Kind::Copy, &[&f], Some(&d.0.join("a")), never);
        assert_eq!(d.r("a/f (2).txt"), "1");
        go(Kind::Move, &[&f], Some(&d.0.join("a")), never);
        assert_eq!(d.r("a/f.txt"), "1");
    }

    #[test]
    fn athelyezes_masik_fajlrendszerre() {
        let (d, m) = (Dir::new("/tmp"), Dir::new("/dev/shm"));
        d.w("a/b/c", "adat");
        d.w("a/d", "2");
        symlink("d", d.0.join("a/l")).unwrap();
        let (s, _) = go(Kind::Move, &[&d.0.join("a")], Some(&m.0), never);
        assert_eq!(s.failed, 0);
        assert_eq!(m.r("a/b/c"), "adat");
        assert!(m.has("a/l") && !d.has("a"));
    }

    #[test]
    fn athelyezeskor_a_kihagyott_fajl_forrasa_megmarad() {
        let (d, m) = (Dir::new("/tmp"), Dir::new("/dev/shm"));
        d.w("a/1", "új");
        d.w("a/2", "új");
        m.w("a/1", "régi");
        go(Kind::Move, &[&d.0.join("a")], Some(&m.0), |q| match q {
            Question::Conflict { src, .. } if src.is_dir => a(Choice::Overwrite),
            _ => a(Choice::Skip),
        });
        assert_eq!((d.r("a/1"), m.r("a/1"), m.r("a/2")), ("új".into(), "régi".into(), "új".into()));
        assert!(!d.has("a/2"));
    }

    #[test]
    fn megszakitas_nem_hagy_szemetet() {
        // Konténerekben a /dev/shm gyakran csak 64 MB: ott ez a próba nem futtatható.
        let free = gio::File::for_path("/dev/shm").query_filesystem_info("filesystem::free", NONE).map_or(0, |i| i.attribute_uint64("filesystem::free"));
        if free < 400 << 20 {
            eprintln!("kihagyva: kevés a hely a /dev/shm alatt");
            return;
        }
        let (d, m) = (Dir::new("/tmp"), Dir::new("/dev/shm"));
        let f = d.0.join("nagy");
        fs::write(&f, vec![7u8; 300 << 20]).unwrap();
        m.w("nagy", "régi");
        let (tx, rx) = async_channel::unbounded();
        let ctl = Control::new();
        spawn(Job { kind: Kind::Move, sources: vec![uri(&f)], dest: Some(uri(&m.0)) }, ctl.clone(), tx);
        let sum = loop {
            match rx.recv_blocking().unwrap() {
                Msg::Ask(_, r) => { r.send(a(Choice::Overwrite)).unwrap(); }
                Msg::Progress(p) if p.done > 0 && p.done < p.total => ctl.stop(),
                Msg::Done(s) => break s,
                _ => {}
            }
        };
        assert!(sum.cancelled, "túl gyors volt a másolás");
        assert_eq!(m.names(""), ["nagy"]);
        assert_eq!(m.r("nagy"), "régi");
        assert_eq!(fs::metadata(&f).unwrap().len(), 300 << 20);
    }

    #[test]
    fn hiba_kihagyasa_es_ujraprobalas() {
        let d = Dir::new("/tmp");
        fs::create_dir(d.0.join("cel")).unwrap();
        let (s, n) = go(Kind::Copy, &[&d.0.join("nincs")], Some(&d.0.join("cel")), |q| {
            assert!(matches!(q, Question::Error { .. }));
            d.w("nincs", "már van");
            a(Choice::Retry)
        });
        assert_eq!((s.failed, n), (0, 1));
        assert_eq!(d.r("cel/nincs"), "már van");
    }

    #[test]
    fn torles_nem_koveti_a_hivatkozast() {
        let d = Dir::new("/tmp");
        d.w("fontos/f", "1");
        d.w("t/x/y", "2");
        symlink(d.0.join("fontos"), d.0.join("t/l")).unwrap();
        go(Kind::Delete, &[&d.0.join("t")], None, never);
        assert!(!d.has("t"));
        assert_eq!(d.r("fontos/f"), "1");
    }
}
