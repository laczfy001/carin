//! Főablak: eszköztár, panelek, előnézet, gyorsgombok, műveletek.
use crate::editor::Editor;
use crate::dialogs::{self, text, Dialog};
use crate::i18n::{tr, trf, trn};
use crate::ops::{self, Answer, Choice, Control, Job, Kind, Msg, Progress, Question};
use crate::pane::{set_icon, Pane};
use crate::tabs::Tabs;
use crate::theme::Theme;
use crate::thumbs::{Flag, Thumbs};
use crate::util::*;
use gtk::{gdk, gio, glib, glib::clone, prelude::*};
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::time::Instant;

struct ProgressBox {
    win: gtk::Window,
    bar: gtk::ProgressBar,
    file: gtk::Label,
    left: gtk::Label,
    right: gtk::Label,
}

struct Running {
    job: Job,
    ctl: Control,
    last: Progress,
    /// Csak a ténylegesen másolással töltött idő, szünet nélkül.
    active: f64,
    tick: Instant,
    /// Sebesség elsimítva.
    rate: f64,
    shown: bool,
    dlg: Option<ProgressBox>,
}

pub struct Ui {
    pub win: gtk::ApplicationWindow,
    pub panes: Vec<Rc<Pane>>,
    pub active: Cell<usize>,
    pub thumbs: Rc<Thumbs>,
    pub side: gtk::Box,
    pub side_items: RefCell<Vec<(gio::File, gtk::Button)>>,
    pub monitor: gio::VolumeMonitor,
    pub found: RefCell<Vec<(String, String)>>,
    pub keyring: Cell<bool>,
    pub tabs: Tabs,
    /// Tárhely: cím → (szabad, összes).
    pub usage: RefCell<HashMap<String, (u64, u64)>>,
    pub space: crate::slow::Space,
    pub gauges: RefCell<Vec<Rc<dyn Fn()>>>,
    side_scroll: gtk::ScrolledWindow,
    preview: Preview,
    filter: gtk::SearchEntry,
    b_dual: gtk::ToggleButton,
    b_prev: gtk::ToggleButton,
    b_op: gtk::Button,
    b_menu: gtk::MenuButton,
    b_back: gtk::Button,
    b_fwd: gtk::Button,
    b_up: gtk::Button,
    _theme: Rc<Theme>,
    dual: Cell<bool>,
    prev: Cell<bool>,
    sidebar: Cell<bool>,
    hidden: Cell<bool>,
    width: Cell<i32>,
    ready: Cell<bool>,
    job: RefCell<Option<Running>>,
    queue: RefCell<VecDeque<Job>>,
    clip: RefCell<Option<(Kind, Vec<String>)>>,
    quitting: Cell<bool>,
    asking: Cell<bool>,
    editor: RefCell<std::rc::Weak<Editor>>,
    /// Az éppen húzott fájlok, és a mappa, ahonnan jönnek.
    pub drag: RefCell<Option<(gio::File, Vec<String>)>>,
    /// A legutóbb választott tömörítési formátum.
    pack: Cell<u32>,
    /// A felhasználó maga lépett a szűrőmezőbe.
    pub filtering: Cell<bool>,
    me: OnceCell<std::rc::Weak<Ui>>,
}

/// Az előnézeti sáv szélessége képpontban.
const PREVIEW: i32 = 280;

struct Preview {
    edit: gtk::Button,
    root: gtk::Box,
    stage: gtk::Stack,
    pic: gtk::Picture,
    icon: gtk::Image,
    text: gtk::TextView,
    name: gtk::Label,
    meta: gtk::Grid,
    gen: Cell<u64>,
    /// Amit éppen mutat: ha ez nem változik, nem rajzoljuk újra.
    what: RefCell<String>,
    flag: RefCell<Option<Flag>>,
}

impl Preview {
    fn new() -> Self {
        let pic = gtk::Picture::builder().content_fit(gtk::ContentFit::Contain).build();
        let icon = gtk::Image::builder().pixel_size(96).css_classes(["fileicon"]).build();
        let text = gtk::TextView::builder().editable(false).cursor_visible(false).wrap_mode(gtk::WrapMode::WordChar).left_margin(12).right_margin(12).top_margin(12).bottom_margin(12).build();
        let stage = gtk::Stack::builder().height_request(210).css_classes(["stage"]).build();
        // A kép saját mérete ne feszítse szét a sávot: a görgethető keret mindig a kért méretet adja.
        let frame = gtk::ScrolledWindow::builder().child(&pic).hscrollbar_policy(gtk::PolicyType::External).vscrollbar_policy(gtk::PolicyType::External).build();
        stage.add_named(&icon, Some("icon"));
        stage.add_named(&frame, Some("pic"));
        stage.add_named(&gtk::ScrolledWindow::builder().child(&text).build(), Some("text"));
        let name = gtk::Label::builder().xalign(0.0).wrap(true).wrap_mode(gtk::pango::WrapMode::WordChar).css_classes(["title"]).attributes(&crate::pane::plain()).max_width_chars(20).selectable(true).can_focus(false).build();
        let meta = gtk::Grid::builder().row_spacing(5).column_spacing(14).build();
        let low = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(12).margin_top(12).margin_start(14).margin_end(14).margin_bottom(14).build();
        low.append(&name);
        low.append(&meta);
        let edit = gtk::Button::builder().child(&keyed(tr("Szerkesztés"), "Ctrl+E")).focusable(false).visible(false).build();
        low.append(&edit);
        let root = gtk::Box::builder().orientation(gtk::Orientation::Vertical).width_request(PREVIEW).hexpand(false).css_classes(["preview"]).overflow(gtk::Overflow::Hidden).build();
        root.append(&stage);
        // Hosszú fájlnévnél se nőjön: ami nem fér ki, görgethető.
        root.append(&gtk::ScrolledWindow::builder().child(&low).vexpand(true).hscrollbar_policy(gtk::PolicyType::External).build());
        Self { edit, root, stage, pic, icon, text, name, meta, gen: Cell::new(0), what: RefCell::default(), flag: RefCell::default() }
    }

    fn row(&self, n: i32, k: &str, v: &str) {
        self.meta.attach(&gtk::Label::builder().label(k).xalign(0.0).yalign(0.0).css_classes(["dim"]).build(), 0, n, 1, 1);
        self.meta.attach(&gtk::Label::builder().label(v).xalign(0.0).wrap(true).wrap_mode(gtk::pango::WrapMode::WordChar).max_width_chars(20).build(), 1, n, 1, 1);
    }
}

fn tool(icon: &str, tip: &str) -> gtk::Button {
    gtk::Button::builder().icon_name(icon).tooltip_text(tip).focusable(false).css_classes(["flat"]).build()
}

fn keyed(label: &str, key: &str) -> gtk::Box {
    let b = gtk::Box::builder().spacing(7).halign(gtk::Align::Center).build();
    b.append(&gtk::Label::builder().label(key).css_classes(["key"]).build());
    b.append(&gtk::Label::builder().label(label).ellipsize(gtk::pango::EllipsizeMode::End).build());
    b
}

impl Ui {
    pub fn start(app: &gtk::Application, files: &[gio::File]) {
        let kf = glib::KeyFile::new();
        let _ = kf.load_from_file(config("beallitasok.ini"), glib::KeyFileFlags::NONE);
        let flag = |k: &str, d: bool| kf.boolean("nezet", k).unwrap_or(d);

        let win = gtk::ApplicationWindow::builder().application(app).title("Carin").default_width(1280).default_height(800).css_classes(["background", "carin"]).build();
        win.set_icon_name(Some("hu.carin.Carin"));
        let theme = Theme::follow(&gtk::prelude::WidgetExt::display(&win));

        let all = gtk::Box::new(gtk::Orientation::Vertical, 0);
        // Láthatatlan mérő: csempéző ablakkezelőben is mindig tudjuk a valódi szélességet.
        let probe = gtk::DrawingArea::builder().hexpand(true).build();
        all.append(&probe);

        let bar = gtk::Box::builder().spacing(4).margin_top(7).margin_bottom(7).margin_start(10).margin_end(10).build();
        let (b_back, b_fwd, b_up) = (tool("go-previous-symbolic", tr("Vissza (Alt+← vagy oldalsó egérgomb)")), tool("go-next-symbolic", tr("Előre (Alt+→ vagy oldalsó egérgomb)")), tool("go-up-symbolic", tr("Szülőmappa (Backspace)")));
        bar.append(&b_back);
        bar.append(&b_fwd);
        bar.append(&b_up);
        let filter = gtk::SearchEntry::builder().placeholder_text(tr("Szűrés, vagy cím: smb://szerver/megosztás")).width_chars(8).max_width_chars(34).hexpand(true).halign(gtk::Align::Fill).build();
        bar.append(&filter);
        let b_op = gtk::Button::builder().css_classes(["suggested-action"]).visible(false).focusable(false).build();
        bar.append(&b_op);
        let b_dual = gtk::ToggleButton::builder().child(&keyed(tr("Két panel"), "F3")).focusable(false).build();
        let b_prev = gtk::ToggleButton::builder().child(&keyed(tr("Előnézet"), "F4")).focusable(false).build();
        bar.append(&b_dual);
        bar.append(&b_prev);
        let b_menu = gtk::MenuButton::builder().icon_name("fk-beallitas-symbolic").tooltip_text(tr("Beállítások (F10)")).menu_model(&settings_menu()).css_classes(["flat"]).build();
        if let Some(p) = b_menu.popover() {
            p.set_has_arrow(false);
            p.set_halign(gtk::Align::End);
        }
        bar.append(&b_menu);

        let side = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(1).css_classes(["side"]).build();
        let side_scroll = gtk::ScrolledWindow::builder().child(&side).width_request(210).hexpand(false).hscrollbar_policy(gtk::PolicyType::Never).build();
        let panes = vec![Pane::new(0), Pane::new(1)];
        let both = gtk::Box::builder().spacing(8).homogeneous(true).hexpand(true).build();
        both.append(&panes[0].root);
        both.append(&panes[1].root);
        let tabs = Tabs::new();
        let work = gtk::Box::builder().orientation(gtk::Orientation::Vertical).hexpand(true).build();
        work.append(&tabs.book);
        both.set_vexpand(true);
        work.append(&both);
        let preview = Preview::new();
        let mid = gtk::Box::builder().spacing(8).margin_start(10).margin_end(10).vexpand(true).build();
        mid.append(&side_scroll);
        mid.append(&work);
        mid.append(&preview.root);

        let keys = gtk::Box::builder().spacing(6).homogeneous(true).margin_top(8).margin_bottom(8).margin_start(10).margin_end(10).build();
        let inner = gtk::Box::new(gtk::Orientation::Vertical, 0);
        inner.append(&bar);
        inner.append(&mid);
        inner.append(&keys);
        // Nagyon keskeny ablaknál inkább levágunk, mint hogy kilógjon a képernyőről.
        all.append(&gtk::ScrolledWindow::builder().child(&inner).vexpand(true).hscrollbar_policy(gtk::PolicyType::External).vscrollbar_policy(gtk::PolicyType::Never).build());
        win.set_child(Some(&all));

        let ui = Rc::new(Self {
            win: win.clone(), panes, active: Cell::new(0), thumbs: Thumbs::new(), side, side_items: RefCell::default(), monitor: gio::VolumeMonitor::get(), found: RefCell::default(),
            keyring: Cell::new(false), tabs, usage: RefCell::default(), space: Default::default(), gauges: RefCell::default(), side_scroll, preview, filter, b_dual, b_prev, b_op, b_menu, b_back: b_back.clone(), b_fwd: b_fwd.clone(), b_up: b_up.clone(), _theme: theme, dual: Cell::new(flag("ket_panel", true)),
            prev: Cell::new(flag("elonezet", true)), sidebar: Cell::new(flag("oldalsav", true)), hidden: Cell::new(flag("rejtett", false)), width: Cell::new(1280), ready: Cell::new(false),
            job: RefCell::default(), queue: RefCell::default(), clip: RefCell::default(), quitting: Cell::new(false), asking: Cell::new(false), editor: RefCell::default(), drag: RefCell::default(), pack: Cell::new(0), filtering: Cell::new(false), me: OnceCell::new(),
        });
        let _ = ui.me.set(Rc::downgrade(&ui));
        for p in &ui.panes {
            let _ = p.ui.set(Rc::downgrade(&ui));
            p.set_hidden(ui.hidden.get());
            p.drop_here();
        }

        for (key, name, act) in [("F2", tr("Átnevezés"), Ui::rename as fn(&Rc<Ui>)), ("F5", tr("Másolás"), |u| u.transfer(Kind::Copy)), ("F6", tr("Áthelyezés"), |u| u.transfer(Kind::Move)), ("F7", tr("Új mappa"), Ui::mkdir), ("Del", tr("Kukába"), |u| u.remove(false))] {
            let b = gtk::Button::builder().child(&keyed(name, key)).focusable(false).build();
            b.connect_clicked(clone!(#[weak] ui, move |_| act(&ui)));
            keys.append(&b);
        }
        b_back.connect_clicked(clone!(#[weak] ui, move |_| ui.pane().back()));
        b_up.connect_clicked(clone!(#[weak] ui, move |_| ui.pane().up()));
        b_fwd.connect_clicked(clone!(#[weak] ui, move |_| ui.pane().forward()));
        ui.actions();
        // Az egér oldalsó gombjai (8 = vissza, 9 = előre) annál a panelnél hatnak, amelyik fölött az egér van.
        let side_btn = gtk::GestureClick::builder().button(0).propagation_phase(gtk::PropagationPhase::Bubble).build();
        side_btn.connect_pressed(clone!(#[weak] ui, move |g, _, _, _| match g.current_button() {
            8 => { g.set_state(gtk::EventSequenceState::Claimed); ui.pane().back() }
            9 => { g.set_state(gtk::EventSequenceState::Claimed); ui.pane().forward() }
            _ => {}
        }));
        win.add_controller(side_btn);
        ui.b_dual.connect_clicked(clone!(#[weak] ui, move |_| ui.toggle_dual()));
        ui.b_prev.connect_clicked(clone!(#[weak] ui, move |_| ui.toggle_preview()));
        ui.b_op.connect_clicked(clone!(#[weak] ui, move |_| ui.show_progress()));
        ui.filter.connect_search_changed(clone!(#[weak] ui, move |e| {
            let t = e.text();
            // Címbeírás közben ne szűrjön.
            ui.pane().set_filter(if is_address(&t) { "" } else { &t });
        }));
        let g = gtk::GestureClick::builder().button(0).propagation_phase(gtk::PropagationPhase::Capture).build();
        g.connect_pressed(clone!(#[weak] ui, move |_, _, _, _| ui.filtering.set(true)));
        ui.filter.add_controller(g);
        // Ha eltűnik a kijelölt sor, a GTK a szűrőmezőbe tenné a kurzort. Onnan visszahozzuk.
        let f = gtk::EventControllerFocus::new();
        f.connect_enter(clone!(#[weak] ui, move |_| {
            if !ui.filtering.get() {
                glib::idle_add_local_once(clone!(#[weak] ui, move || ui.pane().focus()));
            }
        }));
        ui.filter.add_controller(f);
        ui.filter.connect_activate(clone!(#[weak] ui, move |e| {
            let t = e.text();
            if is_address(&t) {
                e.set_text("");
                ui.pane().go_text(t.trim());
            }
            ui.pane().focus();
        }));
        ui.filter.connect_stop_search(clone!(#[weak] ui, move |e| { e.set_text(""); ui.pane().set_filter(""); ui.pane().focus(); }));
        probe.connect_resize(clone!(#[weak] ui, move |_, w, _| {
            ui.width.set(w);
            // Méretezés közben nem szabad átrendezni, ezért a következő körben tesszük.
            glib::idle_add_local_once(clone!(#[weak] ui, move || ui.arrange()));
        }));
        ui.preview.edit.connect_clicked(clone!(#[weak] ui, move |_| ui.edit()));
        let k = gtk::EventControllerKey::builder().propagation_phase(gtk::PropagationPhase::Capture).build();
        k.connect_key_pressed(clone!(#[weak] ui, #[upgrade_or] glib::Propagation::Proceed, move |_, key, _, m| ui.key(key, m)));
        win.add_controller(k);
        let redraw = clone!(#[weak] ui, move |_: &gio::VolumeMonitor| ui.draw_sidebar());
        ui.monitor.connect_mount_added({ let r = redraw.clone(); move |m, _| r(m) });
        ui.monitor.connect_volume_added({ let r = redraw.clone(); move |m, _| r(m) });
        ui.monitor.connect_volume_removed({ let r = redraw.clone(); move |m, _| r(m) });
        ui.monitor.connect_mount_removed(clone!(#[weak] ui, move |_, m| {
            ui.leave(&m.root());
            ui.draw_sidebar();
        }));
        win.connect_close_request(clone!(#[strong] ui, move |_| ui.close()));

        let dir = |k: &str| kf.string("nezet", k).ok().map(|u| gio::File::for_uri(&u)).filter(|f| f.is_native() && crate::slow::exists(f)).unwrap_or_else(home);
        for (n, p) in ui.panes.iter().enumerate() {
            p.set_view(kf.integer("nezet", &format!("nezet{n}")).unwrap_or(0).clamp(0, 2) as u8);
            p.set_sorting(kf.integer("nezet", &format!("rendezes{n}")).unwrap_or(0), flag(&format!("csokkeno{n}"), false));
            let f = files.get(n).cloned().unwrap_or_else(|| if n == 0 { home() } else { dir("mappa1") });
            if n == 0 {
                // Induláskor a legutóbbi lapok jönnek vissza, kivéve ha parancssorból kaptunk mappát.
                let old: Vec<gio::File> = kf.string("nezet", "lapok").map(|l| l.split(' ').filter(|u| !u.is_empty()).map(gio::File::for_uri).filter(|f| f.is_native() && crate::slow::exists(f)).collect()).unwrap_or_default();
                let cur = (kf.integer("nezet", "lap").unwrap_or(0).max(0) as usize).min(old.len().saturating_sub(1));
                let (list, cur) = if files.is_empty() && !old.is_empty() { (old, cur) } else { (vec![f], 0) };
                p.start(&list[cur]);
                ui.tabs_start(list, cur);
            } else {
                p.start(&f);
            }
        }
        ui.draw_sidebar();
        ui.set_active(0);
        ui.arrange();
        ui.ready.set(true);
        ui.check_keyring();
        ui.watch_mounts();
        ui.discover();
        win.present();
        ui.panes[0].focus();
    }

    pub fn pane(&self) -> &Rc<Pane> {
        &self.panes[self.active.get()]
    }
    fn other(&self) -> &Rc<Pane> {
        &self.panes[1 - self.active.get()]
    }
    fn rc(&self) -> Rc<Ui> {
        self.me.get().and_then(|w| w.upgrade()).expect("él")
    }

    pub fn save(&self) {
        if !self.ready.get() {
            return;
        }
        let k = glib::KeyFile::new();
        for (n, v) in [("ket_panel", &self.dual), ("elonezet", &self.prev), ("oldalsav", &self.sidebar), ("rejtett", &self.hidden)] {
            k.set_boolean("nezet", n, v.get());
        }
        for (n, p) in self.panes.iter().enumerate() {
            k.set_integer("nezet", &format!("nezet{n}"), p.view.get() as i32);
            let (col, down) = p.sorting();
            k.set_integer("nezet", &format!("rendezes{n}"), col);
            k.set_boolean("nezet", &format!("csokkeno{n}"), down);
        }
        let (tabs, cur) = self.tabs.saved(&self.panes[if self.dual.get() { 0 } else { self.active.get() }].dir.borrow());
        if !tabs.is_empty() {
            // Szabályos címben nincs szóköz, így az lehet az elválasztó.
            k.set_string("nezet", "lapok", &tabs.join(" "));
            k.set_integer("nezet", "lap", cur);
        }
        k.set_string("nezet", "mappa1", &self.panes[1].dir.borrow().uri());
        save("beallitasok.ini", &k.to_data());
    }

    /// Mi fér ki? Keskeny ablakban előbb az előnézet, aztán az oldalsáv, végül a második panel tűnik el.
    fn arrange(&self) {
        let w = self.width.get();
        self.preview.root.set_visible(self.prev.get() && w >= 900);
        self.side_scroll.set_visible(self.sidebar.get() && w >= 680);
        let two = self.dual.get() && w >= 560;
        for (n, p) in self.panes.iter().enumerate() {
            p.root.set_visible(two || n == self.active.get());
            let rest = w - if self.side_scroll.is_visible() { 220 } else { 0 } - if self.preview.root.is_visible() { 290 } else { 0 };
            p.narrow(rest / if two { 2 } else { 1 } < 330);
        }
        self.b_dual.set_active(self.dual.get());
        self.tabs.book.set_visible(!self.dual.get());
        self.tab_label();
        self.b_prev.set_active(self.prev.get());
        if self.prev.get() {
            self.selection_changed(self.active.get());
        }
    }

    pub fn set_active(&self, n: usize) {
        self.active.set(n);
        for (i, p) in self.panes.iter().enumerate() {
            if i == n { p.root.add_css_class("active") } else { p.root.remove_css_class("active") }
        }
        self.filter_sync();
        self.step_buttons();
        self.mark_sidebar();
        self.selection_changed(n);
    }

    pub fn filter_sync(&self) {
        let t = self.pane().filter_text.borrow().clone();
        if self.filter.text().to_lowercase() != t {
            self.filter.set_text(&t);
        }
    }

    fn step_buttons(&self) {
        let (b, f) = self.pane().steps();
        self.b_back.set_sensitive(b);
        self.b_fwd.set_sensitive(f);
        self.b_up.set_sensitive(self.pane().dir.borrow().parent().is_some());
    }

    pub fn went(&self, n: usize) {
        self.step_buttons();
        self.tab_label();
        if n == self.active.get() {
            self.mark_sidebar();
            self.win.set_title(Some(&format!("{} – Carin", label(&self.pane().dir.borrow()))));
        }
        self.save();
    }

    pub fn is_dual(&self) -> bool {
        self.dual.get()
    }

    fn toggle_dual(&self) {
        self.dual.set(!self.dual.get());
        self.arrange();
        self.save();
        self.pane().focus();
    }
    fn toggle_preview(&self) {
        self.prev.set(!self.prev.get());
        self.arrange();
        self.save();
    }

    pub fn error(&self, title: &str, t: &str) {
        Dialog::new(&self.win, title).text(t).button(tr("Rendben"), "suggested-action", || {}).show();
    }

    /// Az AppImage maga a program: nem társítás szerint nyílik, hanem elindul.
    pub fn open_file(self: &Rc<Self>, i: &gio::FileInfo) {
        let f = file_of(i);
        match f.path() {
            Some(p) if is_appimage(i) && !is_trash(&f) => {
                if i.attribute_uint32("unix::mode") & 0o111 != 0 {
                    self.run_program(&p);
                    return;
                }
                Dialog::new(&self.win, tr("A futtatás nincs engedélyezve"))
                    .text(&trf("A „{0}” egy program. Csak akkor engedélyezd, ha megbízol abban, ahonnan letöltötted.", &[&i.display_name()]))
                    .button(tr("Mégse"), "", || {})
                    .button(tr("Engedélyezés és futtatás"), "suggested-action", clone!(#[weak(rename_to = ui)] self, move || {
                        use std::os::unix::fs::PermissionsExt;
                        let r = std::fs::metadata(&p).and_then(|m| {
                            let m = m.permissions().mode();
                            // Aki olvashatja, az futtathassa is.
                            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(m | (m & 0o444) >> 2))
                        });
                        match r {
                            Ok(()) => ui.run_program(&p),
                            Err(e) => ui.error(tr("A futtatás nincs engedélyezve"), &e.to_string()),
                        }
                    }))
                    .show();
            }
            _ => self.launch(&f),
        }
    }

    /// Önállóan fut tovább akkor is, ha a Carint bezárják.
    fn run_program(self: &Rc<Self>, p: &std::path::Path) {
        use std::os::unix::process::CommandExt;
        use std::process::{Command, Stdio};
        let mut c = Command::new(p);
        c.current_dir(p.parent().unwrap_or(p)).stdin(Stdio::null()).process_group(0);
        let name = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let id = p.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        let (tx, rx) = async_channel::bounded(1);
        let title = name.clone();
        std::thread::spawn(move || {
            let r = crate::start::spawn(c, &id, &title).map(|mut child| {
                let t = Instant::now();
                child.wait().is_ok_and(|s| !s.success()) && t.elapsed().as_secs() < 5
            });
            let _ = tx.send_blocking(r);
        });
        glib::spawn_future_local(clone!(#[weak(rename_to = ui)] self, async move {
            match rx.recv().await {
                Ok(Ok(true)) => ui.error(tr("A program azonnal leállt"), &trf("„{0}” hibával kilépett. AppImage esetén gyakran a FUSE hiányzik: Debianon a libfuse2t64 vagy a libfuse2 csomag.", &[&name])),
                Ok(Err(e)) => ui.error(tr("Nem indítható el"), &trf("„{0}”: {1}", &[&name, &e])),
                _ => {}
            }
        }));
    }

    /// A kijelölt fájlok megnyitása a beépített szerkesztőben.
    pub fn edit(self: &Rc<Self>) {
        let s = self.pane().selected();
        let v: Vec<gio::File> = match s.as_slice() {
            // Egyetlen fájlnál a szerkesztő maga nézi meg, szöveg-e.
            [i] if !is_dir(i) => vec![file_of(i)],
            many => many.iter().filter(|i| is_text(i)).map(file_of).collect(),
        };
        if v.is_empty() || is_trash(&self.pane().dir.borrow()) {
            return;
        }
        let Some(app) = self.win.application() else { return };
        let open = self.editor.borrow().upgrade().filter(|e| e.alive());
        let e = open.unwrap_or_else(|| Editor::new(&app));
        self.editor.replace(Rc::downgrade(&e));
        for f in v {
            e.open(&f);
        }
    }

    pub fn launch(self: &Rc<Self>, f: &gio::File) {
        let (ui, f) = (self.clone(), f.clone());
        glib::spawn_future_local(async move {
            let ctx = crate::start::context(&ui.win);
            let r = gio::AppInfo::launch_default_for_uri_future(&f.uri(), Some(&ctx)).await;
            if r.as_ref().is_err_and(|e| e.matches(gio::IOErrorEnum::NotSupported)) {
                // Nincs hozzárendelt program: válasszon egyet.
                ui.choose_app();
            } else if let Err(e) = r {
                ui.error(tr("Nem nyitható meg"), &trf("„{0}”: {1}", &[&ops::display(&f), &e.message()]));
            }
        });
    }

    // ---- Billentyűk ----

    fn key(self: &Rc<Self>, key: gdk::Key, m: gdk::ModifierType) -> glib::Propagation {
        use gdk::Key as K;
        let ctrl = m.contains(gdk::ModifierType::CONTROL_MASK);
        let alt = m.contains(gdk::ModifierType::ALT_MASK);
        let shift = m.contains(gdk::ModifierType::SHIFT_MASK);
        let typing = gtk::prelude::GtkWindowExt::focus(&self.win).is_some_and(|w| w.is::<gtk::Text>());
        // Nyitott helyi menünél a menüé a billentyűzet.
        if gtk::prelude::GtkWindowExt::focus(&self.win).is_some_and(|w| w.ancestor(gtk::Popover::static_type()).is_some()) {
            return glib::Propagation::Proceed;
        }
        let stop = glib::Propagation::Stop;
        let p = self.pane().clone();
        if ctrl && !alt {
            match key.to_lower() {
                K::f => { self.filtering.set(true); self.filter.grab_focus(); }
                K::l => p.edit_path(),
                K::r => { p.reload(); self.discover(); }
                K::h => { let _ = gtk::prelude::WidgetExt::activate_action(&self.win, "win.rejtett", None); }
                K::k => self.ask_connect(),
                K::e => self.edit(),
                K::t => self.tab_new(),
                K::w => self.tab_close_current(),
                K::Tab | K::Page_Down => self.tab_step(1),
                K::ISO_Left_Tab | K::Page_Up => self.tab_step(-1),
                K::q => self.win.close(),
                K::_1 | K::_2 | K::_3 | K::KP_1 | K::KP_2 | K::KP_3 => {
                    p.set_view(match key { K::_1 | K::KP_1 => 0, K::_2 | K::KP_2 => 1, _ => 2 });
                    self.save();
                }
                K::a if !typing => { p.sel.select_all(); }
                K::c if !typing => self.clip_set(Kind::Copy),
                K::x if !typing => self.clip_set(Kind::Move),
                K::v if !typing => self.paste(),
                _ => return glib::Propagation::Proceed,
            }
            return stop;
        }
        if alt {
            match key {
                K::Left => p.back(),
                K::Right => p.forward(),
                K::Up => p.up(),
                K::Return | K::KP_Enter if !typing => self.properties(),
                _ => return glib::Propagation::Proceed,
            }
            return stop;
        }
        match key {
            K::F1 => self.help(),
            K::F2 => self.rename(),
            K::F3 => self.toggle_dual(),
            K::F4 => self.toggle_preview(),
            K::F5 => self.transfer(Kind::Copy),
            K::F6 => self.transfer(Kind::Move),
            K::F7 => self.mkdir(),
            K::Menu => self.key_menu(),
            K::F10 if shift => self.key_menu(),
            K::F10 => self.b_menu.popup(),
            K::F9 => { let _ = gtk::prelude::WidgetExt::activate_action(&self.win, "win.oldalsav", None); }
            K::F11 => if self.win.is_fullscreen() { self.win.unfullscreen() } else { self.win.fullscreen() },
            K::Escape if typing => {
                if !p.stop_edit() {
                    self.filter.set_text("");
                    p.set_filter("");
                }
                p.focus();
            }
            _ if typing => return glib::Propagation::Proceed,
            K::Escape => p.sel.unselect_all().then_some(()).unwrap_or(()),
            K::Delete | K::KP_Delete | K::F8 => self.remove(shift),
            K::BackSpace => p.up(),
            K::Tab | K::ISO_Left_Tab if self.dual.get() => {
                self.set_active(1 - self.active.get());
                self.arrange();
                self.pane().focus();
            }
            _ if !shift && self.list_has_keys() && p.steer(key) => {}
            _ => {
                let c = key.to_unicode().filter(|c| !c.is_control() && !m.contains(gdk::ModifierType::SUPER_MASK));
                if !c.is_some_and(|c| p.type_ahead(c)) {
                    return glib::Propagation::Proceed;
                }
            }
        }
        stop
    }

    /// Nem egy gomb vagy az oldalsáv várja-e épp a billentyűket?
    fn list_has_keys(&self) -> bool {
        gtk::prelude::GtkWindowExt::focus(&self.win).is_none_or(|w| !w.is_mapped() || w == *self.pane().root.upcast_ref::<gtk::Widget>() || w.is_ancestor(&self.pane().root))
    }

    /// Ha a billentyűzet gazdátlan maradt (bezárult menü, kicserélt sor), a panel kapja vissza.
    pub fn keep_focus(&self) {
        if gtk::prelude::GtkWindowExt::focus(&self.win).is_none_or(|w| !w.is_mapped()) {
            self.pane().focus();
        }
    }

    /// Helyi menü billentyűzetről, az éppen kijelölt sornál.
    fn key_menu(self: &Rc<Self>) {
        let p = self.pane().clone();
        let row = gtk::prelude::GtkWindowExt::focus(&self.win).filter(|w| w.is_ancestor(&p.root)).and_then(|w| w.compute_bounds(&p.root));
        let (x, y) = row.map_or((40, 80), |r| (r.x() as i32 + 30.min(r.width() as i32 / 2), (r.y() + r.height().min(60.0)) as i32));
        self.menu(&p, x, y, !p.sel.selection().is_empty());
    }

    pub fn menu(self: &Rc<Self>, p: &Rc<Pane>, x: i32, y: i32, on_file: bool) {
        let b = gtk::Box::new(gtk::Orientation::Vertical, 0);
        // Kis képernyőn a lenyitott menü görgethető legyen, ne lógjon ki.
        let tall = gtk::prelude::NativeExt::surface(&self.win).and_then(|f| gtk::prelude::WidgetExt::display(&self.win).monitor_at_surface(&f)).map_or(700, |m| m.geometry().height() - 60);
        let scroll = gtk::ScrolledWindow::builder().child(&b).propagate_natural_height(true).propagate_natural_width(true).max_content_height(tall).hscrollbar_policy(gtk::PolicyType::Never).build();
        let pop = gtk::Popover::builder().child(&scroll).has_arrow(false).halign(gtk::Align::Start).css_classes(["background", "carin"]).build();
        pop.set_parent(&p.root);
        pop.set_pointing_to(Some(&gdk::Rectangle::new(x, y, 1, 1)));
        type A = fn(&Rc<Ui>);
        let mut v: Vec<(&str, &str, A)> = vec![];
        if on_file && is_trash(&p.dir.borrow()) {
            v.push((tr("Visszaállítás"), "", Ui::restore));
            v.push((tr("Másolás…"), "F5", |u| u.transfer(Kind::Copy)));
            v.push((tr("Végleges törlés…"), "Del", |u| u.remove(true)));
            v.push(("", "", |_| {}));
            v.push((tr("Tulajdonságok"), "Alt+Enter", Ui::properties));
        } else if is_trash(&p.dir.borrow()) {
            v.push((tr("Kuka ürítése…"), "", Ui::empty_trash));
            v.push((tr("Frissítés"), "Ctrl+R", |u| u.pane().reload()));
        } else if on_file {
            v.push((tr("Megnyitás"), "Enter", |u| if let Some(i) = u.pane().selected().first() { u.pane().open(i) }));
            if !self.is_dual() && p.selected().first().is_some_and(is_dir) {
                v.push((tr("Megnyitás új lapon"), "", |u| if let Some(i) = u.pane().selected().first() { u.tab_open(&crate::pane::target(i), true) }));
            }
            if p.selected().iter().any(is_text) {
                v.push((tr("Szerkesztés"), "Ctrl+E", Ui::edit));
            }
            v.push((tr("Megnyitás ezzel"), "", |_| {}));
            v.push(("", "", |_| {}));
            v.push((tr("Másolás…"), "F5", |u| u.transfer(Kind::Copy)));
            v.push((tr("Áthelyezés…"), "F6", |u| u.transfer(Kind::Move)));
            v.push((tr("Másolás vágólapra"), "Ctrl+C", |u| u.clip_set(Kind::Copy)));
            v.push((tr("Kivágás"), "Ctrl+X", |u| u.clip_set(Kind::Move)));
            v.push(("", "", |_| {}));
            let sel = p.selected();
            if !sel.is_empty() && sel.iter().all(|i| !is_dir(i) && crate::archive::is_archive(&i.display_name())) {
                v.push((tr("Kitömörítés ide"), "", |u| u.extract_here()));
                v.push((tr("Kitömörítés máshová…"), "", |u| u.extract_to()));
            }
            v.push((tr("Betömörítés…"), "", Ui::compress));
            v.push(("", "", |_| {}));
            v.push((tr("Átnevezés…"), "F2", Ui::rename));
            v.push((tr("Kukába"), "Del", |u| u.remove(false)));
            v.push((tr("Végleges törlés…"), "Shift+Del", |u| u.remove(true)));
            v.push(("", "", |_| {}));
            v.push((tr("Tulajdonságok"), "Alt+Enter", Ui::properties));
        } else {
            v.push((tr("Új mappa…"), "F7", Ui::mkdir));
            v.push((tr("Beillesztés"), "Ctrl+V", Ui::paste));
            v.push((tr("Frissítés"), "Ctrl+R", |u| u.pane().reload()));
            v.push(("", "", |_| {}));
            v.push((tr("Tulajdonságok"), "Alt+Enter", Ui::properties));
        }
        for (t, k, f) in v {
            if t.is_empty() {
                b.append(&gtk::Separator::builder().margin_top(3).margin_bottom(3).build());
                continue;
            }
            if t == tr("Megnyitás ezzel") {
                if let Some(w) = self.open_with_menu(&pop) {
                    b.append(&w);
                }
                continue;
            }
            let r = gtk::Box::new(gtk::Orientation::Horizontal, 28);
            r.append(&gtk::Label::builder().label(t).xalign(0.0).hexpand(true).build());
            r.append(&gtk::Label::builder().label(k).css_classes(["key"]).build());
            let i = gtk::Button::builder().child(&r).css_classes(["flat"]).build();
            i.set_sensitive(t != tr("Beillesztés") || self.clip.borrow().is_some());
            i.connect_clicked(clone!(#[weak(rename_to = ui)] self, #[weak] pop, move |_| {
                pop.popdown();
                f(&ui);
            }));
            b.append(&i);
        }
        pop.connect_closed(clone!(#[weak(rename_to = ui)] self, move |p| {
            let p = p.clone();
            glib::idle_add_local_once(move || {
                p.unparent();
                ui.keep_focus();
            });
        }));
        pop.popup();
    }

    fn actions(self: &Rc<Self>) {
        type F = fn(&Rc<Ui>);
        for (n, f) in [("halozat", Ui::ask_connect as F), ("thunar", Ui::ask_thunar), ("gombok", Ui::help), ("nevjegy", Ui::about)] {
            let a = gio::SimpleAction::new(n, None);
            a.connect_activate(clone!(#[weak(rename_to = ui)] self, move |_, _| f(&ui)));
            self.win.add_action(&a);
        }
        let toggles: [(&str, bool, fn(&Rc<Ui>, bool)); 2] = [
            ("oldalsav", self.sidebar.get(), |u, on| { u.sidebar.set(on); u.arrange() }),
            ("rejtett", self.hidden.get(), |u, on| { u.hidden.set(on); u.panes.iter().for_each(|p| p.set_hidden(on)) }),
        ];
        for (n, on, f) in toggles {
            let a = gio::SimpleAction::new_stateful(n, None, &on.to_variant());
            a.connect_activate(clone!(#[weak(rename_to = ui)] self, move |a, _| {
                let on = !a.state().and_then(|s| s.get::<bool>()).unwrap_or(false);
                a.set_state(&on.to_variant());
                f(&ui, on);
                ui.save();
            }));
            self.win.add_action(&a);
        }
    }

    fn about(self: &Rc<Self>) {
let logo = gtk::Image::builder().icon_name("hu.carin.Carin").pixel_size(160).build();
        let name = gtk::Label::new(Some(&trf("Kétpaneles fájlkezelő, {0} változat", &[&env!("CARGO_PKG_VERSION")])));
        Dialog::new(&self.win, "Carin").add(&logo).add(&name).add(&gtk::Label::new(Some("© 2026 The Carin authors · GPL-3.0"))).button(tr("Rendben"), "suggested-action", || {}).show();
    }

    fn help(self: &Rc<Self>) {
        let g = gtk::Grid::builder().row_spacing(5).column_spacing(18).build();
        let left = [("F2", tr("Átnevezés")), ("F5 / F6", tr("Másolás / áthelyezés")), ("F7", tr("Új mappa")), ("Del", tr("Kukába")), ("Shift+Del", tr("Végleges törlés")), ("Ctrl+C / X / V", tr("Másolás, kivágás, beillesztés")), (tr("Ctrl+kattintás"), tr("Több fájl kijelölése")), (tr("Ctrl / Shift+áthúzás"), tr("Másolás / áthelyezés")), ("Ctrl+A", tr("Összes kijelölése")), ("A–Z", tr("Ugrás a betűvel kezdődő névre")), ("Ctrl+F", tr("Szűrés")), ("Ctrl+L", tr("Útvonal beírása")), ("F10", tr("Beállítások"))];
        let right = [("F3", tr("Két panel")), ("F4", tr("Előnézet")), ("F9", tr("Oldalsáv")), ("Ctrl+1 / 2 / 3", tr("Kicsi, közepes, nagy")), ("Ctrl+H", tr("Rejtett fájlok")), ("Ctrl+R", tr("Frissítés")), ("Ctrl+T / Ctrl+W", tr("Új lap, lap bezárása")), ("Ctrl+Tab", tr("Következő lap")), ("F11", tr("Teljes képernyő")), ("Tab", tr("Másik panel")), ("Alt+← / →", tr("Vissza, előre")), ("Alt+Enter", tr("Tulajdonságok")), ("Shift+F10", tr("Helyi menü")), ("Ctrl+E", tr("Szerkesztés")), ("Backspace", tr("Szülőmappa")), ("Ctrl+K", tr("Hálózati meghajtó"))];
        for (c, list) in [&left[..], &right[..]].iter().enumerate() {
            for (r, (k, t)) in list.iter().enumerate() {
                g.attach(&gtk::Label::builder().label(*k).xalign(0.0).css_classes(["key"]).build(), c as i32 * 2, r as i32, 1, 1);
                g.attach(&gtk::Label::builder().label(*t).xalign(0.0).margin_end(14).build(), c as i32 * 2 + 1, r as i32, 1, 1);
            }
        }
        Dialog::new(&self.win, tr("Gyorsgombok")).add(&g).button(tr("Rendben"), "suggested-action", || {}).show();
    }

    // ---- Előnézet ----

    pub fn selection_changed(&self, n: usize) {
        if n != self.active.get() || !self.ready.get() {
            return;
        }
        let v = &self.preview;
        // Egy folyton változó mappában se villogjon, és a szöveg se ugorjon vissza az elejére.
        let what = if v.root.is_visible() {
            match self.pane().selected().as_slice() {
                [i] => format!("{}|{}|{}|{}", file_of(i).uri(), modified(i), bytes(i), i.attribute_uint32("unix::mode")),
                l => format!("{}|{}", l.len(), l.iter().map(bytes).sum::<u64>()),
            }
        } else {
            String::new()
        };
        if *v.what.borrow() == what && !what.is_empty() {
            return;
        }
        v.what.replace(what);
        let gen = v.gen.get() + 1;
        v.gen.set(gen);
        if let Some(f) = v.flag.take() {
            f.store(true, Ordering::Relaxed);
        }
        if !v.root.is_visible() {
            return;
        }
        // Gyors léptetésnél ne töltsön be minden köztes fájlt.
        let ui = self.rc();
        glib::timeout_add_local_once(std::time::Duration::from_millis(90), move || {
            if ui.preview.gen.get() == gen {
                ui.draw_preview(gen);
            }
        });
    }

    fn draw_preview(self: &Rc<Self>, gen: u64) {
        let v = &self.preview;
        while let Some(c) = v.meta.first_child() {
            v.meta.remove(&c);
        }
        let s = self.pane().selected();
        v.stage.set_visible_child_name("icon");
        if s.len() != 1 {
            v.edit.set_visible(false);
            v.icon.set_icon_name(Some(if s.is_empty() { "folder" } else { "edit-copy-symbolic" }));
            if s.is_empty() {
                v.name.set_text(tr("Nincs kijelölt fájl"));
            } else {
                v.name.set_text(&trf("{0} elem kijelölve", &[&s.len()]));
                v.row(0, tr("Méret"), &size(s.iter().filter(|i| !is_dir(i)).map(bytes).sum()));
            }
            return;
        }
        let i = &s[0];
        set_icon(&v.icon, i);
        v.name.set_text(&i.display_name());
        let ct = ctype(i);
        v.edit.set_visible(is_text(i) && !is_trash(&file_of(i)));
        v.row(0, tr("Típus"), &kind(i));
        if !is_dir(i) {
            v.row(1, tr("Méret"), &size(bytes(i)));
        }
        v.row(2, tr("Módosítva"), &date(modified(i)));
        if i.has_attribute("unix::mode") {
            v.row(3, tr("Jogok"), &mode(i.attribute_uint32("unix::mode")));
        }
        if let Some(p) = image_path(i) {
            let ui = self.clone();
            let f = self.thumbs.get(p, modified(i) as u64, 640, move |t| {
                if let (Some(t), true) = (t, ui.preview.gen.get() == gen) {
                    ui.preview.pic.set_paintable(Some(&t.tex));
                    ui.preview.stage.set_visible_child_name("pic");
                    ui.preview.row(4, tr("Felbontás"), &format!("{} × {}", t.full.0, t.full.1));
                }
            });
            v.flag.replace(Some(f));
        } else if i.file_type() == gio::FileType::Regular && (gio::content_type_is_a(&ct, "text/plain") || matches!(ct.as_str(), "application/json" | "application/xml" | "application/toml" | "application/yaml")) {
            let (ui, f) = (self.clone(), file_of(i));
            glib::spawn_future_local(async move {
                let Ok(st) = f.read_future(glib::Priority::LOW).await else { return };
                let Ok(b) = st.read_bytes_future(16 * 1024, glib::Priority::LOW).await else { return };
                let _ = st.close_future(glib::Priority::LOW).await;
                if ui.preview.gen.get() == gen {
                    let t = String::from_utf8_lossy(&b).replace('\0', "");
                    ui.preview.text.buffer().set_text(&t);
                    ui.preview.stage.set_visible_child_name("text");
                }
            });
        }
    }

    // ---- Fájlműveletek ----

    fn what(v: &[String]) -> String {
        if v.len() == 1 { trf("„{0}”", &[&ops::display(&gio::File::for_uri(&v[0]))]) } else { trn("{0} elem", v.len() as u64) }
    }

    fn transfer(self: &Rc<Self>, kind: Kind) {
        let src = self.pane().uris();
        if src.is_empty() {
            return;
        }
        let (title, from) = (if kind == Kind::Copy { tr("Másolás") } else { tr("Áthelyezés") }, self.pane().dir.borrow().clone());
        let to = self.other().dir.borrow().parse_name();
        dialogs::input(&self.win, title, &trf("{0} innen: {1}\nHova?", &[&Self::what(&src), &from.parse_name()]), &to, title, clone!(#[weak(rename_to = ui)] self, move |t, done| {
            let (src, f) = (src.clone(), place_of(&t, &from));
            let empty = t.trim().is_empty();
            glib::spawn_future_local(async move {
                let r = f.query_info_future("standard::type", gio::FileQueryInfoFlags::NONE, glib::Priority::DEFAULT).await;
                if is_trash(&f) {
                    done(Err(tr("A kukába a Del billentyűvel lehet tenni fájlt.").into()));
                    return;
                }
                if empty || !r.is_ok_and(|i| i.file_type() == gio::FileType::Directory) {
                    done(Err(tr("Ez a célmappa nem létezik.").into()));
                    return;
                }
                done(Ok(()));
                ui.enqueue(Job { kind, sources: src, dest: Some(f.uri().into()) });
            });
        }));
    }

    fn clip_set(self: &Rc<Self>, k: Kind) {
        let u = self.pane().uris();
        if !u.is_empty() {
            self.clip.replace(Some((k, u)));
        }
    }

    fn paste(self: &Rc<Self>) {
        if self.no_trash() {
            return;
        }
        let c = self.clip.borrow().clone();
        if let Some((kind, sources)) = c {
            if kind == Kind::Move {
                self.clip.replace(None);
            }
            let dest = Some(self.pane().dir.borrow().uri().into());
            self.enqueue(Job { kind, sources, dest });
        }
    }

    fn remove(self: &Rc<Self>, forever: bool) {
        let src = self.pane().uris();
        if src.is_empty() {
            return;
        }
        if forever || is_trash(&self.pane().dir.borrow()) {
            self.ask_delete(src, "");
            return;
        }
        Dialog::new(&self.win, tr("Áthelyezés a kukába"))
            .text(&trf("{0} a kukába kerül. Onnan később visszaállítható.", &[&Self::what(&src)]))
            .button(tr("Mégse"), "", || {})
            .button(tr("Kukába"), "suggested-action", clone!(#[weak(rename_to = ui)] self, move || ui.enqueue(Job { kind: Kind::Trash, sources: src.clone(), dest: None })))
            .show();
    }

    /// Igaz (és szól), ha a kukában olyat próbálnak, amit ott nem lehet.
    fn no_trash(&self) -> bool {
        let t = is_trash(&self.pane().dir.borrow());
        if t {
            self.error(tr("Kuka"), tr("A kukában lévő fájlokat visszaállítani, kimásolni vagy végleg törölni lehet."));
        }
        t
    }

    pub fn restore(self: &Rc<Self>) {
        let sources = self.pane().uris();
        if sources.is_empty() {
            self.error(tr("Visszaállítás"), tr("Előbb jelöld ki, mit szeretnél visszaállítani."));
        } else {
            self.enqueue(Job { kind: Kind::Restore, sources, dest: None });
        }
    }

    pub fn empty_trash(self: &Rc<Self>) {
        let ui = self.clone();
        glib::spawn_future_local(async move {
            let bin = gio::File::for_uri("trash:///");
            let mut all = vec![];
            if let Ok(en) = bin.enumerate_children_future("standard::name", gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS, glib::Priority::DEFAULT).await {
                while let Ok(v) = en.next_files_future(200, glib::Priority::DEFAULT).await {
                    if v.is_empty() {
                        break;
                    }
                    all.extend(v.iter().map(|i| bin.child(i.name()).uri().to_string()));
                }
            }
            if all.is_empty() { ui.error(tr("Kuka"), tr("A kuka már üres.")) } else { ui.ask_delete(all, "") }
        });
    }

    fn ask_delete(self: &Rc<Self>, src: Vec<String>, why: &str) {
        let d = Dialog::new(&self.win, tr("Végleges törlés")).text(&format!("{why}{}{}", if why.is_empty() { "" } else { " " }, trf("{0} végleg törlődik, a kukából sem állítható vissza.", &[&Self::what(&src)])));
        let d = d.button(tr("Végleges törlés"), "destructive-action", clone!(#[weak(rename_to = ui)] self, move || ui.enqueue(Job { kind: Kind::Delete, sources: src.clone(), dest: None })));
        // Itt az Enter ne töröljön: a Mégse az alapértelmezett.
        let (d, b) = { let w = d.win.downgrade(); d.raw(tr("Mégse"), "", move || if let Some(w) = w.upgrade() { w.close() }) };
        d.win.set_default_widget(Some(&b));
        d.show();
        b.grab_focus();
    }

    fn rename(self: &Rc<Self>) {
        if self.no_trash() {
            return;
        }
        let s = self.pane().selected();
        let [i] = s.as_slice() else {
            if s.len() > 1 {
                self.error(tr("Átnevezés"), tr("Egyszerre egy fájlt lehet átnevezni."));
            }
            return;
        };
        let (f, old, p) = (file_of(i), i.display_name().to_string(), self.pane().clone());
        let stem = if is_dir(i) { old.chars().count() } else { old.rfind('.').filter(|n| *n > 0).map_or(old.chars().count(), |n| old[..n].chars().count()) };
        let e = dialogs::input(&self.win, tr("Átnevezés"), "", &old.clone(), tr("Átnevezés"), move |t, done| {
            if t == old {
                done(Ok(()));
                return;
            }
            if let Some(e) = bad_name(&t) {
                done(Err(e.into()));
                return;
            }
            let (f, p) = (f.clone(), p.clone());
            glib::spawn_future_local(async move {
                match f.set_display_name_future(&t, glib::Priority::DEFAULT).await {
                    Ok(_) => {
                        p.select_later(&t);
                        done(Ok(()));
                        p.reload();
                    }
                    Err(e) if e.matches(gio::IOErrorEnum::Exists) => done(Err(tr("Ilyen nevű elem már van ebben a mappában.").into())),
                    Err(e) => done(Err(e.message().into())),
                }
            });
        });
        e.select_region(0, stem as i32);
    }

    fn extract_here(self: &Rc<Self>) {
        let dest = Some(self.pane().dir.borrow().uri().into());
        self.enqueue(Job { kind: Kind::Extract, sources: self.pane().uris(), dest });
    }

    fn extract_to(self: &Rc<Self>) {
        let src = self.pane().uris();
        let from = self.pane().dir.borrow().clone();
        let to = self.other().dir.borrow().parse_name();
        dialogs::input(&self.win, tr("Kitömörítés"), &trf("{0}\nHova?", &[&Self::what(&src)]), &to, tr("Kitömörítés"), clone!(#[weak(rename_to = ui)] self, move |t, done| {
            let f = place_of(&t, &from);
            let src = src.clone();
            glib::spawn_future_local(async move {
                let r = f.query_info_future("standard::type", gio::FileQueryInfoFlags::NONE, glib::Priority::DEFAULT).await;
                if t.trim().is_empty() || !r.is_ok_and(|i| i.file_type() == gio::FileType::Directory) {
                    done(Err(tr("Ez a célmappa nem létezik.").into()));
                    return;
                }
                done(Ok(()));
                ui.enqueue(Job { kind: Kind::Extract, sources: src, dest: Some(f.uri().into()) });
            });
        }));
    }

    fn compress(self: &Rc<Self>) {
        let (sel, p) = (self.pane().selected(), self.pane().clone());
        let Some(first) = sel.first() else { return };
        let dir = p.dir.borrow().clone();
        // Egy elemnél annak a neve, többnél a mappáé lesz az alapértelmezett.
        let base = if sel.len() == 1 {
            let n = first.display_name().to_string();
            match n.rfind('.') {
                Some(i) if i > 0 && !is_dir(first) => n[..i].to_string(),
                _ => n,
            }
        } else {
            label(&dir).replace('/', "-")
        };
        let src = p.uris();
        let name = gtk::Entry::builder().text(&base).hexpand(true).activates_default(true).build();
        let exts: Vec<&str> = crate::archive::FORMATS.iter().map(|f| f.0).collect();
        let kind = gtk::DropDown::from_strings(&exts);
        kind.set_selected(self.pack.get());
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        row.append(&name);
        row.append(&kind);
        let err = text("");
        err.add_css_class("error");
        err.set_visible(false);
        let d = Dialog::new(&self.win, tr("Betömörítés")).text(&trf("{0} ebbe a mappába: {1}", &[&Self::what(&src), &dir.parse_name()])).add(&row).add(&err).button(tr("Mégse"), "", || {});
        let win = d.win.clone();
        let (d, _) = d.raw(tr("Betömörítés"), "suggested-action", clone!(#[weak(rename_to = ui)] self, #[weak] name, #[weak] kind, #[weak] win, #[weak] err, move || {
            let t = name.text().trim().to_string();
            let fail = |t: &str| {
                err.set_text(t);
                err.set_visible(true);
            };
            if let Some(e) = bad_name(&t) {
                fail(e);
                return;
            }
            let k = kind.selected();
            let full = format!("{t}{}", crate::archive::FORMATS[k as usize].0);
            let to = dir.child(&full);
            if to.is_native() && crate::slow::mount_of(&to).is_none() && to.query_exists(None::<&gio::Cancellable>) {
                fail(tr("Ilyen nevű elem már van ebben a mappában."));
                return;
            }
            ui.pack.set(k);
            win.close();
            p.select_later(&full);
            ui.enqueue(Job { kind: Kind::Compress, sources: src.clone(), dest: Some(to.uri().into()) });
        }));
        d.show();
        name.grab_focus();
    }

    fn mkdir(self: &Rc<Self>) {
        if self.no_trash() {
            return;
        }
        let p = self.pane().clone();
        let d = p.dir.borrow().clone();
        dialogs::input(&self.win, tr("Új mappa"), &trf("Itt jön létre: {0}", &[&d.parse_name()]), tr("Új mappa"), tr("Létrehozás"), move |t, done| {
            if let Some(e) = bad_name(&t) {
                done(Err(e.into()));
                return;
            }
            let (f, p) = (d.child(&t), p.clone());
            glib::spawn_future_local(async move {
                match f.make_directory_future(glib::Priority::DEFAULT).await {
                    Ok(()) => {
                        p.select_later(&t);
                        done(Ok(()));
                        p.reload();
                    }
                    Err(e) if e.matches(gio::IOErrorEnum::Exists) => done(Err(tr("Ilyen nevű elem már van ebben a mappában.").into())),
                    Err(e) => done(Err(e.message().into())),
                }
            });
        });
    }

    pub fn enqueue(self: &Rc<Self>, job: Job) {
        if self.job.borrow().is_some() {
            self.queue.borrow_mut().push_back(job);
            self.draw_progress();
            return;
        }
        let ctl = Control::new();
        let (tx, rx) = async_channel::unbounded();
        self.job.replace(Some(Running { job: job.clone(), ctl: ctl.clone(), last: Progress::default(), active: 0.0, tick: Instant::now(), rate: 0.0, shown: false, dlg: None }));
        ops::spawn(job, ctl, tx);
        // A gyors műveletek ablak nélkül lefutnak, csak a hosszabbakhoz nyílik folyamatjelző.
        self.progress_later();
        let ui = self.clone();
        glib::spawn_future_local(async move {
            while let Ok(m) = rx.recv().await {
                match m {
                    Msg::Progress(p) => {
                        if let Some(j) = ui.job.borrow_mut().as_mut() {
                            let dt = j.tick.elapsed().as_secs_f64();
                            j.tick = Instant::now();
                            if dt > 0.0 && p.done > j.last.done && dt < 5.0 {
                                let r = (p.done - j.last.done) as f64 / dt;
                                j.rate = if j.rate == 0.0 { r } else { j.rate * 0.85 + r * 0.15 };
                                j.active += dt;
                            }
                            j.last = p;
                        }
                        ui.draw_progress();
                    }
                    Msg::Ask(q, r) => ui.question(q, r),
                    Msg::Done(s) => {
                        ui.finish(s);
                        break;
                    }
                }
            }
        });
    }

    fn progress_later(self: &Rc<Self>) {
        glib::timeout_add_local_once(std::time::Duration::from_millis(500), clone!(#[weak(rename_to = ui)] self, move || {
            let show = ui.job.borrow().as_ref().is_some_and(|j| !j.shown);
            if show && !ui.quitting.get() && !ui.asking.get() {
                ui.show_progress();
            }
        }));
    }

    fn finish(self: &Rc<Self>, s: ops::Summary) {
        let old = self.job.take();
        let gone = old.as_ref().is_some_and(|j| !matches!(j.job.kind, Kind::Copy | Kind::Extract | Kind::Compress));
        // Csak abban a mappában lépjen a kijelölés a törölt fájl helyére, ahonnan az eltűnt.
        let from = old.as_ref().and_then(|j| gio::File::for_uri(j.job.sources.first()?).parent());
        if (s.cancelled || s.failed > 0) && old.as_ref().is_some_and(|j| j.job.kind == Kind::Compress) {
            self.panes.iter().for_each(|p| p.select_none_later());
        }
        if let Some(d) = old.and_then(|j| j.dlg) {
            d.win.destroy();
        }
        self.b_op.set_visible(false);
        let here = from.is_some_and(|f| f.equal(&*self.pane().dir.borrow()));
        self.pane().refill.set(gone && here);
        if self.quitting.get() {
            self.win.destroy();
            return;
        }
        for p in &self.panes {
            p.reload();
        }
        self.refresh_usage();
        if !s.no_trash.is_empty() {
            self.ask_delete(s.no_trash, tr("Ezen a helyen nincs kuka."));
        } else if s.failed > 0 {
            self.error(tr("Kész, de nem minden sikerült"), &trn("{0} elem kimaradt hiba miatt.", s.failed));
        }
        let next = self.queue.borrow_mut().pop_front();
        if let Some(n) = next {
            self.enqueue(n);
        }
    }

    fn top(&self) -> gtk::Window {
        self.job.borrow().as_ref().and_then(|j| j.dlg.as_ref().map(|d| d.win.clone())).unwrap_or_else(|| self.win.clone().upcast())
    }

    fn question(self: &Rc<Self>, q: Question, tx: std::sync::mpsc::Sender<Answer>) {
        // Kérdés közben a folyamatjelző elbújik, válasz után visszajön. Ha háttérben volt, ott is marad.
        self.asking.set(true);
        let open = self.job.borrow_mut().as_mut().and_then(|j| j.dlg.take());
        if let Some(d) = open {
            d.win.destroy();
            if let Some(j) = self.job.borrow_mut().as_mut() {
                j.shown = false;
            }
        }
        let all = gtk::CheckButton::new();
        let answered = Cell::new(false);
        let send = Rc::new(clone!(#[strong] all, #[weak(rename_to = ui)] self, #[upgrade_or_default] move |c: Choice| {
            if answered.replace(true) {
                return;
            }
            ui.asking.set(false);
            let _ = tx.send(Answer { choice: c, all: all.is_active() });
            ui.progress_later();
        }));
        let act = |c: Choice| { let s = send.clone(); move || s(c) };
        let d = match q {
            Question::Conflict { name, dest, src, dst } => {
                let (both_dirs, same_kind) = (src.is_dir && dst.is_dir, src.is_dir == dst.is_dir);
                all.set_label(Some(tr("A többi ütközésnél is ezt tegye")));
                let grid = gtk::Box::builder().spacing(10).homogeneous(true).build();
                for (t, me, other, class) in [(tr("Amit hozol"), &src, &dst, "card"), (tr("Ami már ott van"), &dst, &src, "card")] {
                    let b = gtk::Box::builder().orientation(gtk::Orientation::Vertical).css_classes([class]).build();
                    let h = text(t);
                    h.set_attributes(Some(&crate::pane::bold()));
                    b.append(&h);
                    b.append(&text(&if me.is_dir { tr("Mappa").into() } else { size(me.size) }));
                    b.append(&text(&date(me.modified)));
                    if me.modified > other.modified {
                        let n = text(tr("Ez az újabb"));
                        n.add_css_class("marked");
                        b.append(&n);
                        b.add_css_class("newer");
                    }
                    grid.append(&b);
                }
                let title = if dst.is_dir { tr("Már van ilyen nevű mappa") } else { tr("Már van ilyen nevű fájl") };
                let d = Dialog::new(&self.top(), title).text(&trf("„{0}” már megtalálható itt: {1}", &[&name, &dest])).add(&grid).add(&all);
                let (d, skip) = { let (w, s) = (d.win.downgrade(), act(Choice::Skip)); d.raw(tr("Kihagyás"), "", move || { s(); if let Some(w) = w.upgrade() { w.close() } }) };
                let d = d.button(tr("Mindkettő"), "", act(Choice::Both));
                let d = if both_dirs {
                    d.button(tr("Összefésülés"), "suggested-action", act(Choice::Overwrite))
                } else if same_kind {
                    d.button(tr("Felülírás"), "suggested-action", act(Choice::Overwrite))
                } else {
                    d
                };
                // Egy véletlen Enter ne írjon felül semmit.
                d.win.set_default_widget(Some(&skip));
                d
            }
            Question::Password { name, again, slot } => {
                all.set_visible(false);
                let e = gtk::PasswordEntry::builder().show_peek_icon(true).activates_default(true).build();
                let d = Dialog::new(&self.top(), tr("Jelszó szükséges")).text(&trf("„{0}” jelszóval védett.", &[&name])).add(&e);
                let d = if again { d.text(tr("Ez a jelszó nem jó. Próbáld újra.")) } else { d };
                let ok = act(Choice::Retry);
                let d = d.button(tr("Kihagyás"), "", act(Choice::Skip)).button(tr("Kitömörítés"), "suggested-action", clone!(#[weak] e, move || {
                    if let Ok(mut s) = slot.lock() {
                        *s = e.text().to_string();
                    }
                    ok();
                }));
                d.focus.replace(Some(e.upcast()));
                d
            }
            Question::Error { name, text } => {
                all.set_label(Some(tr("A többi hibás elemet is hagyja ki")));
                Dialog::new(&self.top(), tr("Hiba történt"))
                    .text(&trf("„{0}”: {1}", &[&name, &text]))
                    .add(&all)
                    .button(tr("Leállítás"), "", act(Choice::Cancel))
                    .button(tr("Kihagyás"), "", act(Choice::Skip))
                    .button(tr("Újra"), "suggested-action", act(Choice::Retry))
            }
        };
        // Az ablak bezárása = leállítás. Ha már volt válasz, ez hatástalan.
        d.win.connect_close_request(clone!(#[strong] send, move |_| { send(Choice::Cancel); glib::Propagation::Proceed }));
        d.show();
    }

    fn show_progress(self: &Rc<Self>) {
        let Some((kind, src, dest)) = self.job.borrow_mut().as_mut().and_then(|j| {
            j.shown = true;
            j.dlg.is_none().then(|| (j.job.kind, j.job.sources.clone(), j.job.dest.clone()))
        }) else { return };
        let title = match kind { Kind::Copy => tr("Másolás folyamatban"), Kind::Move => tr("Áthelyezés folyamatban"), Kind::Restore => tr("Visszaállítás folyamatban"), Kind::Extract => tr("Kitömörítés folyamatban"), Kind::Compress => tr("Betömörítés folyamatban"), _ => tr("Törlés folyamatban") };
        let note = match dest { Some(d) => format!("{} → {}", Self::what(&src), gio::File::for_uri(&d).parse_name()), None => Self::what(&src) };
        let file = gtk::Label::builder().xalign(0.0).ellipsize(gtk::pango::EllipsizeMode::Middle).max_width_chars(50).css_classes(["dim"]).build();
        let bar = gtk::ProgressBar::new();
        let (left, right) = (gtk::Label::builder().xalign(0.0).hexpand(true).build(), gtk::Label::builder().css_classes(["dim"]).build());
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        row.append(&left);
        row.append(&right);
        let d = Dialog::new(&self.win, title).text(&note).add(&file).add(&bar).add(&row);
        let (d, _) = d.raw(tr("Megszakítás"), "", clone!(#[weak(rename_to = ui)] self, move || { if let Some(j) = ui.job.borrow().as_ref() { j.ctl.stop() }; }));
        let paused = self.job.borrow().as_ref().is_some_and(|j| j.ctl.paused.load(Ordering::SeqCst));
        let slot: Rc<glib::WeakRef<gtk::Button>> = Rc::default();
        let (d, b) = d.raw(if paused { tr("Folytatás") } else { tr("Szünet") }, "", clone!(#[weak(rename_to = ui)] self, #[strong] slot, move || {
            if let (Some(j), Some(b)) = (ui.job.borrow().as_ref(), slot.upgrade()) {
                let now = !j.ctl.paused.load(Ordering::SeqCst);
                j.ctl.paused.store(now, Ordering::SeqCst);
                b.set_label(if now { tr("Folytatás") } else { tr("Szünet") });
            }
            ui.draw_progress();
        }));
        slot.set(Some(&b));
        let d = d.button(tr("Háttérbe"), "suggested-action", || {});
        d.win.connect_close_request(clone!(#[weak(rename_to = ui)] self, #[upgrade_or] glib::Propagation::Proceed, move |_| {
            if let Some(j) = ui.job.borrow_mut().as_mut() {
                j.dlg = None;
            }
            ui.draw_progress();
            glib::Propagation::Proceed
        }));
        let win = d.show();
        if let Some(j) = self.job.borrow_mut().as_mut() {
            j.dlg = Some(ProgressBox { win, bar, file, left, right });
        }
        self.draw_progress();
    }

    fn draw_progress(&self) {
        let b = self.job.borrow();
        let Some(j) = b.as_ref() else { return };
        let (p, wait) = (&j.last, self.queue.borrow().len());
        let frac = if p.total > 0 { p.done as f64 / p.total as f64 } else if p.files_total > 0 { p.files_done as f64 / p.files_total as f64 } else { 0.0 }.min(1.0);
        let pct = (frac * 100.0).floor();
        let paused = j.ctl.paused.load(Ordering::SeqCst);
        self.b_op.set_visible(j.shown && j.dlg.is_none());
        let verb = match j.job.kind { Kind::Copy => tr("Másolás"), Kind::Move => tr("Áthelyezés"), Kind::Restore => tr("Visszaállítás"), Kind::Extract => tr("Kitömörítés"), Kind::Compress => tr("Betömörítés"), _ => tr("Törlés") };
        self.b_op.set_label(&format!("{verb} {pct}%{}", if wait > 0 { format!(" (+{wait})") } else { String::new() }));
        let Some(d) = &j.dlg else { return };
        d.bar.set_fraction(frac);
        d.file.set_text(&p.current);
        d.left.set_text(&if paused {
            trf("{0}%, szünetel", &[&pct])
        } else if p.total > 0 {
            format!("{pct}%  ({} / {})", size(p.done), size(p.total))
        } else {
            trf("{0} / {1} elem", &[&p.files_done, &p.files_total])
        });
        let eta = if j.rate > 1.0 && j.active > 1.0 && !paused {
            let s = ((p.total - p.done.min(p.total)) as f64 / j.rate).ceil() as u64;
            let t = if s >= 90 { trf("{0} perc", &[&s.div_ceil(60)]) } else { trf("{0} mp", &[&s]) };
            trf("{0}/s, még {1}", &[&size(j.rate as u64), &t])
        } else {
            String::new()
        };
        d.right.set_text(&if wait > 0 { trf("{0}  sorban: {1}", &[&eta, &wait]) } else { eta });
    }

    fn close(self: &Rc<Self>) -> glib::Propagation {
        self.save();
        if self.job.borrow().is_none() {
            return glib::Propagation::Proceed;
        }
        Dialog::new(&self.top(), tr("Még fut egy művelet"))
            .text(tr("Ha most kilépsz, a művelet leáll. A már átmásolt fájlok megmaradnak, félkész fájl nem marad."))
            .button(tr("Leállítás és kilépés"), "", clone!(#[weak(rename_to = ui)] self, move || {
                ui.quitting.set(true);
                ui.queue.borrow_mut().clear();
                let running = ui.job.borrow().as_ref().map(|j| j.ctl.stop()).is_some();
                // Elnémult meghajtón a művelet nem tud leállni; a kilépést ez ne akadályozza.
                crate::slow::after(8, clone!(#[weak] ui, move || ui.win.destroy()));
                if !running {
                    ui.win.destroy();
                }
            }))
            .button(tr("Maradok"), "suggested-action", || {})
            .show();
        glib::Propagation::Stop
    }
}

fn settings_menu() -> gio::Menu {
    let m = gio::Menu::new();
    for items in [
        &[(tr("Hálózati meghajtó…"), "win.halozat"), (tr("Átvétel a Thunarból…"), "win.thunar")][..],
        &[(tr("Oldalsáv"), "win.oldalsav"), (tr("Rejtett fájlok"), "win.rejtett")],
        &[(tr("Gyorsgombok"), "win.gombok"), (tr("A Carin névjegye"), "win.nevjegy")],
    ] {
        let s = gio::Menu::new();
        items.iter().for_each(|(t, a)| s.append(Some(t), Some(a)));
        m.append_section(None, &s);
    }
    m
}

pub fn bad_name(t: &str) -> Option<&'static str> {
    match t {
        "" => Some(tr("A név nem lehet üres.")),
        "." | ".." => Some(tr("Ez a név nem használható.")),
        _ if t.contains('/') => Some(tr("A névben nem lehet / jel.")),
        _ => None,
    }
}

