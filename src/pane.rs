//! Egy fájlpanel: útvonal, három nézet, állapotsor.
use crate::i18n::{tr, trf, trn};
use crate::slow::{self, Watch};
use crate::thumbs::Flag;
use crate::ui::Ui;
use crate::util::*;
use gtk::{gdk, gio, glib, glib::clone, prelude::*};
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::atomic::Ordering;

/// Csak ami kell: a „standard::*” sok fájlnál jóval több memóriát foglalna.
const ATTRS: &str = "standard::name,standard::display-name,standard::type,standard::size,standard::is-hidden,standard::is-symlink,standard::icon,standard::content-type,standard::target-uri,time::modified,unix::mode";
const ATTRS_NET: &str = "standard::name,standard::display-name,standard::type,standard::size,standard::is-hidden,standard::is-symlink,standard::icon,standard::content-type,standard::fast-content-type,standard::target-uri,time::modified,unix::mode,trash::orig-path";

pub struct Pane {
    pub idx: usize,
    pub root: gtk::Box,
    pub ui: OnceCell<Weak<Ui>>,
    pub dir: RefCell<gio::File>,
    pub view: Cell<u8>,
    pub sel: gtk::MultiSelection,
    pub filter_text: Rc<RefCell<String>>,
    pub show_hidden: Rc<Cell<bool>>,
    filter: gtk::CustomFilter,
    keys: Rc<RefCell<HashMap<String, glib::FilenameCollationKey>>>,
    store: gio::ListStore,
    loading: Cell<bool>,
    broken: Cell<bool>,
    round: Cell<u64>,
    dirty: Cell<bool>,
    pub col: gtk::ColumnView,
    pub grid: gtk::GridView,
    pub stack: gtk::Stack,
    /// Mennyi hely van a panelen: 0 = szűk, 1 = közepes, 2 = széles.
    room: Cell<u8>,
    bin: gtk::Box,
    head: gtk::Stack,
    crumbs: gtk::Box,
    entry: gtk::Entry,
    views: Vec<gtk::ToggleButton>,
    msg: gtk::Label,
    stat: gtk::Label,
    free: gtk::Label,
    hist: RefCell<Vec<gio::File>>,
    ahead: RefCell<Vec<gio::File>>,
    want: RefCell<Option<String>>,
    pending: RefCell<HashMap<gtk::ListItem, Flag>>,
    quiet: Cell<bool>,
    watch: RefCell<Option<Watch>>,
    waiting: Cell<bool>,
    /// Begépelt névkezdet és az utolsó betű ideje.
    typed: RefCell<(String, Option<std::time::Instant>)>,
    /// Az utolsó nem üres kijelölés első sora.
    last: Cell<u32>,
    last_size: Cell<u32>,
    /// Törlés után a kijelölés a helyére lépő fájlra ugrik.
    pub refill: Cell<bool>,
}

/// Egy lap állapota: hol jár, honnan jött, mi van kijelölve.
#[derive(Clone)]
pub struct State {
    pub dir: gio::File,
    pub view: u8,
    hist: Vec<gio::File>,
    ahead: Vec<gio::File>,
    sel: Option<String>,
}

impl State {
    pub fn at(dir: gio::File) -> Self {
        Self { dir, view: 0, hist: vec![], ahead: vec![], sel: None }
    }

    pub fn with_view(self, view: u8) -> Self {
        Self { view, ..self }
    }
}

fn info(o: &glib::Object) -> &gio::FileInfo {
    o.downcast_ref().expect("FileInfo")
}

/// Mappa vagy megosztás tényleges helye.
pub fn target(i: &gio::FileInfo) -> gio::File {
    let f = file_of(i);
    match i.attribute_string("standard::target-uri").filter(|_| !is_trash(&f)) {
        Some(u) => gio::File::for_uri(&u),
        None => f,
    }
}

/// Mentett szám és oszlophely között vált, mindkét irányban.
fn swap(n: i32) -> i32 {
    [0, 1, 3, 2][n as usize]
}

/// Egy kijelölt sor vagy csempe, amely teljes egészében látszik.
fn visible_choice(w: &gtk::Widget, list: &gtk::Widget) -> Option<gtk::Widget> {
    let mut next = w.first_child();
    while let Some(c) = next {
        next = c.next_sibling();
        if !c.is_mapped() {
            continue;
        }
        if matches!(c.css_name().as_str(), "row" | "child") {
            if c.state_flags().contains(gtk::StateFlags::SELECTED) {
                let fits = c.parent().zip(c.compute_bounds(list)).is_some_and(|(p, r)| {
                    // Az oszlopos nézet tetejét a fejléc foglalja, ezért a sorokat tartó rész széleihez mérünk.
                    p.compute_bounds(list).is_some_and(|v| r.y() >= v.y() - 0.5 && r.y() + r.height() <= v.y() + v.height() + 0.5)
                });
                if fits {
                    return Some(c);
                }
            }
        } else if let Some(x) = visible_choice(&c, list) {
            return Some(x);
        }
    }
    None
}

fn sorter(f: impl Fn(&gio::FileInfo, &gio::FileInfo) -> std::cmp::Ordering + 'static) -> gtk::CustomSorter {
    gtk::CustomSorter::new(move |a, b| f(info(a), info(b)).into())
}

impl Pane {
    pub fn new(idx: usize) -> Rc<Self> {
        let store = gio::ListStore::new::<gio::FileInfo>();
        let filter_text: Rc<RefCell<String>> = Rc::default();
        let show_hidden: Rc<Cell<bool>> = Rc::default();
        let (ft, sh) = (filter_text.clone(), show_hidden.clone());
        let filter = gtk::CustomFilter::new(move |o| {
            let i = info(o);
            let t = ft.borrow();
            (sh.get() || !i.boolean("standard::is-hidden")) && (t.is_empty() || i.display_name().to_lowercase().contains(t.as_str()))
        });
        let filtered = gtk::FilterListModel::new(Some(store.clone()), Some(filter.clone()));

        let keys: Rc<RefCell<HashMap<String, glib::FilenameCollationKey>>> = Rc::default();
        let k = keys.clone();
        let by_name = sorter(move |a, b| {
            let (a, b) = (a.display_name(), b.display_name());
            let mut k = k.borrow_mut();
            for n in [&a, &b] {
                if !k.contains_key(n.as_str()) {
                    k.insert(n.to_string(), glib::FilenameCollationKey::from(n.to_lowercase()));
                }
            }
            k[a.as_str()].cmp(&k[b.as_str()]).then_with(|| a.cmp(&b))
        });
        let by_size = sorter(|a, b| {
            // A mappák méretét nem írjuk ki, így sorrendet sem adhat.
            let n = |i| if is_dir(i) { 0 } else { bytes(i) };
            n(a).cmp(&n(b))
        });
        let by_kind = sorter(|a, b| kind(a).to_lowercase().cmp(&kind(b).to_lowercase()));
        let by_date = sorter(|a, b| modified(a).cmp(&modified(b)));

        let col = gtk::ColumnView::builder().enable_rubberband(true).build();
        let order = gtk::MultiSorter::new();
        order.append(sorter(|a, b| is_dir(b).cmp(&is_dir(a))));
        order.append(col.sorter().expect("a ColumnView mindig ad rendezőt"));
        // Azonos méretnél vagy dátumnál a név dönt.
        order.append(by_name.clone());
        let sorted = gtk::SortListModel::builder().model(&filtered).sorter(&order).build();
        let sel = gtk::MultiSelection::new(Some(sorted));
        col.set_model(Some(&sel));
        let grid = gtk::GridView::builder().model(&sel).enable_rubberband(true).max_columns(40).build();

        let crumbs = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        let scroll = gtk::ScrolledWindow::builder().child(&crumbs).hexpand(true).hscrollbar_policy(gtk::PolicyType::External).vscrollbar_policy(gtk::PolicyType::Never).tooltip_text(tr("Kattints az üres részre a cím beírásához (Ctrl+L), például smb://192.168.1.10/megosztás")).build();
        scroll.set_cursor_from_name(Some("text"));
        crumbs.set_cursor_from_name(Some("default"));
        crumbs.set_halign(gtk::Align::Start);
        // Hosszú útvonalnál mindig a vége látsszon.
        scroll.hadjustment().connect_changed(|a| a.set_value(a.upper()));
        let entry = gtk::Entry::builder().hexpand(true).build();
        let head = gtk::Stack::builder().hhomogeneous(false).build();
        head.add_named(&scroll, Some("crumbs"));
        head.add_named(&entry, Some("entry"));
        let headbox = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        headbox.add_css_class("panehead");
        headbox.append(&head);
        let mut views: Vec<gtk::ToggleButton> = vec![];
        for (icon, tip) in [
            ("fk-kicsi-symbolic", tr("Kicsi: részletes lista (Ctrl+1)")),
            ("fk-kozepes-symbolic", tr("Közepes: ikonok (Ctrl+2)")),
            ("fk-nagy-symbolic", tr("Nagy: bélyegképek (Ctrl+3)")),
        ] {
            let b = gtk::ToggleButton::builder().icon_name(icon).tooltip_text(tip).css_classes(["flat"]).focusable(false).build();
            if let Some(f) = views.first() {
                b.set_group(Some(f));
            }
            headbox.append(&b);
            views.push(b);
        }

        let listscroll = gtk::ScrolledWindow::builder().child(&col).vexpand(true).build();
        let sortbar = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        sortbar.add_css_class("sortbar");
        let gridbox = gtk::Box::new(gtk::Orientation::Vertical, 0);
        gridbox.append(&sortbar);
        gridbox.append(&gtk::ScrolledWindow::builder().child(&grid).vexpand(true).hscrollbar_policy(gtk::PolicyType::Never).build());
        let msg = gtk::Label::builder().wrap(true).justify(gtk::Justification::Center).margin_start(24).margin_end(24).css_classes(["dim"]).build();
        let stack = gtk::Stack::new();
        stack.add_named(&listscroll, Some("list"));
        stack.add_named(&gridbox, Some("grid"));
        stack.add_named(&msg, Some("msg"));

        let stat = gtk::Label::builder().xalign(0.0).hexpand(true).ellipsize(gtk::pango::EllipsizeMode::End).build();
        let free = gtk::Label::builder().css_classes(["dim"]).build();
        let foot = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        foot.add_css_class("foot");
        foot.append(&stat);
        foot.append(&free);

        let root = gtk::Box::builder().orientation(gtk::Orientation::Vertical).hexpand(true).css_classes(["pane"]).focusable(true).overflow(gtk::Overflow::Hidden).build();
        root.append(&headbox);
        let bin = gtk::Box::builder().spacing(6).css_classes(["sortbar"]).visible(false).build();
        bin.append(&gtk::Label::builder().label(tr("Törölt fájlok")).xalign(0.0).hexpand(true).margin_start(8).ellipsize(gtk::pango::EllipsizeMode::End).css_classes(["dim"]).build());
        root.append(&bin);
        root.append(&stack);
        root.append(&foot);

        let me = Rc::new(Self {
            room: Cell::new(1), idx, root, ui: OnceCell::new(), dir: RefCell::new(home()), view: Cell::new(9), sel, filter_text, show_hidden, filter, keys, store, loading: Cell::new(false), broken: Cell::new(false), round: Cell::new(0), dirty: Cell::new(false), col, grid, stack, bin, head, crumbs, entry,
            views, msg, stat, free, hist: RefCell::default(), ahead: RefCell::default(), want: RefCell::default(), pending: RefCell::default(), quiet: Cell::new(false), watch: RefCell::default(), waiting: Cell::new(false), typed: RefCell::default(), last: Cell::new(0), last_size: Cell::new(0), refill: Cell::new(false),
        });
        me.columns([by_name, by_size, by_kind, by_date], &sortbar);
        me.wire();
        me
    }

    pub fn ui(&self) -> Rc<Ui> {
        self.ui.get().and_then(|w| w.upgrade()).expect("a felület él, amíg a panel él")
    }

    fn columns(self: &Rc<Self>, [name, size_, kind_, date_]: [gtk::CustomSorter; 4], bar: &gtk::Box) {
        let f = gtk::SignalListItemFactory::new();
        f.connect_setup(clone!(#[weak(rename_to = me)] self, move |_, o| {
            let li = o.downcast_ref::<gtk::ListItem>().unwrap();
            let b = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            b.append(&gtk::Image::builder().pixel_size(16).css_classes(["fileicon"]).build());
            b.append(&gtk::Label::builder().xalign(0.0).hexpand(true).ellipsize(gtk::pango::EllipsizeMode::Middle).build());
            li.set_child(Some(&b));
            me.menu_on(&b, li);
        }));
        f.connect_bind(|_, o| {
            let li = o.downcast_ref::<gtk::ListItem>().unwrap();
            let i = li.item().and_downcast::<gio::FileInfo>().unwrap();
            let b = li.child().unwrap();
            let img = b.first_child().and_downcast::<gtk::Image>().unwrap();
            set_icon(&img, &i);
            let l = b.last_child().and_downcast::<gtk::Label>().unwrap();
            l.set_text(&i.display_name());
            l.set_tooltip_text(Some(&i.display_name()));
        });
        let c = gtk::ColumnViewColumn::builder().title(tr("Név")).factory(&f).expand(true).resizable(true).sorter(&name).build();
        self.col.append_column(&c);
        self.sort_button(bar, tr("Név"), &c);
        type Text = fn(&gio::FileInfo) -> String;
        let texts: [(&str, i32, Text, gtk::CustomSorter); 3] = [
            (tr("Méret"), 78, |i| if is_dir(i) { "–".into() } else { size(bytes(i)) }, size_),
            (tr("Típus"), 58, kind, kind_),
            (tr("Módosítva"), 136, |i| date(modified(i)), date_),
        ];
        for (n, (title, w, text, s)) in texts.into_iter().enumerate() {
            let is_kind = n == 1;
            let f = gtk::SignalListItemFactory::new();
            f.connect_setup(clone!(#[weak(rename_to = me)] self, move |_, o| {
                let li = o.downcast_ref::<gtk::ListItem>().unwrap();
                let l = gtk::Label::builder().xalign(1.0).css_classes(["mono", "dim"]).build();
                if is_kind {
                    l.set_xalign(0.0);
                    l.set_ellipsize(gtk::pango::EllipsizeMode::End);
                    l.set_css_classes(&["small", "dim"]);
                }
                li.set_child(Some(&l));
                me.menu_on(&l, li);
            }));
            f.connect_bind(clone!(#[weak(rename_to = me)] self, move |_, o| {
                let li = o.downcast_ref::<gtk::ListItem>().unwrap();
                let i = li.item().and_downcast::<gio::FileInfo>().unwrap();
                let l = li.child().and_downcast::<gtk::Label>().unwrap();
                let t = text(&i);
                let short = match (n, me.room.get()) {
                    (1, 0 | 1) => short_kind(&i),
                    (2, 0) => t.split(' ').next().unwrap_or("").into(),
                    _ => t.clone(),
                };
                l.set_tooltip_text(Some(&t).filter(|t| is_kind || **t != short).map(|t| t.as_str()));
                l.set_text(&short);
            }));
            let c = gtk::ColumnViewColumn::builder().title(title).factory(&f).fixed_width(w).resizable(true).sorter(&s).build();
            self.col.append_column(&c);
            self.sort_button(bar, title, &c);
        }
        self.col.sort_by_column(Some(&c), gtk::SortType::Ascending);
        if let Some(a) = self.col.hadjustment() {
            a.connect_page_size_notify(clone!(#[weak(rename_to = me)] self, move |a| {
                let room = (a.page_size() >= 460.0) as u8 + (a.page_size() >= 560.0) as u8;
                if a.page_size() > 1.0 && room != me.room.replace(room) {
                    // Méretezés közben nem szabad átrendezni, ezért a következő körben tesszük.
                    glib::idle_add_local_once(move || me.fit_columns());
                }
            }));
        }
    }

    /// Széles panelen a típus teljes neve látszik, keskenyebben csak a kiterjesztés.
    /// Szűk panelen a dátumból az óra is a buboréksúgóba kerül, hogy a fájlnévnek jusson hely.
    fn fit_columns(&self) {
        let room = self.room.get();
        for (n, w) in [(2, if room == 2 { 150 } else { 58 }), (3, if room == 0 { 92 } else { 136 })] {
            let Some(c) = self.col.columns().item(n).and_downcast::<gtk::ColumnViewColumn>() else { continue };
            c.set_fixed_width(w);
            let f = c.factory();
            c.set_factory(None::<&gtk::ListItemFactory>);
            c.set_factory(f.as_ref());
        }
    }

    fn sort_button(&self, bar: &gtk::Box, title: &str, c: &gtk::ColumnViewColumn) {
        let b = gtk::Button::builder().label(title).focusable(false).css_classes(["flat"]).build();
        b.connect_clicked(clone!(#[weak(rename_to = col)] self.col, #[weak] c, move |_| {
            // Ugyanarra kattintva megfordul, másikra váltva növekvővel kezd.
            let s = col.sorter().and_downcast::<gtk::ColumnViewSorter>();
            let up = s.is_some_and(|s| s.primary_sort_column().as_ref() == Some(&c) && s.primary_sort_order() == gtk::SortType::Ascending);
            col.sort_by_column(Some(&c), if up { gtk::SortType::Descending } else { gtk::SortType::Ascending });
        }));
        bar.append(&b);
    }

    fn tiles(self: &Rc<Self>, big: bool) -> gtk::SignalListItemFactory {
        let (px, w) = if big { (112, 136) } else { (48, 112) };
        let f = gtk::SignalListItemFactory::new();
        f.connect_setup(clone!(#[weak(rename_to = me)] self, move |_, o| {
            let li = o.downcast_ref::<gtk::ListItem>().unwrap();
            let b = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(5).width_request(w).valign(gtk::Align::Start).build();
            b.append(&gtk::Image::builder().pixel_size(px).css_classes(["fileicon"]).build());
            b.append(&gtk::Label::builder().wrap(true).wrap_mode(gtk::pango::WrapMode::WordChar).lines(2).ellipsize(gtk::pango::EllipsizeMode::Middle).justify(gtk::Justification::Center).max_width_chars(if big { 22 } else { 16 }).width_chars(1).attributes(&plain()).build());
            if big {
                b.append(&gtk::Label::builder().css_classes(["dim", "small"]).build());
            }
            li.set_child(Some(&b));
            me.menu_on(&b, li);
        }));
        f.connect_bind(clone!(#[weak(rename_to = me)] self, move |_, o| {
            let li = o.downcast_ref::<gtk::ListItem>().unwrap();
            let i = li.item().and_downcast::<gio::FileInfo>().unwrap();
            let b = li.child().unwrap();
            let img = b.first_child().and_downcast::<gtk::Image>().unwrap();
            let name = img.next_sibling().and_downcast::<gtk::Label>().unwrap();
            name.set_text(&i.display_name());
            b.set_tooltip_text(Some(&i.display_name()));
            if big {
                b.last_child().and_downcast::<gtk::Label>().unwrap().set_text(&if is_dir(&i) { tr("Mappa").into() } else { size(bytes(&i)) });
            }
            set_icon(&img, &i);
            if let Some(p) = image_path(&i) {
                // A bélyegkép-gyár kétszeres mérettel dolgozik, hogy nagy felbontású kijelzőn is éles legyen.
                let flag = me.ui().thumbs.get(p, modified(&i) as u64, px * 2, clone!(#[weak] img, #[weak] li, #[strong] i, move |t| {
                    if let (Some(t), true) = (t, li.item().is_some_and(|x| x == i)) {
                        img.set_paintable(Some(&t.tex));
                    }
                }));
                me.pending.borrow_mut().insert(li.clone(), flag);
            }
        }));
        f.connect_unbind(clone!(#[weak(rename_to = me)] self, move |_, o| {
            let li = o.downcast_ref::<gtk::ListItem>().unwrap();
            let old = me.pending.borrow_mut().remove(li);
            if let Some(f) = old {
                f.store(true, Ordering::Relaxed);
            }
        }));
        f
    }

    fn menu_on(self: &Rc<Self>, w: &impl IsA<gtk::Widget>, li: &gtk::ListItem) {
        let g = gtk::GestureClick::builder().button(gdk::BUTTON_SECONDARY).build();
        g.connect_pressed(clone!(#[weak(rename_to = me)] self, #[weak] li, move |g, _, x, y| {
            g.set_state(gtk::EventSequenceState::Claimed);
            let p = li.position();
            if p != gtk::INVALID_LIST_POSITION && !me.sel.is_selected(p) {
                me.sel.select_item(p, true);
            }
            let w = g.widget().unwrap();
            if let Some(q) = w.compute_point(&me.root, &gtk::graphene::Point::new(x as f32, y as f32)) {
                me.ui().set_active(me.idx);
                me.ui().menu(&me, q.x() as i32, q.y() as i32, true);
            }
        }));
        w.add_controller(g);
        let m = gtk::GestureClick::builder().button(gdk::BUTTON_MIDDLE).build();
        m.connect_released(clone!(#[weak(rename_to = me)] self, #[weak] li, move |_, _, _, _| {
            if let Some(i) = li.item().and_downcast::<gio::FileInfo>().filter(is_dir) {
                me.ui().tab_open(&target(&i), false);
            }
        }));
        w.add_controller(m);
        self.drag_on(w, li);
    }

    /// A lista eltűnő soráról a GTK a következő elemre, akár a másik panelre tenné a kurzort.
    /// Ezért csere előtt maga a panel veszi át.
    /// A betöltés után a `regain` adja vissza a listának.
    fn hold_focus(&self) {
        let inside = gtk::prelude::GtkWindowExt::focus(&self.ui().win).is_some_and(|w| w.is_ancestor(&self.root) && !w.is::<gtk::Text>());
        if inside {
            self.root.grab_focus();
        }
    }

    /// Ha a billentyűzet a csere után magánál a panelnél maradt, visszakapja a kijelölt sor, de csak ha teljesen látszik.
    /// Különben a lista odaugrana, és egy folyton változó mappában ugrálna; ilyenkor a `steer` viszi tovább a nyilakat.
    fn regain(self: &Rc<Self>) {
        glib::idle_add_local_once(clone!(#[weak(rename_to = me)] self, move || {
            let mine = gtk::prelude::GtkWindowExt::focus(&me.ui().win).is_some_and(|w| w == *me.root.upcast_ref::<gtk::Widget>());
            if mine {
                let list: &gtk::Widget = if me.view.get() == 0 { me.col.upcast_ref() } else { me.grid.upcast_ref() };
                if let Some(row) = visible_choice(list, list) {
                    row.grab_focus();
                }
            }
        }));
    }

    /// Nyilak és Enter akkor is, ha a billentyűzet épp nem a lista egyik során van (például mert az a sor
    /// kigördült a képből, és közben frissült a mappa). Igaz, ha elintézte.
    pub fn steer(self: &Rc<Self>, key: gdk::Key, shift: bool) -> bool {
        use gdk::Key as K;
        let n = self.sel.n_items();
        let on_row = gtk::prelude::GtkWindowExt::focus(&self.ui().win).is_some_and(|w| {
            let list: &gtk::Widget = if self.view.get() == 0 { self.col.upcast_ref() } else { self.grid.upcast_ref() };
            w.is_mapped() && w.is_ancestor(list)
        });
        if n == 0 || on_row {
            return false;
        }
        let s = self.sel.selection();
        let cur = if s.is_empty() { None } else { Some(s.nth(0)) };
        // Ikonos nézetben a sor hossza változó: ott az első leütés csak odaviszi a kurzort.
        let by = |d: i64| cur.map_or(self.last.get().min(n - 1), |c| (c as i64 + if self.view.get() == 0 { d } else { 0 }).clamp(0, n as i64 - 1) as u32);
        // Kijelölés bővítésekor az első leütés csak visszaviszi a kurzort, hogy a kijelölés ne vesszen el.
        if shift && matches!(key, K::Down | K::Up | K::Page_Down | K::Page_Up | K::Home | K::End | K::KP_Down | K::KP_Up) {
            self.focus();
            return true;
        }
        let p = match key {
            K::Down | K::KP_Down => by(1),
            K::Up | K::KP_Up => by(-1),
            K::Page_Down | K::KP_Page_Down => by(15),
            K::Page_Up | K::KP_Page_Up => by(-15),
            K::Home | K::KP_Home => 0,
            K::End | K::KP_End => n - 1,
            K::Return | K::KP_Enter => {
                if let Some(c) = cur {
                    self.activate(c);
                }
                return cur.is_some();
            }
            _ => return false,
        };
        self.jump(p);
        true
    }

    /// A rendezés oszlopa (0 = név, 1 = méret, 2 = dátum, 3 = típus), és hogy csökkenő-e.
    /// A típus később került a méret és a dátum közé, a mentett számok nem változtak.
    pub fn sorting(&self) -> (i32, bool) {
        let Some(s) = self.col.sorter().and_downcast::<gtk::ColumnViewSorter>() else { return (0, false) };
        let c = s.primary_sort_column();
        let cols = self.col.columns();
        let n = (0..cols.n_items()).find(|n| c.is_some() && cols.item(*n).and_downcast::<gtk::ColumnViewColumn>() == c).unwrap_or(0);
        (swap(n as i32), s.primary_sort_order() == gtk::SortType::Descending)
    }

    pub fn set_sorting(&self, n: i32, down: bool) {
        if let Some(c) = self.col.columns().item(swap(n.clamp(0, 3)) as u32).and_downcast::<gtk::ColumnViewColumn>() {
            // Előbb törlünk, különben a korábbi oszlop nyila is ott maradna.
            self.col.sort_by_column(None, gtk::SortType::Ascending);
            self.col.sort_by_column(Some(&c), if down { gtk::SortType::Descending } else { gtk::SortType::Ascending });
        }
    }

    fn wire(self: &Rc<Self>) {
        if let Some(s) = self.col.sorter() {
            s.connect_changed(clone!(#[weak(rename_to = me)] self, move |_, _| me.ui().save()));
        }
        for (n, b) in self.views.iter().enumerate() {
            b.connect_toggled(clone!(#[weak(rename_to = me)] self, move |b| {
                if b.is_active() && me.view.get() != n as u8 && !me.quiet.get() {
                    me.ui().set_active(me.idx);
                    me.set_view(n as u8);
                    me.ui().save();
                }
            }));
        }
        self.col.connect_activate(clone!(#[weak(rename_to = me)] self, move |_, p| me.activate(p)));
        self.grid.connect_activate(clone!(#[weak(rename_to = me)] self, move |_, p| me.activate(p)));
        self.sel.connect_selection_changed(clone!(#[weak(rename_to = me)] self, move |_, _, _| {
            let s = me.sel.selection();
            if !s.is_empty() {
                me.last.set(s.nth(0));
            }
            me.status();
            me.ui().selection_changed(me.idx);
        }));
        self.sel.connect_items_changed(clone!(#[weak(rename_to = me)] self, move |_, _, _, _| me.settle()));
        let f = gtk::EventControllerFocus::new();
        f.connect_enter(clone!(#[weak(rename_to = me)] self, move |_| {
            me.ui().filtering.set(false);
            me.ui().set_active(me.idx);
        }));
        self.root.add_controller(f);
        let c = gtk::GestureClick::builder().button(0).propagation_phase(gtk::PropagationPhase::Capture).build();
        c.connect_pressed(clone!(#[weak(rename_to = me)] self, move |_, _, x, y| {
            me.ui().set_active(me.idx);
            let on_head = me.root.pick(x, y, gtk::PickFlags::DEFAULT).is_some_and(|w| w.is_ancestor(&me.head));
            if on_head {
                return;
            }
            // Az üres részre kattintva is ide kerüljön a billentyűzet, ne maradjon a másik panelen vagy egy beviteli mezőben.
            glib::idle_add_local_once(clone!(#[weak] me, move || {
                let f = gtk::prelude::GtkWindowExt::focus(&me.ui().win);
                let menu = f.as_ref().is_some_and(|w| w.ancestor(gtk::Popover::static_type()).is_some());
                if !menu && me.ui().win.is_active() && f.is_none_or(|w| !w.is_ancestor(&me.root) && w != *me.root.upcast_ref::<gtk::Widget>() || w.is::<gtk::Text>()) {
                    me.stop_edit();
                    me.root.grab_focus();
                    me.regain();
                }
            }));
        }));
        self.root.add_controller(c);
        let r = gtk::GestureClick::builder().button(gdk::BUTTON_SECONDARY).build();
        r.connect_pressed(clone!(#[weak(rename_to = me)] self, move |g, _, x, y| {
            let w = g.widget().unwrap();
            if let Some(q) = w.compute_point(&me.root, &gtk::graphene::Point::new(x as f32, y as f32)) {
                me.sel.unselect_all();
                me.ui().menu(&me, q.x() as i32, q.y() as i32, false);
            }
        }));
        self.stack.add_controller(r);
        let g = gtk::GestureClick::new();
        g.connect_released(clone!(#[weak(rename_to = me)] self, move |_, _, _, _| me.edit_path()));
        if let Some(w) = self.head.child_by_name("crumbs") {
            w.add_controller(g);
        }
        for (t, f) in [(tr("Visszaállítás"), Ui::restore as fn(&Rc<Ui>)), (tr("Kuka ürítése…"), Ui::empty_trash)] {
            let b = gtk::Button::builder().label(t).focusable(false).css_classes(["flat"]).build();
            b.connect_clicked(clone!(#[weak(rename_to = me)] self, move |_| {
                me.ui().set_active(me.idx);
                f(&me.ui());
            }));
            self.bin.append(&b);
        }
        // Máshová kattintva az útvonal beírása véget ér. Ablakváltáskor nem, hogy a címet máshonnan is lehessen másolni.
        let f = gtk::EventControllerFocus::new();
        f.connect_leave(clone!(#[weak(rename_to = me)] self, move |f| {
            let f = f.clone();
            glib::idle_add_local_once(clone!(#[weak] me, move || {
                if !f.contains_focus() && me.ui().win.is_active() {
                    me.stop_edit();
                }
            }));
        }));
        self.entry.add_controller(f);
        self.entry.connect_activate(clone!(#[weak(rename_to = me)] self, move |e| {
            let t = e.text();
            let t = t.trim();
            me.head.set_visible_child_name("crumbs");
            if !t.is_empty() {
                me.go_text(t);
            }
            me.focus();
        }));
    }

    pub fn set_view(self: &Rc<Self>, v: u8) {
        if self.view.replace(v) == v {
            return;
        }
        self.quiet.set(true);
        self.views[v as usize].set_active(true);
        self.quiet.set(false);
        let had = self.root.has_css_class("active");
        self.grid.set_factory(None::<&gtk::ListItemFactory>);
        if v > 0 {
            self.grid.set_factory(Some(&self.tiles(v == 2)));
        }
        self.settle();
        if had {
            self.focus();
        }
    }

    /// A betöltés állapotához igazítja, mit mutat a panel.
    fn settle(self: &Rc<Self>) {
        if self.broken.get() {
            return;
        }
        let n = self.sel.n_items();
        let page = if n > 0 || self.loading.get() {
            if self.view.get() == 0 { "list" } else { "grid" }
        } else {
            self.msg.set_text(if self.filter_text.borrow().is_empty() && is_trash(&self.dir.borrow()) { tr("A kuka üres.") } else if self.filter_text.borrow().is_empty() { tr("Ez a mappa üres.") } else { tr("Nincs a szűrésnek megfelelő fájl.") });
            "msg"
        };
        self.stack.set_visible_child_name(page);
        if !self.loading.get() {
            let want = self.want.borrow().clone();
            if let Some(w) = want {
                if let Some(p) = self.find(&w) {
                    self.want.replace(None);
                    self.jump(p);
                } else if n > 0 && w.is_empty() {
                    self.want.replace(None);
                    self.jump(0);
                }
            }
        }
        self.status();
        // Ha a kijelölt sorok tűntek el, az előnézet is változzon.
        self.ui().selection_changed(self.idx);
    }

    fn find(&self, name: &str) -> Option<u32> {
        (0..self.sel.n_items()).find(|p| self.sel.item(*p).and_downcast::<gio::FileInfo>().is_some_and(|i| i.name().to_string_lossy() == name))
    }

    /// Gépelésre a megfelelő nevű elemre ugrik. Ugyanaz a betű ismételve a következőre lép,
    /// gyors egymásutánban több betű a név elejét adja meg. Igaz, ha a billentyűt felhasználta.
    pub fn type_ahead(self: &Rc<Self>, c: char) -> bool {
        let n = self.sel.n_items();
        let mut t = self.typed.borrow_mut();
        if t.1.is_none_or(|w| w.elapsed().as_millis() > 900) {
            t.0.clear();
        }
        // Magában a szóköz a kijelölésé, csak név közben számít betűnek.
        if n == 0 || (t.0.is_empty() && c.is_whitespace()) {
            return false;
        }
        t.0.extend(c.to_lowercase());
        t.1 = Some(std::time::Instant::now());
        let one = t.0.chars().next().filter(|f| t.0.chars().all(|c| c == *f));
        let key = one.map_or_else(|| t.0.clone(), String::from);
        drop(t);
        let s = self.sel.selection();
        let cur = if s.is_empty() { None } else { Some(s.nth(0)) };
        // Egy betűnél a következő találat kell, több betűnél a mostani is jó lehet.
        let from = cur.map_or(0, |c| c + one.is_some() as u32);
        let hit = (0..n).map(|k| (from + k) % n).find(|p| self.sel.item(*p).and_downcast::<gio::FileInfo>().is_some_and(|i| starts_with(&i.display_name(), &key)));
        if let Some(p) = hit {
            self.jump(p);
        }
        true
    }

    fn jump(self: &Rc<Self>, p: u32) {
        let active = self.root.has_css_class("active");
        let Some(item) = self.sel.item(p) else { return };
        // Megvárjuk, míg a sorok elkészülnek, különben nincs mire ugrani.
        glib::idle_add_local_once(clone!(#[weak(rename_to = me)] self, move || {
            // Közben átrendeződhetett a lista, ezért magát a fájlt keressük, nem a sorszámát.
            let same = |q: u32| me.sel.item(q).is_some_and(|i| i == item);
            let Some(p) = (if same(p) { Some(p) } else { (0..me.sel.n_items()).find(|q| same(*q)) }) else { return };
            let typing = gtk::prelude::GtkWindowExt::focus(&me.ui().win).is_some_and(|w| w.is::<gtk::Text>());
            let fl = if active && !typing { gtk::ListScrollFlags::FOCUS | gtk::ListScrollFlags::SELECT } else { gtk::ListScrollFlags::SELECT };
            if me.view.get() == 0 { me.col.scroll_to(p, None, fl, None) } else { me.grid.scroll_to(p, fl, None) }
            if active && !typing {
                me.grab();
            }
        }));
    }

    pub fn select_later(&self, name: &str) {
        self.want.replace(Some(name.into()));
    }

    /// A várt elem mégsem jött létre.
    pub fn select_none_later(&self) {
        self.want.replace(None);
    }

    pub fn focus(self: &Rc<Self>) {
        let s = self.sel.selection();
        if self.sel.n_items() > 0 {
            let p = if s.is_empty() { self.last.get().min(self.sel.n_items() - 1) } else { s.nth(0) };
            if self.view.get() == 0 {
                self.col.scroll_to(p, None, gtk::ListScrollFlags::FOCUS, None)
            } else {
                self.grid.scroll_to(p, gtk::ListScrollFlags::FOCUS, None)
            }
            self.grab();
        } else {
            // Üres mappában is a panelé legyen a billentyűzet.
            self.root.grab_focus();
        }
    }

    fn grab(&self) {
        if self.view.get() == 0 { self.col.grab_focus() } else { self.grid.grab_focus() };
    }

    fn status(&self) {
        let s = self.selected();
        if s.len() > 1 {
            self.stat.add_css_class("marked");
            self.stat.set_text(&trf("{0} kijelölve, {1}", &[&s.len(), &size(s.iter().filter(|i| !is_dir(i)).map(bytes).sum())]));
        } else {
            self.stat.remove_css_class("marked");
            self.stat.set_text(&if self.loading.get() { tr("Betöltés…").into() } else { trn("{0} elem", self.sel.n_items() as u64) });
        }
    }

    pub fn selected(&self) -> Vec<gio::FileInfo> {
        let b = self.sel.selection();
        (0..b.size()).filter_map(|n| self.sel.item(b.nth(n as u32)).and_downcast()).collect()
    }

    pub fn uris(&self) -> Vec<String> {
        self.selected().iter().map(|i| file_of(i).uri().into()).collect()
    }

    fn activate(self: &Rc<Self>, p: u32) {
        if let Some(i) = self.sel.item(p).and_downcast::<gio::FileInfo>() {
            self.open(&i);
        }
    }

    pub fn open(self: &Rc<Self>, i: &gio::FileInfo) {
        if is_dir(i) {
            self.go(&target(i));
        } else {
            self.ui().open_file(i);
        }
    }

    /// Induló mappa, előzmény nélkül.
    pub fn start(self: &Rc<Self>, f: &gio::File) {
        self.load(f);
    }

    pub fn go(self: &Rc<Self>, f: &gio::File) {
        let old = self.dir.borrow().clone();
        if !old.equal(f) {
            self.hist.borrow_mut().push(old);
            self.ahead.borrow_mut().clear();
        }
        self.load(f);
    }

    /// A beírt cím vagy útvonal megnyitása.
    pub fn go_text(self: &Rc<Self>, t: &str) {
        let f = place_of(t, &self.dir.borrow());
        self.go(&f);
    }

    pub fn state(&self) -> State {
        State {
            dir: self.dir.borrow().clone(),
            view: self.view.get(),
            hist: self.hist.borrow().clone(),
            ahead: self.ahead.borrow().clone(),
            sel: self.selected().first().map(|i| i.name().to_string_lossy().into_owned()),
        }
    }

    pub fn restore(self: &Rc<Self>, s: State) {
        self.set_view(s.view);
        self.hist.replace(s.hist);
        self.ahead.replace(s.ahead);
        self.load(&s.dir);
        if let Some(n) = s.sel {
            self.select_later(&n);
        }
    }

    pub fn back(self: &Rc<Self>) {
        let p = self.hist.borrow_mut().pop();
        if let Some(p) = p {
            self.ahead.borrow_mut().push(self.dir.borrow().clone());
            self.load(&p);
        }
    }

    pub fn forward(self: &Rc<Self>) {
        let p = self.ahead.borrow_mut().pop();
        if let Some(p) = p {
            self.hist.borrow_mut().push(self.dir.borrow().clone());
            self.load(&p);
        }
    }

    /// Van-e hová lépni vissza, illetve előre?
    pub fn steps(&self) -> (bool, bool) {
        (!self.hist.borrow().is_empty(), !self.ahead.borrow().is_empty())
    }

    pub fn up(self: &Rc<Self>) {
        let p = self.dir.borrow().parent();
        if let Some(p) = p {
            self.go(&p);
        }
    }

    /// Beolvassa a mappát. Friss betöltésnél a sorok folyamatosan érkeznek, frissítésnél csak a különbség kerül a listába,
    /// így a kijelölés és a görgetés a helyén marad.
    fn read(self: &Rc<Self>, fresh: bool) {
        let round = self.round.get() + 1;
        self.round.set(round);
        self.dirty.set(false);
        self.loading.set(true);
        let dir = self.dir.borrow().clone();
        if fresh {
            slow::after(8, clone!(#[weak(rename_to = me)] self, move || {
                // Ha később mégis megjön a válasz, a lista magától megjelenik.
                if me.round.get() == round && me.loading.get() && me.store.n_items() == 0 && me.stack.visible_child_name().is_some_and(|n| n != "msg") {
                    me.say(tr("Ez a hely nem válaszol.\nVárhatsz rá, vagy közben máshová is léphetsz."));
                }
            }));
        }
        let attrs = if dir.is_native() { ATTRS } else { ATTRS_NET };
        glib::spawn_future_local(clone!(#[weak(rename_to = me)] self, async move {
            let r = me.fetch(&dir, attrs, round, fresh).await;
            if me.round.get() != round {
                return;
            }
            me.loading.set(false);
            match r {
                Ok(new) => {
                    me.broken.set(false);
                    if let Some(new) = new {
                        me.merge(new);
                    }
                    me.settle();
                    // Ami létrejött, de a szűrés vagy a rejtettsége miatt nem látszik, arra ne várjunk tovább.
                    let hidden = me.want.borrow().as_ref().is_some_and(|w| !w.is_empty() && (0..me.store.n_items()).any(|p| me.store.item(p).and_downcast::<gio::FileInfo>().is_some_and(|i| i.name().to_string_lossy() == *w)));
                    if hidden && me.want.borrow().as_ref().is_some_and(|w| me.find(w).is_none()) {
                        me.want.replace(None);
                    }
                    // Ahonnan jöttünk, azt közben törölhették: ilyenkor az első elem a kiindulás.
                    if fresh && me.want.borrow().as_ref().is_some_and(|w| !w.is_empty()) {
                        me.want.replace(Some(String::new()));
                        me.settle();
                    }
                    me.regain();
                    if me.dirty.get() {
                        me.touch();
                    }
                }
                // A megnyitott mappát közben törölték vagy átnevezték: a legközelebbi meglévő szülőre lépünk.
                Err(e) if !fresh && e.matches(gio::IOErrorEnum::NotFound) && dir.is_native() => {
                    let mut p = dir.parent();
                    while let Some(x) = p.clone() {
                        if x.query_info_future("standard::type", gio::FileQueryInfoFlags::NONE, glib::Priority::DEFAULT).await.is_ok() {
                            break;
                        }
                        p = x.parent();
                    }
                    if me.round.get() != round {
                        return;
                    }
                    me.load(&p.unwrap_or_else(home));
                }
                Err(e) => {
                    me.broken.set(true);
                    me.store.remove_all();
                    me.failed(&e);
                }
            }
        }));
    }

    async fn fetch(self: &Rc<Self>, dir: &gio::File, attrs: &str, round: u64, fresh: bool) -> Result<Option<Vec<gio::FileInfo>>, glib::Error> {
        let en = dir.enumerate_children_future(attrs, gio::FileQueryInfoFlags::NONE, glib::Priority::DEFAULT).await?;
        let mut all = vec![];
        loop {
            let v = en.next_files_future(400, glib::Priority::DEFAULT).await?;
            if v.is_empty() || self.round.get() != round {
                return Ok((!fresh).then_some(all));
            }
            for i in &v {
                i.set_attribute_object("standard::file", &dir.child(i.name()));
            }
            if fresh {
                self.store.extend_from_slice(&v);
            } else {
                all.extend(v);
            }
        }
    }

    fn merge(self: &Rc<Self>, new: Vec<gio::FileInfo>) {
        let key = |i: &gio::FileInfo| (modified(i), bytes(i), i.attribute_uint32("unix::mode"), is_dir(i));
        let mut new: HashMap<PathBuf, gio::FileInfo> = new.into_iter().map(|i| (i.name(), i)).collect();
        let chosen: HashSet<PathBuf> = self.selected().iter().map(|i| i.name()).collect();
        let mut again = false;
        let win = self.ui().win.clone();
        let focus = || gtk::prelude::GtkWindowExt::focus(&win);
        let before = focus().filter(|w| w.is_ancestor(&self.root) && !w.is::<gtk::Text>());
        for p in (0..self.store.n_items()).rev() {
            let Some(old) = self.store.item(p).and_downcast::<gio::FileInfo>() else { continue };
            match new.remove(&old.name()) {
                None => self.store.remove(p),
                Some(n) if key(&n) != key(&old) => {
                    again |= chosen.contains(&old.name());
                    self.store.splice(p, 1, &[n]);
                }
                Some(_) => {}
            }
        }
        // Ha épp a kurzor sora tűnt el, a GTK a következő képkockánál máshová, akár a másik panelre tenné.
        // Előbb vesszük át, mint hogy ez megtörténne. Más sor eltűnésekor minden marad a helyén, a görgetés is.
        if before.is_some_and(|w| !w.is_mapped() || focus().as_ref() != Some(&w)) {
            self.root.grab_focus();
        }
        let add: Vec<_> = new.into_values().collect();
        self.store.extend_from_slice(&add);
        let n = self.sel.n_items();
        if again {
            let hit = gtk::Bitset::new_empty();
            for p in 0..n {
                if self.sel.item(p).and_downcast::<gio::FileInfo>().is_some_and(|i| chosen.contains(&i.name())) {
                    hit.add(p);
                }
            }
            self.sel.set_selection(&hit, &gtk::Bitset::new_range(0, n));
        }
        self.ui().keep_focus();
        if self.refill.take() && n > 0 && self.want.borrow().is_none() && self.sel.selection().is_empty() {
            self.jump(self.last.get().min(n - 1));
        }
    }

    pub fn reload(self: &Rc<Self>) {
        self.read(self.broken.get());
        self.free_space();
    }

    /// Valami változott a mappában: kis várakozás után egyszer frissít, akárhány esemény jött is.
    fn touch(self: &Rc<Self>) {
        if self.loading.get() {
            self.dirty.set(true);
            return;
        }
        if self.waiting.replace(true) {
            return;
        }
        let ms = if self.store.n_items() > 3000 { 3000 } else { 400 };
        glib::timeout_add_local_once(std::time::Duration::from_millis(ms), clone!(#[weak(rename_to = me)] self, move || {
            me.waiting.set(false);
            if me.loading.get() { me.dirty.set(true) } else if !me.broken.get() { me.read(false) }
        }));
    }

    fn watch(self: &Rc<Self>, f: &gio::File) {
        self.watch.take();
        self.watch.replace(Watch::new(f, true, clone!(#[weak(rename_to = me)] self, move || me.touch())));
    }

    fn load(self: &Rc<Self>, f: &gio::File) {
        let old = self.dir.replace(f.clone());
        // Felfelé lépve az a mappa maradjon kijelölve, ahonnan jöttünk.
        let mut c = Some(old);
        let mut want = String::new();
        while let Some(x) = c {
            c = x.parent();
            if c.as_ref().is_some_and(|p| p.equal(f)) {
                want = x.basename().map(|b| b.to_string_lossy().into_owned()).unwrap_or_default();
                break;
            }
        }
        self.want.replace(Some(want));
        self.hold_focus();
        self.keys.borrow_mut().clear();
        if !self.filter_text.borrow().is_empty() {
            self.filter_text.borrow_mut().clear();
            self.filter.changed(gtk::FilterChange::Different);
        }
        self.ui().filter_sync();
        self.broken.set(false);
        self.loading.set(true);
        self.last_size.set(self.store.n_items());
        self.store.remove_all();
        if self.last_size.replace(0) > 3000 {
            trim_later();
        }
        self.last.set(0);
        self.free.set_text("");
        // Üres mappából jövet a lista nem változott, ezért külön kell szólni, hogy most betöltés van, nem „üres mappa”.
        self.settle();
        self.read(true);
        self.bin.set_visible(is_trash(f) && f.parent().is_none());
        if f.is_native() || is_trash(f) {
            self.watch(f);
        } else {
            // Hálózaton a figyelő indítása is várakoztathatna, ott a Ctrl+R és a saját műveletek frissítenek.
            self.watch.take();
        }
        self.draw_crumbs();
        self.ui().went(self.idx);
        self.free_space();
    }

    pub fn free_space(self: &Rc<Self>) {
        let f = self.dir.borrow().clone();
        glib::spawn_future_local(clone!(#[weak(rename_to = me)] self, async move {
            let ui = me.ui();
            if let Some((free, _)) = ui.space.space(&f).await {
                if me.dir.borrow().equal(&f) {
                    me.free.set_text(&trf("{0} szabad", &[&size(free)]));
                }
            }
        }));
    }

    fn failed(self: &Rc<Self>, e: &glib::Error) {
        let d = self.dir.borrow().clone();
        if e.matches(gio::IOErrorEnum::NotMounted) {
            self.say(tr("Csatlakozás…"));
            self.ui().mount(&d, clone!(#[weak(rename_to = me)] self, #[strong] d, move |r| {
                if !me.dir.borrow().equal(&d) {
                    return;
                }
                match r {
                    Ok(()) => me.load(&d),
                    Err(t) => me.say(&t),
                }
            }));
        } else if e.matches(gio::IOErrorEnum::NotDirectory) && d.parent().is_some() {
            let name = d.basename().map(|b| b.to_string_lossy().into_owned()).unwrap_or_default();
            self.load(&d.parent().unwrap());
            self.select_later(&name);
        } else if !e.matches(gio::IOErrorEnum::Cancelled) {
            self.say(&trf("Ez a mappa nem nyitható meg.\n{0}", &[&e.message()]));
        }
    }

    fn say(&self, t: &str) {
        self.msg.set_text(t);
        self.stack.set_visible_child_name("msg");
        self.stat.set_text("");
    }

    fn draw_crumbs(self: &Rc<Self>) {
        while let Some(c) = self.crumbs.first_child() {
            self.crumbs.remove(&c);
        }
        let h = home();
        let mut v = vec![];
        let mut c = Some(self.dir.borrow().clone());
        while let Some(f) = c {
            let stop = f.equal(&h);
            c = f.parent();
            v.push(f);
            if stop {
                break;
            }
        }
        for (n, f) in v.iter().rev().enumerate() {
            if n > 0 {
                self.crumbs.append(&gtk::Label::new(Some("/")));
            }
            let l = gtk::Label::new(Some(&label(f)));
            if n + 1 == v.len() {
                l.set_attributes(Some(&bold()));
            }
            let b = gtk::Button::builder().child(&l).focusable(false).css_classes(["flat"]).build();
            b.connect_clicked(clone!(#[weak(rename_to = me)] self, #[strong] f, move |_| me.go(&f)));
            self.crumbs.append(&b);
        }
    }

    pub fn edit_path(&self) {
        self.entry.set_text(&self.dir.borrow().parse_name());
        self.head.set_visible_child_name("entry");
        self.entry.grab_focus();
    }

    /// Igaz, ha épp útvonalat írt be a felhasználó.
    pub fn stop_edit(&self) -> bool {
        let e = self.head.visible_child_name().is_some_and(|n| n == "entry");
        self.head.set_visible_child_name("crumbs");
        e
    }

    pub fn set_filter(&self, t: &str) {
        if *self.filter_text.borrow() != t.to_lowercase() {
            self.filter_text.replace(t.to_lowercase());
            self.filter.changed(gtk::FilterChange::Different);
        }
    }

    /// Keskeny panelben a dátum oszlopa helyett a fájlnév kap helyet.
    pub fn narrow(&self, on: bool) {
        if let Some(c) = self.col.columns().item(3).and_downcast::<gtk::ColumnViewColumn>() {
            c.set_visible(!on);
        }
    }

    pub fn set_hidden(&self, on: bool) {
        self.show_hidden.set(on);
        self.filter.changed(gtk::FilterChange::Different);
    }
}

/// Fájlnévbe ne kerüljön elválasztójel sortöréskor, mert úgy tűnne, mintha a név része volna.
pub fn plain() -> gtk::pango::AttrList {
    let a = gtk::pango::AttrList::new();
    a.insert(gtk::pango::AttrInt::new_insert_hyphens(false));
    a
}

pub fn bold() -> gtk::pango::AttrList {
    let a = gtk::pango::AttrList::new();
    a.insert(gtk::pango::AttrInt::new_weight(gtk::pango::Weight::Semibold));
    a
}

pub fn set_icon(img: &gtk::Image, i: &gio::FileInfo) {
    match i.attribute_object("standard::icon").and_downcast::<gio::Icon>() {
        Some(ic) => img.set_from_gicon(&ic),
        None => img.set_icon_name(Some(if is_dir(i) { "folder" } else { "text-x-generic" })),
    }
}
