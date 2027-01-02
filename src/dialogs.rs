//! Felugró ablakok. Nem méretezhető, modális párbeszédek: az i3 és a dwm is lebegteti őket.
use crate::i18n::tr;
use gtk::{gdk, glib, glib::clone, prelude::*};
use std::cell::Cell;
use std::rc::Rc;

pub struct Dialog {
    pub win: gtk::Window,
    pub body: gtk::Box,
    buttons: gtk::Box,
    /// Megnyitáskor ez kapja a billentyűzetet, különben az alapértelmezett gomb.
    pub focus: std::cell::RefCell<Option<gtk::Widget>>,
}

pub fn text(t: &str) -> gtk::Label {
    gtk::Label::builder().label(t).xalign(0.0).wrap(true).wrap_mode(gtk::pango::WrapMode::WordChar).max_width_chars(56).build()
}

impl Dialog {
    pub fn new(parent: &impl IsA<gtk::Window>, title: &str) -> Self {
        let win = gtk::Window::builder().title(title).transient_for(parent).modal(true).resizable(false).destroy_with_parent(true).css_classes(["background", "carin"]).build();
        let all = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(14).margin_top(20).margin_bottom(18).margin_start(22).margin_end(22).width_request(440).build();
        let t = text(title);
        t.add_css_class("title");
        all.append(&t);
        let body = gtk::Box::new(gtk::Orientation::Vertical, 12);
        all.append(&body);
        let buttons = gtk::Box::builder().spacing(8).halign(gtk::Align::End).build();
        all.append(&buttons);
        win.set_child(Some(&all));
        let k = gtk::EventControllerKey::new();
        k.connect_key_pressed(clone!(#[weak] win, #[upgrade_or] glib::Propagation::Proceed, move |_, key, _, _| {
            if key == gdk::Key::Escape {
                win.close();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        }));
        win.add_controller(k);
        Self { win, body, buttons, focus: Default::default() }
    }

    pub fn text(self, t: &str) -> Self {
        self.body.append(&text(t));
        self
    }

    pub fn add(self, w: &impl IsA<gtk::Widget>) -> Self {
        self.body.append(w);
        self
    }

    /// Gomb, ami bezárja az ablakot, majd elvégzi a dolgát.
    pub fn button(self, label: &str, class: &str, f: impl Fn() + 'static) -> Self {
        let win = self.win.clone();
        self.raw(label, class, clone!(#[weak] win, move || {
            f();
            win.close();
        })).0
    }

    /// Gomb, ami nem zár be semmit.
    pub fn raw(self, label: &str, class: &str, f: impl Fn() + 'static) -> (Self, gtk::Button) {
        let b = gtk::Button::builder().label(label).build();
        if !class.is_empty() {
            b.add_css_class(class);
        }
        b.connect_clicked(move |_| f());
        self.buttons.append(&b);
        if !class.is_empty() {
            b.set_receives_default(true);
            self.win.set_default_widget(Some(&b));
        }
        (self, b)
    }

    pub fn show(self) -> gtk::Window {
        self.win.present();
        if let Some(b) = self.focus.take().or_else(|| self.win.default_widget()) {
            b.grab_focus();
        }
        self.win
    }
}

/// Szöveges bevitel. A visszahívás hibaszöveget ad, vagy `None`-t, ha rendben van.
pub fn input(parent: &gtk::ApplicationWindow, title: &str, note: &str, value: &str, ok: &str, check: impl Fn(String, Rc<dyn Fn(Result<(), String>)>) + 'static) -> gtk::Entry {
    let e = gtk::Entry::builder().text(value).activates_default(true).build();
    let err = text("");
    err.add_css_class("error");
    err.set_visible(false);
    let d = Dialog::new(parent, title);
    let d = if note.is_empty() { d } else { d.text(note) };
    let d = d.add(&e).add(&err).button(tr("Mégse"), "", || {});
    let win = d.win.clone();
    // Amíg az előző válasz nem jött meg, egy újabb Enter ne indítsa el még egyszer.
    let busy: Rc<Cell<bool>> = Rc::default();
    let done: Rc<dyn Fn(Result<(), String>)> = Rc::new(clone!(#[weak] win, #[weak] err, #[strong] busy, move |r| match r {
        Ok(()) => win.close(),
        Err(t) => {
            busy.set(false);
            err.set_text(&t);
            err.set_visible(true);
        }
    }));
    let (d, _) = d.raw(ok, "suggested-action", clone!(#[weak] e, move || if !busy.replace(true) {
        check(e.text().to_string(), done.clone())
    }));
    d.show();
    e.grab_focus();
    e
}
