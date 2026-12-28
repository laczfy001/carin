//! Megnyitás ezzel: ajánlott programok a menüben, az összes program kereshető listában.
use crate::dialogs::{self, Dialog};
use crate::i18n::{tr, trf};
use crate::ui::Ui;
use crate::util::*;
use gtk::{gio, glib, glib::clone, prelude::*};
use std::cell::RefCell;
use std::rc::Rc;

fn row(app: &gio::AppInfo) -> gtk::Box {
    let b = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    let i = gtk::Image::builder().pixel_size(20).build();
    match app.icon() {
        Some(ic) => i.set_from_gicon(&ic),
        None => i.set_icon_name(Some("application-x-executable")),
    }
    b.append(&i);
    b.append(&gtk::Label::builder().label(app.display_name()).xalign(0.0).hexpand(true).ellipsize(gtk::pango::EllipsizeMode::End).max_width_chars(32).build());
    b
}

impl Ui {
    /// A helyi menü lenyíló része.
    pub fn open_with_menu(self: &Rc<Self>, pop: &gtk::Popover) -> Option<gtk::Box> {
        let sel = self.pane().selected();
        let ct = ctype(sel.first()?);
        let all = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let head = gtk::Box::new(gtk::Orientation::Horizontal, 28);
        head.append(&gtk::Label::builder().label(tr("Megnyitás ezzel")).xalign(0.0).hexpand(true).build());
        let arrow = gtk::Image::from_icon_name("pan-end-symbolic");
        head.append(&arrow);
        let b = gtk::Button::builder().child(&head).css_classes(["flat"]).build();
        all.append(&b);
        let sub = gtk::Box::builder().orientation(gtk::Orientation::Vertical).margin_start(14).visible(false).build();
        all.append(&sub);
        b.connect_clicked(clone!(#[weak] sub, #[weak] arrow, move |_| {
            let on = !sub.is_visible();
            sub.set_visible(on);
            arrow.set_icon_name(Some(if on { "pan-down-symbolic" } else { "pan-end-symbolic" }));
        }));
        let mut apps = gio::AppInfo::recommended_for_type(&ct);
        // Az alapértelmezett program legyen elöl.
        if let Some(d) = gio::AppInfo::default_for_type(&ct, false) {
            apps.retain(|a| !a.equal(&d));
            apps.insert(0, d);
        }
        for a in apps.into_iter().take(7) {
            let i = gtk::Button::builder().child(&row(&a)).css_classes(["flat"]).build();
            i.connect_clicked(clone!(#[weak(rename_to = ui)] self, #[weak] pop, move |_| {
                pop.popdown();
                ui.launch_with(&a);
            }));
            sub.append(&i);
        }
        let more = gtk::Button::builder().child(&gtk::Label::builder().label(tr("Más program…")).xalign(0.0).build()).css_classes(["flat"]).build();
        more.connect_clicked(clone!(#[weak(rename_to = ui)] self, #[weak] pop, move |_| {
            pop.popdown();
            ui.choose_app();
        }));
        sub.append(&more);
        Some(all)
    }

    fn launch_with(self: &Rc<Self>, app: &gio::AppInfo) {
        let uris = self.pane().uris();
        let uris: Vec<&str> = uris.iter().map(|s| s.as_str()).collect();
        let ctx = gtk::prelude::WidgetExt::display(&self.win).app_launch_context();
        if let Err(e) = app.launch_uris(&uris, Some(&ctx)) {
            self.error(tr("Nem nyitható meg"), e.message());
        }
    }

    /// Az összes telepített program, kereséssel. Ami nincs a listában, parancsként is beírható.
    pub fn choose_app(self: &Rc<Self>) {
        let sel = self.pane().selected();
        let Some(first) = sel.first() else { return };
        let ct = ctype(first);
        let mut apps: Vec<gio::AppInfo> = gio::AppInfo::all().into_iter().filter(|a| a.should_show()).collect();
        apps.sort_by_key(|a| a.display_name().to_lowercase());
        apps.dedup_by(|a, b| a.equal(b));
        // Az ehhez a fájltípushoz való programok kerülnek előre.
        let good = gio::AppInfo::all_for_type(&ct);
        apps.sort_by_key(|a| !good.iter().any(|g| g.equal(a)));
        let apps = Rc::new(apps);

        let find = gtk::SearchEntry::builder().placeholder_text(tr("Keresés vagy parancs")).build();
        let list = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::Browse).build();
        for a in apps.iter() {
            let r = row(a);
            r.set_margin_top(4);
            r.set_margin_bottom(4);
            r.set_margin_start(6);
            list.append(&r);
        }
        let none = dialogs::text(tr("Nincs ilyen nevű program. A Megnyitás gomb parancsként futtatja, amit beírtál."));
        none.set_visible(false);
        let scroll = gtk::ScrolledWindow::builder().child(&list).height_request(300).hscrollbar_policy(gtk::PolicyType::Never).css_classes(["card"]).build();
        let desc = gio::content_type_get_description(&ct);
        let always = gtk::CheckButton::builder().label(trf("Mindig ezzel nyissa meg: {0}", &[&desc])).build();

        let what: Rc<RefCell<String>> = Rc::default();
        list.set_filter_func(clone!(#[strong] what, #[strong] apps, move |r| {
            let w = what.borrow();
            let Some(a) = apps.get(r.index() as usize) else { return false };
            w.is_empty() || a.display_name().to_lowercase().contains(w.as_str()) || a.executable().to_string_lossy().to_lowercase().contains(w.as_str())
        }));
        let pick_first = clone!(#[weak] list, #[weak] none, #[weak] scroll, move || {
            let mut i = 0;
            while let Some(r) = list.row_at_index(i) {
                if r.is_child_visible() {
                    break;
                }
                i += 1;
            }
            let r = list.row_at_index(i);
            list.select_row(r.as_ref());
            none.set_visible(r.is_none());
            scroll.set_visible(r.is_some());
        });
        find.connect_search_changed(clone!(#[strong] what, #[weak] list, #[strong] pick_first, move |e| {
            what.replace(e.text().trim().to_lowercase());
            list.invalidate_filter();
            pick_first();
        }));

        let d = Dialog::new(&self.win, tr("Megnyitás ezzel")).add(&find).add(&scroll).add(&none).add(&always).button(tr("Mégse"), "", || {});
        let win = d.win.clone();
        let (d, _) = d.raw(tr("Megnyitás"), "suggested-action", clone!(#[weak(rename_to = ui)] self, #[weak] list, #[weak] find, #[weak] always, #[weak] win, #[strong] apps, #[strong] ct, move || {
            let known = list.selected_row().and_then(|r| apps.get(r.index() as usize).cloned());
            let app = match known {
                Some(a) => a,
                None => {
                    let cmd = find.text().trim().to_string();
                    let exe = glib::shell_parse_argv(&cmd).ok().and_then(|a| a.first().cloned());
                    let Some(exe) = exe.filter(|e| glib::find_program_in_path(e).is_some()) else {
                        ui.error(tr("Nem nyitható meg"), &trf("Nincs ilyen parancs: {0}", &[&cmd]));
                        return;
                    };
                    let name = std::path::PathBuf::from(&exe).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    match gio::AppInfo::create_from_commandline(&cmd, Some(&name), gio::AppInfoCreateFlags::NONE) {
                        Ok(a) => a,
                        Err(e) => {
                            ui.error(tr("Nem nyitható meg"), e.message());
                            return;
                        }
                    }
                }
            };
            if always.is_active() {
                if let Err(e) = app.set_as_default_for_type(&ct) {
                    ui.error(tr("Nem sikerült alapértelmezetté tenni"), e.message());
                }
            }
            win.close();
            ui.launch_with(&app);
        }));
        list.connect_row_activated(clone!(#[weak] win, move |_, _| {
            if let Some(b) = win.default_widget().and_downcast::<gtk::Button>() {
                b.emit_clicked();
            }
        }));
        // A keresőben az Enter is megnyit, a nyilak a listában lépnek.
        find.connect_activate(clone!(#[weak] win, move |_| {
            if let Some(b) = win.default_widget().and_downcast::<gtk::Button>() {
                b.emit_clicked();
            }
        }));
        find.connect_next_match(clone!(#[weak] list, move |_| { list.child_focus(gtk::DirectionType::Down); }));
        d.show();
        pick_first();
        find.grab_focus();
    }
}
