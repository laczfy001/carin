//! Lapok egypaneles módban. A panel mindig egy lap élő állapotát mutatja, a többi lap állapota itt várakozik.
use crate::i18n::tr;
use crate::pane::State;
use crate::ui::Ui;
use crate::util::*;
use gtk::{gio, glib, glib::clone, prelude::*};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

pub struct Tab {
    page: gtk::Box,
    label: gtk::Label,
    close: gtk::Button,
    state: State,
}

pub struct Tabs {
    pub book: gtk::Notebook,
    list: RefCell<Vec<Tab>>,
    /// Az a lap, amelynek az állapota éppen a panelben él.
    shown: RefCell<Option<gtk::Box>>,
    quiet: Cell<bool>,
}

impl Tabs {
    pub fn new() -> Self {
        let book = gtk::Notebook::builder().scrollable(true).show_border(false).focusable(false).visible(false).build();
        book.add_css_class("tabs");
        // A sáv lekerekített sarkain a lapok se lógjanak túl.
        book.set_overflow(gtk::Overflow::Hidden);
        Self { book, list: RefCell::default(), shown: RefCell::default(), quiet: Cell::new(false) }
    }

    fn index(&self, page: &impl IsA<gtk::Widget>) -> Option<usize> {
        self.list.borrow().iter().position(|t| t.page.upcast_ref::<gtk::Widget>() == page.upcast_ref::<gtk::Widget>())
    }

    fn current(&self) -> Option<usize> {
        self.shown.borrow().as_ref().and_then(|p| self.index(p))
    }

    /// Mentéshez: a helyi mappák címei, és hogy melyik az aktív.
    pub fn saved(&self, live: &gio::File) -> (Vec<String>, i32) {
        let cur = self.current();
        let (mut v, mut at) = (vec![], 0);
        for (n, t) in self.list.borrow().iter().enumerate() {
            let d = if Some(n) == cur { live } else { &t.state.dir };
            // Hálózati lapot nem jegyzünk meg, mert induláskor jelszót kérhetne.
            if d.is_native() {
                if Some(n) == cur {
                    at = v.len() as i32;
                }
                v.push(d.uri().to_string());
            }
        }
        (v, at)
    }
}

/// A felirat akkora helyet kap, amennyi kell neki, de legfeljebb 20 betűnyit.
fn caption(l: &gtk::Label, dir: &gio::File) {
    let t = label(dir);
    l.set_width_chars((t.chars().count() as i32).clamp(6, 20));
    l.set_text(&t);
}

impl Ui {
    pub fn tabs_start(self: &Rc<Self>, dirs: Vec<gio::File>, cur: usize) {
        let b = gtk::Button::builder().icon_name("list-add-symbolic").tooltip_text(tr("Új lap (Ctrl+T)")).focusable(false).css_classes(["flat"]).valign(gtk::Align::Center).build();
        b.connect_clicked(clone!(#[weak(rename_to = ui)] self, move |_| ui.tab_new()));
        self.tabs.book.set_action_widget(&b, gtk::PackType::End);
        self.tabs.quiet.set(true);
        for d in dirs {
            self.tab_insert(State::at(d).with_view(self.pane().view.get()), None);
        }
        let cur = cur.min(self.tabs.list.borrow().len().saturating_sub(1));
        let page = self.tabs.list.borrow().get(cur).map(|t| t.page.clone());
        self.tabs.shown.replace(page);
        self.tabs.book.set_current_page(Some(cur as u32));
        self.tabs.quiet.set(false);
        self.tabs.book.connect_switch_page(clone!(#[weak(rename_to = ui)] self, move |_, page, _| {
            if !ui.tabs.quiet.get() {
                ui.tab_show(page);
            }
        }));
        self.tabs.book.connect_page_reordered(clone!(#[weak(rename_to = ui)] self, move |_, page, to| {
            if let Some(from) = ui.tabs.index(page) {
                let t = ui.tabs.list.borrow_mut().remove(from);
                ui.tabs.list.borrow_mut().insert(to as usize, t);
            }
            ui.save();
        }));
    }

    fn tab_insert(self: &Rc<Self>, state: State, at: Option<u32>) -> gtk::Box {
        let page = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let label = gtk::Label::builder().ellipsize(gtk::pango::EllipsizeMode::Middle).build();
        caption(&label, &state.dir);
        let close = gtk::Button::builder().icon_name("window-close-symbolic").tooltip_text(tr("Lap bezárása (Ctrl+W)")).focusable(false).css_classes(["flat", "tabclose"]).valign(gtk::Align::Center).build();
        let head = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        head.set_tooltip_text(Some(&state.dir.parse_name()));
        head.append(&label);
        head.append(&close);
        close.connect_clicked(clone!(#[weak(rename_to = ui)] self, #[weak] page, move |_| ui.tab_close(&page)));
        let mid = gtk::GestureClick::builder().button(gtk::gdk::BUTTON_MIDDLE).build();
        mid.connect_released(clone!(#[weak(rename_to = ui)] self, #[weak] page, move |_, _, _, _| ui.tab_close(&page)));
        head.add_controller(mid);
        let n = self.tabs.list.borrow().len();
        let at = at.map_or(n, |a| (a as usize).min(n));
        self.tabs.list.borrow_mut().insert(at, Tab { page: page.clone(), label, close, state });
        self.tabs.book.insert_page(&page, Some(&head), Some(at as u32));
        self.tabs.book.set_tab_reorderable(&page, true);
        self.tab_buttons();
        page
    }

    fn tab_buttons(&self) {
        let l = self.tabs.list.borrow();
        l.iter().for_each(|t| t.close.set_visible(l.len() > 1));
    }

    fn tab_show(self: &Rc<Self>, page: &gtk::Widget) {
        let old = self.tabs.current();
        let Some(new) = self.tabs.index(page) else { return };
        if old == Some(new) {
            return;
        }
        let p = self.pane().clone();
        let live = p.state();
        let next = {
            let mut l = self.tabs.list.borrow_mut();
            if let Some(o) = old {
                l[o].state = live;
            }
            self.tabs.shown.replace(Some(l[new].page.clone()));
            l[new].state.clone()
        };
        p.restore(next);
    }

    /// Lapot nyit a megadott mappával, háttérben vagy rögtön odaváltva.
    pub fn tab_open(self: &Rc<Self>, dir: &gio::File, go: bool) {
        if self.is_dual() {
            return;
        }
        let at = self.tabs.current().map(|c| c as u32 + 1);
        let view = self.pane().view.get();
        self.tabs.quiet.set(true);
        let page = self.tab_insert(State::at(dir.clone()).with_view(view), at);
        self.tabs.quiet.set(false);
        if go {
            let n = self.tabs.book.page_num(&page);
            self.tabs.book.set_current_page(n);
            self.pane().focus();
        }
        self.save();
    }

    pub fn tab_new(self: &Rc<Self>) {
        let d = self.pane().dir.borrow().clone();
        self.tab_open(&d, true);
    }

    pub fn tab_close(self: &Rc<Self>, page: &gtk::Box) {
        let Some(n) = self.tabs.index(page).filter(|_| self.tabs.list.borrow().len() > 1) else { return };
        if self.tabs.current() == Some(n) {
            self.tabs.shown.replace(None);
        }
        self.tabs.list.borrow_mut().remove(n);
        // Ha az aktív lap tűnt el, a Notebook átvált a szomszédjára, és az állapota betöltődik.
        self.tabs.book.remove_page(Some(n as u32));
        self.tab_buttons();
        self.save();
    }

    pub fn tab_close_current(self: &Rc<Self>) {
        let p = self.tabs.shown.borrow().clone();
        if let Some(p) = p.filter(|_| !self.is_dual()) {
            self.tab_close(&p);
            self.pane().focus();
        }
    }

    pub fn tab_step(self: &Rc<Self>, by: i32) {
        let n = self.tabs.list.borrow().len() as i32;
        if self.is_dual() || n < 2 {
            return;
        }
        let c = self.tabs.current().unwrap_or(0) as i32;
        self.tabs.book.set_current_page(Some((c + by).rem_euclid(n) as u32));
        self.pane().focus();
    }

    /// A látható lap felirata kövesse a panel mappáját.
    pub fn tab_label(&self) {
        if self.is_dual() {
            return;
        }
        if let Some(n) = self.tabs.current() {
            let d = self.pane().dir.borrow().clone();
            let l = self.tabs.list.borrow();
            caption(&l[n].label, &d);
            if let Some(h) = l[n].label.parent() {
                h.set_tooltip_text(Some(&d.parse_name()));
            }
        }
    }
}
