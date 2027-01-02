//! Fájlok áthúzása egérrel: panelek között, mappára, az oldalsávra és más programokkal.
//!
//! Alapból azonos meghajtón áthelyez, másik meghajtóra másol, ahogy a Thunar is.
//! A Ctrl mindig másol, a Shift mindig áthelyez.
use crate::ops::{Job, Kind};
use crate::pane::{target, Pane};
use crate::ui::Ui;
use crate::util::*;
use gtk::{gdk, gio, glib, glib::clone, prelude::*};
use std::os::unix::fs::MetadataExt;
use std::rc::Rc;

/// Hol van ez a mappa: helyben a meghajtó azonosítója, hálózaton a kiszolgáló és a megosztás.
fn place(f: &gio::File) -> String {
    // Húzás közben minden mozdulatnál lefut, ezért hálózati meghajtóhoz nem nyúlhat.
    if let Some(m) = crate::slow::mount_of(f) {
        return m.display().to_string();
    }
    match f.path().filter(|_| f.is_native()) {
        Some(p) => std::fs::metadata(p).map(|m| m.dev().to_string()).unwrap_or_default(),
        None => f.uri().split('/').take(4).collect::<Vec<_>>().join("/"),
    }
}

/// Mit jelentsen az elengedés?
fn choose(ctrl: bool, shift: bool, same: bool, can: gdk::DragAction) -> gdk::DragAction {
    let want = if ctrl || (!shift && !same) { gdk::DragAction::COPY } else { gdk::DragAction::MOVE };
    if can.contains(want) {
        want
    } else if can.contains(gdk::DragAction::COPY) {
        gdk::DragAction::COPY
    } else {
        can & gdk::DragAction::MOVE
    }
}

/// A mappa, amelyen a húzott elemek épp vannak, ha mind egy helyről jön.
fn is_home(dest: &gio::File, uris: &[String]) -> bool {
    uris.iter().all(|u| gio::File::for_uri(u).parent().is_some_and(|p| p.equal(dest)))
}

impl Ui {
    fn action_for(&self, t: &gtk::DropTarget, dest: &gio::File) -> gdk::DragAction {
        let can = t.current_drop().map_or(gdk::DragAction::COPY, |d| d.actions());
        let keys = WidgetExt::display(&self.win).default_seat().and_then(|s| s.keyboard()).map_or(gdk::ModifierType::empty(), |k| k.modifier_state());
        let drag = self.drag.borrow();
        // Más programból érkező fájlnál a másolás a biztonságos alap.
        let same = match drag.as_ref() {
            Some((from, _)) => is_trash(dest) || is_trash(from) || place(from) == place(dest),
            None => false,
        };
        choose(keys.contains(gdk::ModifierType::CONTROL_MASK), keys.contains(gdk::ModifierType::SHIFT_MASK), same, can)
    }

    /// Lehet-e ide ejteni azt, amit épp húznak?
    fn fits(&self, dest: &gio::File) -> bool {
        match self.drag.borrow().as_ref() {
            Some((_, uris)) => {
                // Mappa önmagára, vagy fájl a saját mappájára húzva nem jelent semmit. Kukából kukába sem.
                !uris.iter().any(|u| gio::File::for_uri(u).equal(dest)) && !(is_trash(dest) && uris.iter().all(|u| u.starts_with("trash:")))
            }
            None => true,
        }
    }

    fn dropped(self: &Rc<Self>, dest: &gio::File, files: &gdk::FileList, act: gdk::DragAction) -> bool {
        let uris: Vec<String> = files.files().iter().map(|f| f.uri().to_string()).collect();
        if uris.is_empty() || !self.fits(dest) {
            return false;
        }
        let job = if is_trash(dest) {
            Job { kind: Kind::Trash, sources: uris, dest: None }
        } else {
            let kind = if act == gdk::DragAction::MOVE { Kind::Move } else { Kind::Copy };
            if kind == Kind::Move && is_home(dest, &uris) {
                return false;
            }
            Job { kind, sources: uris, dest: Some(dest.uri().into()) }
        };
        self.enqueue(job);
        true
    }

    /// Bármely elemet ejtési céllá tesz. A `dest` megmondja, épp melyik mappát jelenti.
    pub fn drop_on(self: &Rc<Self>, w: &impl IsA<gtk::Widget>, dest: impl Fn() -> Option<gio::File> + 'static) {
        let t = gtk::DropTarget::new(gdk::FileList::static_type(), gdk::DragAction::COPY | gdk::DragAction::MOVE);
        let dest = Rc::new(dest);
        t.connect_accept(clone!(#[weak(rename_to = ui)] self, #[strong] dest, #[upgrade_or] false, move |_, d| {
            d.formats().contains_type(gdk::FileList::static_type()) && dest().is_some_and(|f| ui.fits(&f))
        }));
        let act = clone!(#[weak(rename_to = ui)] self, #[strong] dest, #[upgrade_or] gdk::DragAction::empty(), move |t: &gtk::DropTarget| dest().map_or(gdk::DragAction::empty(), |f| ui.action_for(t, &f)));
        t.connect_enter({ let act = act.clone(); move |t, _, _| act(t) });
        t.connect_motion({ let act = act.clone(); move |t, _, _| act(t) });
        t.connect_drop(clone!(#[weak(rename_to = ui)] self, #[strong] dest, #[upgrade_or] false, move |t, v, _, _| {
            match (dest(), v.get::<gdk::FileList>()) {
                (Some(f), Ok(l)) => ui.dropped(&f, &l, act(t)),
                _ => false,
            }
        }));
        w.add_controller(t);
    }
}

impl Pane {
    fn rubber(&self, on: bool) {
        self.col.set_enable_rubberband(on);
        self.grid.set_enable_rubberband(on);
    }

    /// Egy sor vagy ikon húzhatóvá tétele. A mappák egyben célpontok is.
    pub fn drag_on(self: &Rc<Self>, w: &impl IsA<gtk::Widget>, li: &gtk::ListItem) {
        let s = gtk::DragSource::builder().actions(gdk::DragAction::COPY | gdk::DragAction::MOVE).build();
        s.connect_prepare(clone!(#[weak(rename_to = me)] self, #[weak] li, #[upgrade_or] None, move |_, _, _| {
            let p = li.position();
            if p == gtk::INVALID_LIST_POSITION {
                return None;
            }
            // Ha a kijelölésen kívülről indul a húzás, csak azt az egy elemet viszi.
            if !me.sel.is_selected(p) {
                me.sel.select_item(p, true);
            }
            // Húzás közben a lista ne kezdjen kijelölőkeretet is rajzolni.
            me.rubber(false);
            let uris = me.uris();
            let files: Vec<gio::File> = uris.iter().map(|u| gio::File::for_uri(u)).collect();
            me.ui().drag.replace(Some((me.dir.borrow().clone(), uris)));
            Some(gdk::ContentProvider::for_value(&gdk::FileList::from_array(&files).to_value()))
        }));
        s.connect_drag_begin(clone!(#[weak(rename_to = me)] self, move |_, d| {
            let sel = me.selected();
            let b = gtk::Box::builder().spacing(8).css_classes(["carin", "background", "dragged"]).build();
            let i = gtk::Image::builder().pixel_size(20).build();
            if let Some(f) = sel.first() {
                crate::pane::set_icon(&i, f);
            }
            b.append(&i);
            let t = if sel.len() == 1 { sel[0].display_name().to_string() } else { crate::i18n::trn("{0} elem", sel.len() as u64) };
            b.append(&gtk::Label::builder().label(t).ellipsize(gtk::pango::EllipsizeMode::Middle).max_width_chars(30).build());
            if let Ok(icon) = gtk::DragIcon::for_drag(d).downcast::<gtk::DragIcon>() {
                icon.set_child(Some(&b));
            }
            // Az ikon ne takarja azt a mappát, amelyre ejteni akarnak.
            d.set_hotspot(-14, -10);
        }));
        s.connect_drag_end(clone!(#[weak(rename_to = me)] self, move |_, _, _| {
            me.ui().drag.replace(None);
            me.rubber(true);
        }));
        w.add_controller(s);
        self.ui().drop_on(w, clone!(#[weak] li, #[upgrade_or] None, move || {
            li.item().and_downcast::<gio::FileInfo>().filter(is_dir).map(|i| target(&i)).filter(|f| !is_trash(f))
        }));
    }

    /// A panel üres része és a fájlok a megnyitott mappát jelentik.
    pub fn drop_here(self: &Rc<Self>) {
        self.ui().drop_on(&self.stack, clone!(#[weak(rename_to = me)] self, #[upgrade_or] None, move || {
            let d = me.dir.borrow().clone();
            // A saját mappájába húzni nem érdemes, kivéve a Ctrl-os másolatot: azt az elengedés dönti el.
            Some(d).filter(|d| !is_trash(d) || d.parent().is_none())
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn muvelet_valasztasa() {
        let (c, m) = (gdk::DragAction::COPY, gdk::DragAction::MOVE);
        assert_eq!(choose(false, false, true, c | m), m);
        assert_eq!(choose(false, false, false, c | m), c);
        assert_eq!(choose(true, false, true, c | m), c);
        assert_eq!(choose(false, true, false, c | m), m);
        // Ha a másik program csak másolást enged, nem helyezünk át.
        assert_eq!(choose(false, true, true, c), c);
        assert_eq!(place(&gio::File::for_uri("smb://nas/a/x")), place(&gio::File::for_uri("smb://nas/a/y/z")));
        assert_ne!(place(&gio::File::for_uri("smb://nas/a/x")), place(&gio::File::for_uri("smb://nas/b/x")));
    }
    #[test]
    fn sajat_mappa() {
        let d = gio::File::for_uri("file:///a");
        assert!(is_home(&d, &["file:///a/x".into(), "file:///a/y".into()]));
        assert!(!is_home(&d, &["file:///a/x".into(), "file:///b/y".into()]));
    }
}
