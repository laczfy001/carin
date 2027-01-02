//! Tulajdonságok: név, típus, méret, idők, társított program és jogok. A módosítás a Mentés gombra történik.
use crate::dialogs::{self, Dialog};
use crate::i18n::{tr, trf, trn};
use crate::ui::Ui;
use crate::util::*;
use gtk::{gio, glib, glib::clone, prelude::*};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

const NOFOLLOW: gio::FileQueryInfoFlags = gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS;
const ATTRS: &str = "standard::*,time::*,unix::mode,unix::uid,unix::gid,owner::user,owner::user-real,owner::group,access::can-rename,trash::orig-path,trash::deletion-date";

#[derive(Default, Clone)]
struct Count {
    files: u64,
    dirs: u64,
    bytes: u64,
    /// Nem olvasható mappák.
    closed: u64,
    done: bool,
}

/// Külön szálon végigszámolja a tartalmat. Hivatkozásba és a rendszermag látszatmappáiba nem lép be.
fn count(roots: Vec<gio::File>, c: gio::Cancellable, tx: async_channel::Sender<Count>) {
    let mut n = Count::default();
    let mut last = Instant::now();
    let mut todo = roots.clone();
    let mut top = roots.len();
    while let Some(f) = todo.pop() {
        if c.is_cancelled() {
            return;
        }
        // A kijelölt elemek közt fájl is lehet, a mélyebben fekvők mind mappák.
        let first = todo.len() < top;
        if first {
            top = todo.len();
            let Ok(i) = f.query_info("standard::type,standard::size", NOFOLLOW, Some(&c)) else { continue };
            if i.file_type() != gio::FileType::Directory {
                n.files += 1;
                n.bytes += i.attribute_uint64("standard::size");
                continue;
            }
            if roots.len() > 1 {
                n.dirs += 1;
            }
        }
        if f.is_native() && f.path().is_some_and(|p| ["/proc", "/sys", "/dev", "/run"].iter().any(|x| p.as_os_str() == *x)) {
            continue;
        }
        let Ok(e) = f.enumerate_children("standard::name,standard::type,standard::size", NOFOLLOW, Some(&c)) else {
            n.closed += 1;
            continue;
        };
        while let Ok(Some(i)) = e.next_file(Some(&c)) {
            if i.file_type() == gio::FileType::Directory {
                n.dirs += 1;
                todo.push(f.child(i.name()));
            } else {
                n.files += 1;
                n.bytes += i.attribute_uint64("standard::size");
            }
            if last.elapsed() > Duration::from_millis(120) {
                last = Instant::now();
                if tx.send_blocking(n.clone()).is_err() {
                    return;
                }
            }
        }
    }
    n.done = true;
    let _ = tx.send_blocking(n);
}

/// Számjegyek hármasával.
fn grouped(n: u64) -> String {
    let t = n.to_string();
    let mut out = String::new();
    for (i, c) in t.chars().enumerate() {
        if i > 0 && (t.len() - i) % 3 == 0 {
            out.push('\u{202f}');
        }
        out.push(c);
    }
    out
}

fn exact(b: u64) -> String {
    if b < 1000 { size(b) } else { format!("{} ({} B)", size(b), grouped(b)) }
}

/// Mappában lévő fájl új jogai: futtathatóvá nem tesszük, csak elvenni tudjuk a futtatást.
fn inner_mode(want: u32, old: u32, dir: bool) -> u32 {
    if dir { (old & 0o7000) | (want & 0o777) } else { (old & 0o7000) | (want & 0o666) | (old & want & 0o111) }
}

fn set_mode(f: &gio::File, m: u32) -> Result<(), glib::Error> {
    f.set_attribute_uint32("unix::mode", m, NOFOLLOW, None::<&gio::Cancellable>)
}

/// A mappa teljes tartalmán beállítja a jogokat. A sikertelen elemek számát adja vissza.
fn set_inside(dir: &gio::File, want: u32, c: &gio::Cancellable) -> u64 {
    let mut bad = 0;
    let Ok(e) = dir.enumerate_children("standard::name,standard::type,unix::mode", NOFOLLOW, Some(c)) else { return 1 };
    while let Ok(Some(i)) = e.next_file(Some(c)) {
        let f = dir.child(i.name());
        let old = i.attribute_uint32("unix::mode") & 0o7777;
        match i.file_type() {
            gio::FileType::Directory => {
                let m = inner_mode(want, old, true);
                // Előbb biztosan be tudjunk lépni, a végleges jog a tartalma után jön.
                if set_mode(&f, m | 0o700).is_err() {
                    bad += 1;
                    continue;
                }
                bad += set_inside(&f, want, c);
                bad += set_mode(&f, m).is_err() as u64;
            }
            gio::FileType::Regular => bad += set_mode(&f, inner_mode(want, old, false)).is_err() as u64,
            _ => {}
        }
    }
    bad
}

/// A felhasználó csoportjai: ezek közül választhat.
fn my_groups() -> Vec<(u32, String)> {
    let mut ids = vec![0 as libc::gid_t; 256];
    let n = unsafe { libc::getgroups(ids.len() as i32, ids.as_mut_ptr()) };
    ids.truncate(n.max(0) as usize);
    ids.push(unsafe { libc::getegid() });
    ids.sort_unstable();
    ids.dedup();
    let mut v: Vec<(u32, String)> = ids.into_iter().map(|g| (g, group_name(g))).collect();
    v.sort_by(|a, b| a.1.cmp(&b.1));
    v
}

fn group_name(g: u32) -> String {
    // Csak a fő szálról hívjuk, így a közös átmeneti tároló nem gond.
    unsafe {
        let p = libc::getgrgid(g);
        if p.is_null() { g.to_string() } else { std::ffi::CStr::from_ptr((*p).gr_name).to_string_lossy().into_owned() }
    }
}

struct Rows {
    grid: gtk::Grid,
    n: Cell<i32>,
}

impl Rows {
    fn new() -> Self {
        Self { grid: gtk::Grid::builder().row_spacing(7).column_spacing(16).build(), n: Cell::new(0) }
    }

    fn widget(&self, name: &str, w: &impl IsA<gtk::Widget>) {
        self.grid.attach(&gtk::Label::builder().label(name).xalign(0.0).valign(gtk::Align::Start).css_classes(["dim"]).build(), 0, self.n.get(), 1, 1);
        self.grid.attach(w, 1, self.n.get(), 1, 1);
        self.n.set(self.n.get() + 1);
    }

    fn text(&self, name: &str, value: &str) -> gtk::Label {
        let l = gtk::Label::builder().label(value).xalign(0.0).hexpand(true).wrap(true).wrap_mode(gtk::pango::WrapMode::WordChar).max_width_chars(38).selectable(true).focusable(false).build();
        self.widget(name, &l);
        l
    }
}

/// A Jogok lap állapota.
struct Rights {
    /// A három futtatási jog egy kapcsolóként, az Általános lapra.
    run: gtk::CheckButton,
    page: gtk::Box,
    boxes: Vec<gtk::CheckButton>,
    group: Option<(gtk::DropDown, Vec<u32>)>,
    inside: gtk::CheckButton,
    old: u32,
    gid: u32,
}

impl Rights {
    fn mode(&self) -> u32 {
        self.boxes.iter().enumerate().fold(self.old & 0o7000, |m, (n, b)| if b.is_active() { m | 1 << (8 - n) } else { m })
    }

    fn new_group(&self) -> Option<u32> {
        let (d, ids) = self.group.as_ref()?;
        ids.get(d.selected() as usize).copied().filter(|g| *g != self.gid)
    }

    fn new(f: &gio::File, i: &gio::FileInfo) -> Rc<Self> {
        let dir = is_dir(i);
        let (uid, gid) = (i.attribute_uint32("unix::uid"), i.attribute_uint32("unix::gid"));
        let me = unsafe { libc::geteuid() };
        // Távoli gépen nem tudjuk, kik vagyunk: ott a kiszolgáló dönt.
        let can = !f.is_native() || me == 0 || me == uid;
        let old = i.attribute_uint32("unix::mode") & 0o7777;
        let page = gtk::Box::new(gtk::Orientation::Vertical, 12);
        let g = gtk::Grid::builder().row_spacing(8).column_spacing(16).build();
        for (n, t) in [tr("Olvasás"), tr("Írás"), if dir { tr("Belépés") } else { tr("Futtatás") }].iter().enumerate() {
            g.attach(&gtk::Label::builder().label(*t).css_classes(["dim"]).build(), n as i32 + 2, 0, 1, 1);
        }
        let user = i.attribute_string("owner::user").map_or(uid.to_string(), |u| u.to_string());
        let mut group = None;
        let who: gtk::Widget = if can && f.is_native() {
            let mut v = my_groups();
            if !v.iter().any(|x| x.0 == gid) {
                v.insert(0, (gid, group_name(gid)));
            }
            let names: Vec<&str> = v.iter().map(|x| x.1.as_str()).collect();
            let d = gtk::DropDown::from_strings(&names);
            d.set_selected(v.iter().position(|x| x.0 == gid).unwrap_or(0) as u32);
            d.set_hexpand(true);
            group = Some((d.clone(), v.iter().map(|x| x.0).collect()));
            d.upcast()
        } else {
            gtk::Label::builder().label(i.attribute_string("owner::group").map_or(gid.to_string(), |u| u.to_string())).xalign(0.0).hexpand(true).build().upcast()
        };
        let cells: [(&str, gtk::Widget); 3] = [(tr("Tulajdonos"), gtk::Label::builder().label(&user).xalign(0.0).hexpand(true).build().upcast()), (tr("Csoport"), who), (tr("Mindenki más"), gtk::Label::new(None).upcast())];
        let mut boxes = vec![];
        for (r, (name, w)) in cells.iter().enumerate() {
            g.attach(&gtk::Label::builder().label(*name).xalign(0.0).css_classes(["dim"]).build(), 0, r as i32 + 1, 1, 1);
            g.attach(w, 1, r as i32 + 1, 1, 1);
            for c in 0..3 {
                let b = gtk::CheckButton::builder().halign(gtk::Align::Center).active(old >> (8 - (r * 3 + c)) & 1 == 1).sensitive(can).build();
                g.attach(&b, c as i32 + 2, r as i32 + 1, 1, 1);
                boxes.push(b);
            }
        }
        page.append(&g);
        let sum = gtk::Label::builder().xalign(0.0).css_classes(["mono", "dim"]).build();
        page.append(&sum);
        let inside = gtk::CheckButton::builder().label(tr("A mappa teljes tartalmára is")).visible(dir && can).build();
        page.append(&inside);
        if !can {
            page.append(&dialogs::text(tr("Csak a tulajdonos vagy a rendszergazda módosíthatja a jogokat.")));
        }
        let run = gtk::CheckButton::builder().label(tr("Futtatható programként")).sensitive(can).active(old & 0o100 != 0).build();
        let me = Rc::new(Self { run, page, boxes, group, inside, old, gid });
        let show = clone!(#[weak] me, #[weak] sum, move || sum.set_text(&format!("{}  {:03o}", mode(me.mode()), me.mode())));
        show();
        for b in &me.boxes {
            let show = show.clone();
            b.connect_toggled(move |_| show());
        }
        let quiet: Rc<Cell<bool>> = Rc::default();
        me.run.connect_toggled(clone!(#[weak] me, #[strong] quiet, move |b| if !quiet.replace(true) {
            // Aki olvashatja, az futtathassa is.
            for c in me.boxes.chunks(3) {
                c[2].set_active(b.is_active() && c[0].is_active());
            }
            quiet.set(false);
        }));
        me.boxes[2].connect_toggled(clone!(#[weak] me, move |b| if !quiet.replace(true) {
            me.run.set_active(b.is_active());
            quiet.set(false);
        }));
        me
    }
}

impl Ui {
    /// A kijelölt elemek, kijelölés nélkül a megnyitott mappa tulajdonságai.
    pub fn properties(self: &Rc<Self>) {
        let sel = self.pane().selected();
        let here = sel.is_empty();
        let files: Vec<gio::File> = if here { vec![self.pane().dir.borrow().clone()] } else { sel.iter().map(file_of).collect() };
        let ui = self.clone();
        glib::spawn_future_local(async move {
            if files.len() > 1 {
                ui.props_many(files);
                return;
            }
            let f = files[0].clone();
            let own = f.query_info_future(ATTRS, NOFOLLOW, glib::Priority::DEFAULT).await;
            // Hivatkozásnál a célja érdekes, kivéve ha az már nincs meg.
            let real = f.query_info_future(ATTRS, gio::FileQueryInfoFlags::NONE, glib::Priority::DEFAULT).await;
            match (own, real) {
                (Ok(o), r) => ui.props_one(f, r.unwrap_or_else(|_| o.clone()), o, here),
                (Err(e), _) => ui.error(tr("Tulajdonságok"), e.message()),
            }
        });
    }

    /// Elindítja a számolást, és a sorba írja, ahogy halad. Az ablak bezárása leállítja.
    fn props_count(files: Vec<gio::File>, l: &gtk::Label, inner: &gtk::Label, win: &gtk::Window) {
        let c = gio::Cancellable::new();
        win.connect_destroy(clone!(#[strong] c, move |_| c.cancel()));
        let (tx, rx) = async_channel::bounded(4);
        std::thread::spawn(move || count(files, c, tx));
        glib::spawn_future_local(clone!(#[weak] l, #[weak] inner, async move {
            while let Ok(n) = rx.recv().await {
                l.set_text(&if n.done { exact(n.bytes) } else { format!("{}…", size(n.bytes)) });
                let mut t = format!("{}, {}", trn("{0} fájl", n.files), trn("{0} mappa", n.dirs));
                if n.closed > 0 {
                    t = format!("{t}\n{}", trn("{0} mappa nem olvasható", n.closed));
                }
                inner.set_text(&t);
            }
        }));
    }

    fn props_many(self: &Rc<Self>, files: Vec<gio::File>) {
        let r = Rows::new();
        r.text(tr("Hely"), &self.pane().dir.borrow().parse_name());
        let s = r.text(tr("Méret"), "…");
        let c = r.text(tr("Tartalom"), "…");
        let d = Dialog::new(&self.win, &trn("{0} elem", files.len() as u64)).add(&r.grid).button(tr("Bezárás"), "suggested-action", || {});
        Self::props_count(files, &s, &c, &d.win);
        d.show();
    }

    fn props_one(self: &Rc<Self>, f: gio::File, i: gio::FileInfo, own: gio::FileInfo, here: bool) {
        let trash = is_trash(&f);
        let dir = is_dir(&i);
        let r = Rows::new();
        let head = gtk::Box::new(gtk::Orientation::Horizontal, 14);
        let icon = gtk::Image::builder().pixel_size(48).build();
        crate::pane::set_icon(&icon, &i);
        head.append(&icon);
        let old = own.display_name().to_string();
        let name = gtk::Entry::builder().text(if here { label(&f) } else { old.clone() }).hexpand(true).valign(gtk::Align::Center).activates_default(true).build();
        // A megnyitott mappát nem nevezzük át saját magunk alatt.
        name.set_sensitive(!here && !trash && own.boolean("access::can-rename"));
        head.append(&name);

        let ct = ctype(&i);
        r.text(tr("Típus"), &if dir || ct.is_empty() { kind(&i) } else { format!("{} ({ct})", kind(&i)) });
        if own.is_symlink() {
            r.text(tr("Hivatkozás ide"), &own.symlink_target().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default());
        }
        let place = if trash {
            own.attribute_byte_string("trash::orig-path").map(|p| std::path::PathBuf::from(p.as_str()).parent().map(|p| p.display().to_string()).unwrap_or_default())
        } else {
            f.parent().map(|p| p.parse_name().to_string())
        };
        if let Some(p) = place {
            r.text(if trash { tr("Eredeti hely") } else { tr("Hely") }, &p);
        }
        let mut waiting = None;
        if dir {
            waiting = Some((r.text(tr("Méret"), "…"), r.text(tr("Tartalom"), "…")));
        } else {
            r.text(tr("Méret"), &exact(bytes(&i)));
        }
        for (t, a) in [(tr("Módosítva"), "time::modified"), (tr("Megnyitva"), "time::access"), (tr("Létrehozva"), "time::created")] {
            if i.has_attribute(a) && i.attribute_uint64(a) > 0 {
                r.text(t, &date(i.attribute_uint64(a) as i64));
            }
        }
        if let Some(d) = own.attribute_string("trash::deletion-date") {
            r.text(tr("Törölve"), &d.replace('T', " "));
        }
        if dir && !trash {
            let l = r.text(tr("Szabad hely"), "…");
            let f = f.clone();
            glib::spawn_future_local(clone!(#[weak] l, async move {
                let t = match f.query_filesystem_info_future("filesystem::free,filesystem::size", glib::Priority::LOW).await {
                    Ok(i) if i.has_attribute("filesystem::free") => format!("{} / {}", size(i.attribute_uint64("filesystem::free")), size(i.attribute_uint64("filesystem::size"))),
                    _ => "–".into(),
                };
                l.set_text(&t);
            }));
        }
        // Az ilyen típusú fájlok alapértelmezett programja.
        let mut apps: Vec<gio::AppInfo> = vec![];
        let open = gtk::DropDown::from_strings(&[]);
        if !dir && !trash && !ct.is_empty() {
            apps = gio::AppInfo::all_for_type(&ct);
            if let Some(d) = gio::AppInfo::default_for_type(&ct, false) {
                apps.retain(|a| !a.equal(&d));
                apps.insert(0, d);
            }
            if !apps.is_empty() {
                let names: Vec<String> = apps.iter().map(|a| a.display_name().to_string()).collect();
                open.set_model(Some(&gtk::StringList::new(&names.iter().map(|s| s.as_str()).collect::<Vec<_>>())));
                open.set_selected(0);
                open.set_tooltip_text(Some(tr("Az összes ilyen típusú fájlt ez a program nyitja meg.")));
                r.widget(tr("Megnyitás ezzel"), &open);
            }
        }

        let general = gtk::Box::new(gtk::Orientation::Vertical, 14);
        general.append(&head);
        general.append(&r.grid);
        let err = dialogs::text("");
        err.add_css_class("error");
        err.set_visible(false);
        let mut d = Dialog::new(&self.win, tr("Tulajdonságok"));
        let mut rights = None;
        if !trash && i.has_attribute("unix::mode") {
            let p = Rights::new(&f, &i);
            if is_program(&i) {
                r.widget(tr("Futtatás"), &p.run);
            }
            let st = gtk::Stack::builder().vhomogeneous(true).build();
            st.add_titled(&general, None, tr("Általános"));
            st.add_titled(&p.page, None, tr("Jogok"));
            d = d.add(&gtk::StackSwitcher::builder().stack(&st).halign(gtk::Align::Start).build()).add(&st);
            rights = Some(p);
        } else {
            d = d.add(&general);
        }
        d = d.add(&err);
        if let Some((l, c)) = &waiting {
            Self::props_count(vec![f.clone()], l, c, &d.win);
        }
        if trash || (!name.is_sensitive() && rights.as_ref().is_none_or(|r| !r.boxes[0].is_sensitive()) && apps.is_empty()) {
            d.button(tr("Bezárás"), "suggested-action", || {}).show();
            return;
        }
        d = d.button(tr("Mégse"), "", || {});
        let win = d.win.clone();
        let pane = self.pane().clone();
        let btn: Rc<RefCell<Option<gtk::Button>>> = Rc::default();
        let (d, b) = d.raw(tr("Mentés"), "suggested-action", clone!(#[weak] win, #[strong] err, #[strong] name, #[strong] open, #[strong] btn, #[strong(rename_to = ui)] self, move || {
            let new = name.text().to_string();
            let rename = name.is_sensitive() && new != old;
            if let Some(e) = crate::ui::bad_name(&new).filter(|_| rename) {
                err.set_text(e);
                err.set_visible(true);
                return;
            }
            let (f, rights, pane, ui, ct, err, win) = (f.clone(), rights.clone(), pane.clone(), ui.clone(), ct.clone(), err.clone(), win.clone());
            let app = apps.get(open.selected() as usize).filter(|_| open.selected() > 0).cloned();
            let b = btn.borrow().clone();
            glib::spawn_future_local(async move {
                if let Some(b) = &b {
                    b.set_sensitive(false);
                }
                let mut left = 0;
                let res: Result<(), glib::Error> = async {
                    if let Some(r) = &rights {
                        let (gid, m, inside) = (r.new_group(), r.mode(), r.inside.is_active());
                        if gid.is_some() || m != r.old || inside {
                            let (f, keep) = (f.clone(), r.old);
                            // Hálózaton ez is várakoztathat, ezért külön szálon fut.
                            left = gio::spawn_blocking(move || -> Result<u64, glib::Error> {
                                let none = None::<&gio::Cancellable>;
                                if let Some(g) = gid {
                                    f.set_attribute_uint32("unix::gid", g, gio::FileQueryInfoFlags::NONE, none)?;
                                }
                                let set = |m: u32| f.set_attribute_uint32("unix::mode", m, gio::FileQueryInfoFlags::NONE, none);
                                let mut bad = 0;
                                if inside {
                                    set(m | 0o700)?;
                                    bad = set_inside(&f, m, &gio::Cancellable::new());
                                    set(m)?;
                                } else if m != keep || gid.is_some() {
                                    set(m)?;
                                }
                                Ok(bad)
                            }).await.unwrap_or(Ok(0))?;
                        }
                    }
                    if let Some(a) = &app {
                        a.set_as_default_for_type(&ct)?;
                    }
                    if rename {
                        f.set_display_name_future(&new, glib::Priority::DEFAULT).await?;
                        pane.select_later(&new);
                    }
                    Ok(())
                }.await;
                if let Some(b) = &b {
                    b.set_sensitive(true);
                }
                pane.reload();
                match res {
                    Ok(()) => {
                        win.close();
                        if left > 0 {
                            ui.error(tr("Tulajdonságok"), &trf("{0} elem jogait nem sikerült módosítani.", &[&left]));
                        }
                    }
                    Err(e) => {
                        err.set_text(if e.matches(gio::IOErrorEnum::Exists) { tr("Ilyen nevű elem már van ebben a mappában.") } else { e.message() });
                        err.set_visible(true);
                    }
                }
            });
        }));
        btn.replace(Some(b));
        // A gomb és a saját eseménye egymást tartaná életben az ablak bezárása után is.
        d.win.connect_destroy(move |_| {
            btn.take();
        });
        d.show();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn jogok_a_mappaban() {
        assert_eq!(inner_mode(0o755, 0o600, false), 0o644);
        assert_eq!(inner_mode(0o755, 0o700, false), 0o744);
        assert_eq!(inner_mode(0o750, 0o2700, true), 0o2750);
        assert_eq!(inner_mode(0o600, 0o755, false), 0o600);
    }
    #[test]
    fn szamok() {
        assert_eq!(grouped(1234567), "1\u{202f}234\u{202f}567");
        assert_eq!(grouped(12), "12");
    }
    #[test]
    fn szamolas_es_jogok_a_lemezen() {
        use std::os::unix::fs::PermissionsExt;
        let d = std::env::temp_dir().join(format!("carin-tul-{}", std::process::id()));
        std::fs::create_dir_all(d.join("a/b")).unwrap();
        std::fs::write(d.join("x"), [0; 10]).unwrap();
        std::fs::write(d.join("a/b/y"), [0; 5]).unwrap();
        std::os::unix::fs::symlink("/", d.join("a/hiv")).unwrap();
        let f = gio::File::for_path(&d);
        let (tx, rx) = async_channel::unbounded();
        count(vec![f.clone()], gio::Cancellable::new(), tx);
        let n = std::iter::from_fn(|| rx.try_recv().ok()).last().unwrap();
        assert!(n.done);
        assert_eq!((n.files, n.dirs), (3, 2));
        let (tx, rx) = async_channel::unbounded();
        count(vec![f.child("x"), f.child("a")], gio::Cancellable::new(), tx);
        let n = std::iter::from_fn(|| rx.try_recv().ok()).last().unwrap();
        assert_eq!((n.files, n.dirs), (3, 2));
        assert_eq!(set_inside(&f, 0o750, &gio::Cancellable::new()), 0);
        let m = |p: &str| std::fs::metadata(d.join(p)).unwrap().permissions().mode() & 0o777;
        assert_eq!((m("a/b"), m("a/b/y")), (0o750, 0o640));
        std::fs::remove_dir_all(&d).unwrap();
    }
}
