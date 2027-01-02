//! Oldalsáv: helyek, eszközök, hálózati meghajtók.
use crate::dialogs::{self, Dialog};
use crate::i18n::{tr, trf};
use crate::ui::Ui;
use crate::util::*;
use gtk::{gio, glib, glib::clone, prelude::*};
use std::rc::Rc;

struct Item {
    title: String,
    sub: String,
    icon: &'static str,
    file: Option<gio::File>,
    usage: bool,
    /// Kis gomb a sor végén: ikon, súgó, művelet.
    extra: Option<(&'static str, &'static str, Box<dyn Fn(&Rc<Ui>)>)>,
    act: Option<Box<dyn Fn(&Rc<Ui>)>>,
}

impl Item {
    fn new(title: &str, icon: &'static str, f: &gio::File) -> Self {
        Self { title: title.into(), sub: String::new(), icon, file: Some(f.clone()), usage: false, extra: None, act: None }
    }
}

fn b_tip(bar: &gtk::LevelBar, free: u64, all: u64) {
    bar.set_tooltip_text(Some(&trf("{0} foglalt ebből: {1}", &[&size(all.saturating_sub(free)), &size(all)])));
}

fn proto(uri: &str) -> String {
    uri.split("://").next().unwrap_or("").to_uppercase()
}

fn eject(m: gio::Mount) -> (&'static str, &'static str, Box<dyn Fn(&Rc<Ui>)>) {
    ("media-eject-symbolic", tr("Leválasztás"), Box::new(move |ui| {
        let (m, ui) = (m.clone(), ui.clone());
        glib::spawn_future_local(async move {
            let op = gtk::MountOperation::new(Some(&ui.win));
            let r = if m.can_eject() { m.eject_with_operation_future(gio::MountUnmountFlags::NONE, Some(&op)).await } else { m.unmount_with_operation_future(gio::MountUnmountFlags::NONE, Some(&op)).await };
            if let Err(e) = r {
                if !e.matches(gio::IOErrorEnum::FailedHandled) {
                    ui.error(tr("Nem sikerült a leválasztás"), e.message());
                }
            }
        });
    }))
}

impl Ui {
    pub fn draw_sidebar(self: &Rc<Self>) {
        let b = &self.side;
        let inside = gtk::prelude::GtkWindowExt::focus(&self.win).is_some_and(|w| w.is_ancestor(b));
        while let Some(c) = b.first_child() {
            b.remove(&c);
        }
        self.side_items.borrow_mut().clear();
        self.gauges.borrow_mut().clear();
        let sys = system_net_mounts(&std::fs::read_to_string("/proc/self/mounts").unwrap_or_default());
        let is_sys = |f: &gio::File| f.path().is_some_and(|p| sys.iter().any(|s| s.0 == p));

        let mut v = vec![Item::new(tr("Saját mappa"), "user-home-symbolic", &home())];
        for (d, icon) in [
            (glib::UserDirectory::Documents, "folder-documents-symbolic"),
            (glib::UserDirectory::Pictures, "folder-pictures-symbolic"),
            (glib::UserDirectory::Videos, "folder-videos-symbolic"),
            (glib::UserDirectory::Music, "folder-music-symbolic"),
            (glib::UserDirectory::Downloads, "folder-download-symbolic"),
        ] {
            if let Some(p) = glib::user_special_dir(d).filter(|p| *p != glib::home_dir() && p.is_dir()) {
                let f = gio::File::for_path(p);
                v.push(Item::new(&label(&f), icon, &f));
            }
        }
        v.push(Item::new(tr("Kuka"), "user-trash-symbolic", &gio::File::for_uri("trash:///")));
        self.section(tr("Helyek"), v);

        let mounts = self.monitor.mounts();
        let remote = |m: &gio::Mount| !m.root().is_native();
        let mut v = vec![Item { usage: true, ..Item::new(tr("Rendszerlemez"), "drive-harddisk-symbolic", &gio::File::for_path("/")) }];
        for m in mounts.iter().filter(|m| !m.is_shadowed() && !remote(m) && !is_sys(&m.root())) {
            v.push(Item { usage: true, extra: m.can_unmount().then(|| eject(m.clone())), ..Item::new(&m.name(), "drive-removable-media-symbolic", &m.root()) });
        }
        for vol in self.monitor.volumes().into_iter().filter(|x| x.get_mount().is_none()) {
            // A hálózati fstab-sorok a Hálózat alatt szerepelnek.
            if vol.identifier("unix-device").is_some_and(|d| d.starts_with("//") || d.contains(":/")) {
                continue;
            }
            let vol2 = vol.clone();
            v.push(Item {
                title: vol.name().into(), sub: tr("nincs csatolva").into(), icon: "drive-removable-media-symbolic", file: None, usage: false, extra: None,
                act: Some(Box::new(move |ui| {
                    let (vol, ui) = (vol2.clone(), ui.clone());
                    glib::spawn_future_local(async move {
                        let op = gtk::MountOperation::new(Some(&ui.win));
                        match vol.mount_future(gio::MountMountFlags::NONE, Some(&op)).await {
                            Ok(()) => if let Some(m) = vol.get_mount() { ui.pane().go(&m.root()) },
                            Err(e) if e.matches(gio::IOErrorEnum::FailedHandled) => {}
                            Err(e) => ui.error(tr("Nem sikerült a csatolás"), e.message()),
                        }
                    });
                })),
            });
        }
        self.section(tr("Eszközök"), v);

        let mut v: Vec<Item> = vec![];
        let mut known: Vec<gio::File> = vec![];
        let saved = places();
        for m in mounts.iter().filter(|m| remote(m)) {
            let r = m.root();
            let name = saved.iter().find(|p| gio::File::for_uri(&p.uri).equal(&r)).map(|p| p.name.clone()).unwrap_or_else(|| m.name().into());
            v.push(Item { usage: true, sub: trf("{0}, csatolva", &[&proto(&r.uri())]), extra: m.can_unmount().then(|| eject(m.clone())), ..Item::new(&name, "network-server-symbolic", &r) });
            known.push(r);
        }
        for (p, kind) in &sys {
            let f = gio::File::for_path(p);
            let dir = p.clone();
            v.push(Item {
                usage: true, sub: trf("{0}, csatolva", &[kind]),
                extra: Some(("media-eject-symbolic", tr("Leválasztás"), Box::new(move |ui| ui.system_mount("umount", dir.clone(), true)))),
                ..Item::new(&label(&f), "network-server-symbolic", &f)
            });
        }
        // Az fstabban felvett, de éppen nem csatolt CIFS-, NFS- és egyéb megosztások.
        for e in fstab_net(&std::fs::read_to_string("/etc/fstab").unwrap_or_default()) {
            if sys.iter().any(|s| s.0 == e.dir) {
                continue;
            }
            let (dir, user) = (e.dir.clone(), e.user);
            v.push(Item {
                title: label(&gio::File::for_path(&e.dir)), sub: trf("{0}, nincs csatolva", &[&e.kind]), icon: "network-server-symbolic", file: None, usage: false, extra: None,
                act: Some(Box::new(move |ui| ui.system_mount("mount", dir.clone(), user))),
            });
        }
        for p in saved {
            let f = gio::File::for_uri(&p.uri);
            if known.iter().any(|k| k.equal(&f)) {
                continue;
            }
            // Csatolt megosztáson belüli könyvjelző is számít elérhetőnek.
            let on = known.iter().any(|k| f.has_prefix(k));
            let uri = p.uri.clone();
            v.push(Item {
                usage: on,
                sub: if on { trf("{0}, csatolva", &[&proto(&p.uri)]) } else { trf("{0}, nincs csatolva", &[&proto(&p.uri)]) },
                extra: Some(("window-close-symbolic", tr("Eltávolítás a listából"), Box::new(move |ui| {
                    save_places(&places().into_iter().filter(|q| q.uri != uri).collect::<Vec<_>>());
                    ui.draw_sidebar();
                }))),
                ..Item::new(&p.name, "network-server-symbolic", &f)
            });
            known.push(f);
        }
        for (name, uri) in self.found.borrow().iter() {
            let f = gio::File::for_uri(uri);
            if !known.iter().any(|k| k.equal(&f)) {
                v.push(Item { sub: trf("{0}, a hálózaton", &[&proto(uri)]), ..Item::new(name, "network-workgroup-symbolic", &f) });
            }
        }
        if v.is_empty() {
            self.section(tr("Hálózat"), v);
            let l = dialogs::text(tr("Még nincs hálózati meghajtó. A Beállítások menüben vehetsz fel."));
            l.set_css_classes(&["dim", "small"]);
            l.set_max_width_chars(20);
            l.set_margin_start(8);
            b.append(&l);
        } else {
            self.section(tr("Hálózat"), v);
        }
        self.mark_sidebar();
        // Az újrarajzolt gombokkal a billentyűzet is elveszne.
        if inside {
            self.pane().focus();
        }
    }

    fn section(self: &Rc<Self>, title: &str, items: Vec<Item>) {
        self.side.append(&gtk::Label::builder().label(title).xalign(0.0).css_classes(["section"]).build());
        for it in items {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            let h = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            h.append(&gtk::Image::from_icon_name(it.icon));
            let col = gtk::Box::builder().orientation(gtk::Orientation::Vertical).valign(gtk::Align::Center).hexpand(true).build();
            col.append(&gtk::Label::builder().label(&it.title).xalign(0.0).ellipsize(gtk::pango::EllipsizeMode::End).build());
            let sub = gtk::Label::builder().label(&it.sub).xalign(0.0).ellipsize(gtk::pango::EllipsizeMode::End).css_classes(["dim", "small"]).visible(!it.sub.is_empty()).build();
            col.append(&sub);
            h.append(&col);
            let b = gtk::Button::builder().child(&h).hexpand(true).focus_on_click(false).css_classes(["flat"]).tooltip_text(it.file.as_ref().map(|f| f.parse_name().to_string()).unwrap_or(it.title.clone())).build();
            if let (true, Some(f)) = (it.usage, &it.file) {
                let bar = gtk::LevelBar::builder().visible(false).margin_top(3).build();
                for o in ["low", "high", "full"] {
                    bar.remove_offset_value(Some(o));
                }
                col.append(&bar);
                let (f, kind) = (f.clone(), it.sub.split(',').next().unwrap_or("").to_string());
                let show = clone!(#[weak] sub, #[weak] bar, move |free: u64, all: u64| {
                    let t = trf("{0} szabad", &[&size(free)]);
                    sub.set_text(&if kind.is_empty() { t } else { format!("{kind}, {t}") });
                    sub.set_visible(true);
                    bar.set_value(1.0 - free as f64 / all as f64);
                    bar.set_visible(true);
                    b_tip(&bar, free, all);
                });
                // A legutóbbi érték rögtön látszik, a friss a lekérdezés után.
                let known = self.usage.borrow().get(f.uri().as_str()).copied();
                if let Some((free, all)) = known {
                    show(free, all);
                }
                let show = Rc::new(show);
                let ask: Rc<dyn Fn()> = Rc::new(clone!(#[weak(rename_to = ui)] self, move || {
                    let (f, show) = (f.clone(), show.clone());
                    glib::spawn_future_local(clone!(#[weak] ui, async move {
                        let Ok(i) = f.query_filesystem_info_future("filesystem::free,filesystem::size", glib::Priority::LOW).await else { return };
                        let (free, all) = (i.attribute_uint64("filesystem::free"), i.attribute_uint64("filesystem::size"));
                        if all > 0 {
                            ui.usage.borrow_mut().insert(f.uri().into(), (free, all));
                            show(free, all);
                        }
                    }));
                }));
                ask();
                self.gauges.borrow_mut().push(ask);
            }
            let (file, act) = (it.file.clone(), it.act);
            b.connect_clicked(clone!(#[weak(rename_to = ui)] self, move |_| {
                if let Some(a) = &act {
                    a(&ui);
                } else if let Some(f) = &file {
                    ui.pane().go(f);
                    ui.pane().focus();
                }
            }));
            row.append(&b);
            if let Some(f) = it.file {
                let m = gtk::GestureClick::builder().button(gtk::gdk::BUTTON_MIDDLE).build();
                m.connect_released(clone!(#[weak(rename_to = ui)] self, #[strong] f, move |_, _, _, _| ui.tab_open(&f, false)));
                b.add_controller(m);
                // Csak olyan helyre lehet húzni, amely most is elérhető.
                if it.usage || f.is_native() || is_trash(&f) {
                    self.drop_on(&b, clone!(#[strong] f, move || Some(f.clone())));
                }
                self.side_items.borrow_mut().push((f, b));
            }
            if let Some((icon, tip, f)) = it.extra {
                let x = gtk::Button::builder().icon_name(icon).tooltip_text(tip).valign(gtk::Align::Center).focus_on_click(false).css_classes(["flat"]).build();
                x.connect_clicked(clone!(#[weak(rename_to = ui)] self, move |_| f(&ui)));
                row.append(&x);
            }
            self.side.append(&row);
        }
    }

    /// Fájlművelet után a tárhelysávok is frissüljenek.
    pub fn refresh_usage(&self) {
        self.gauges.borrow().iter().for_each(|f| f());
    }

    /// Az fstabból vagy kézzel csatolt megosztásokról nem kapunk jelzést, ezért néha ránézünk a listára.
    pub fn watch_mounts(self: &Rc<Self>) {
        let read = || system_net_mounts(&std::fs::read_to_string("/proc/self/mounts").unwrap_or_default());
        let last = std::cell::RefCell::new(read());
        glib::timeout_add_seconds_local(3, clone!(#[weak(rename_to = ui)] self, #[upgrade_or] glib::ControlFlow::Break, move || {
            let now = read();
            if *last.borrow() != now {
                last.replace(now);
                ui.draw_sidebar();
            }
            glib::ControlFlow::Continue
        }));
    }

    /// Rendszerszintű csatolás vagy leválasztás. Ha a jogosultság kevés, a pkexec kéri a rendszergazdai jelszót.
    fn system_mount(self: &Rc<Self>, cmd: &'static str, dir: std::path::PathBuf, user: bool) {
        let ui = self.clone();
        glib::spawn_future_local(async move {
            let f = gio::File::for_path(&dir);
            if cmd == "umount" {
                ui.leave(&f);
            }
            let run = |args: Vec<std::ffi::OsString>| async move {
                let a: Vec<&std::ffi::OsStr> = args.iter().map(|s| s.as_os_str()).collect();
                let p = gio::Subprocess::newv(&a, gio::SubprocessFlags::STDOUT_SILENCE | gio::SubprocessFlags::STDERR_PIPE).map_err(|e| e.message().to_string())?;
                let (_, err) = p.communicate_utf8_future(None).await.map_err(|e| e.message().to_string())?;
                if p.is_successful() { Ok(()) } else { Err(err.map(|e| e.trim().to_string()).unwrap_or_default()) }
            };
            let mut r = if user { run(vec![cmd.into(), dir.clone().into()]).await } else { Err(String::new()) };
            if r.is_err() && glib::find_program_in_path("pkexec").is_some() {
                if let Err(e) = run(vec!["pkexec".into(), cmd.into(), dir.clone().into()]).await {
                    let first = r.err().filter(|t| !t.is_empty());
                    r = Err(first.unwrap_or(e));
                } else {
                    r = Ok(());
                }
            }
            match r {
                Ok(()) => {
                    ui.draw_sidebar();
                    if cmd == "mount" {
                        ui.pane().go(&f);
                    }
                }
                Err(e) => ui.error(if cmd == "mount" { tr("Nem sikerült a csatolás") } else { tr("Nem sikerült a leválasztás") }, if e.is_empty() { tr("Ehhez rendszergazdai jog kell. Csatold parancssorból, vagy add az fstab sorához a „users” beállítást.") } else { &e }),
            }
        });
    }

    /// A megadott helyen álló paneleket hazaviszi, hogy le lehessen választani.
    pub fn leave(self: &Rc<Self>, root: &gio::File) {
        for p in &self.panes {
            let d = p.dir.borrow().clone();
            if d.equal(root) || d.has_prefix(root) {
                p.go(&home());
            }
        }
    }

    pub fn mark_sidebar(&self) {
        let d = self.pane().dir.borrow().clone();
        for (f, b) in self.side_items.borrow().iter() {
            if f.equal(&d) { b.add_css_class("current") } else { b.remove_css_class("current") }
        }
    }

    /// A helyi hálózat felderítése a gvfs segítségével (SMB és mDNS).
    pub fn discover(self: &Rc<Self>) {
        glib::spawn_future_local(clone!(#[weak(rename_to = ui)] self, async move {
            let net = gio::File::for_uri("network:///");
            let Ok(en) = net.enumerate_children_future("standard::display-name,standard::target-uri", gio::FileQueryInfoFlags::NONE, glib::Priority::LOW).await else { return };
            let mut v = vec![];
            while let Ok(l) = en.next_files_future(32, glib::Priority::LOW).await {
                if l.is_empty() {
                    break;
                }
                for i in l {
                    if let Some(u) = i.attribute_string("standard::target-uri") {
                        // Az „smb:///” maga a tallózó, nem meghajtó.
                        if !u.ends_with(":///") {
                            v.push((i.display_name().to_string(), u.to_string()));
                        }
                    }
                }
            }
            if *ui.found.borrow() != v {
                ui.found.replace(v);
                ui.draw_sidebar();
            }
        }));
    }

    /// Csatlakoztatja a címhez tartozó megosztást. A jelszót a rendszer kulcstartójából veszi, vagy bekéri.
    pub fn mount(self: &Rc<Self>, f: &gio::File, cb: impl FnOnce(Result<(), String>) + 'static) {
        let (ui, f) = (self.clone(), f.clone());
        glib::spawn_future_local(async move {
            let op = gtk::MountOperation::new(Some(&ui.win));
            let r = f.mount_enclosing_volume_future(gio::MountMountFlags::NONE, Some(&op)).await;
            cb(match r {
                Ok(()) => Ok(()),
                Err(e) if e.matches(gio::IOErrorEnum::AlreadyMounted) => Ok(()),
                Err(e) if e.matches(gio::IOErrorEnum::FailedHandled) => Err(tr("A csatlakozás megszakítva.").into()),
                Err(e) if e.matches(gio::IOErrorEnum::NotSupported) => Err(tr("Ez a hálózati típus nem érhető el.\nTelepítsd a gvfs-backends (Arch, Fedora: gvfs-smb) csomagot, majd jelentkezz be újra.").into()),
                Err(e) => Err(trf("Nem sikerült csatlakozni.\n{0}", &[&e.message()])),
            });
        });
    }

    /// Mi hiányzik ahhoz, hogy a hálózat és a mentett jelszavak működjenek? (dwm és i3 alatt gyakori)
    fn missing(&self) -> Option<String> {
        if !gio::Vfs::default().supported_uri_schemes().iter().any(|s| s == "smb") {
            return Some(tr("Az SMB-megosztásokhoz telepítsd a gvfs-backends (Arch, Fedora: gvfs-smb) csomagot, és ellenőrizd, hogy fut a D-Bus munkamenet.").into());
        }
        (!self.keyring.get()).then(|| tr("Nem fut kulcstartó, ezért a mentett jelszavak most nem érhetők el. Telepítsd a gnome-keyring csomagot, és indítsd el bejelentkezéskor.").into())
    }

    pub fn check_keyring(self: &Rc<Self>) {
        glib::spawn_future_local(clone!(#[weak(rename_to = ui)] self, async move {
            let Ok(bus) = gio::bus_get_future(gio::BusType::Session).await else { return };
            for m in ["ListNames", "ListActivatableNames"] {
                let r = bus.call_future(Some("org.freedesktop.DBus"), "/org/freedesktop/DBus", "org.freedesktop.DBus", m, None, None, gio::DBusCallFlags::NONE, 3000).await;
                if let Some((v,)) = r.ok().and_then(|v| v.get::<(Vec<String>,)>()) {
                    if v.iter().any(|n| n == "org.freedesktop.secrets") {
                        ui.keyring.set(true);
                    }
                }
            }
        }));
    }

    fn warn_card(&self, d: Dialog) -> Dialog {
        match self.missing() {
            Some(t) => {
                let l = dialogs::text(&t);
                l.set_css_classes(&["card", "newer"]);
                d.add(&l)
            }
            None => d,
        }
    }

    pub fn ask_connect(self: &Rc<Self>) {
        let d = self.warn_card(Dialog::new(&self.win, tr("Hálózati meghajtó csatlakoztatása")));
        let g = gtk::Grid::builder().row_spacing(8).column_spacing(12).build();
        let uri = gtk::Entry::builder().placeholder_text(tr("smb://szerver/megosztás")).hexpand(true).activates_default(true).build();
        let name = gtk::Entry::builder().placeholder_text(tr("például NAS média")).activates_default(true).build();
        for (n, (t, e)) in [(tr("Cím"), &uri), (tr("Név"), &name)].into_iter().enumerate() {
            g.attach(&gtk::Label::builder().label(t).xalign(0.0).build(), 0, n as i32, 1, 1);
            g.attach(e, 1, n as i32, 1, 1);
        }
        let keep = gtk::CheckButton::builder().label(tr("Maradjon az oldalsávban")).active(true).build();
        let err = dialogs::text(tr("Használható például: smb://, sftp://, cifs://, nfs://, dav://, ftp://. A jelszót a következő ablakban kérjük."));
        err.add_css_class("dim");
        let d = d.add(&g).add(&keep).add(&err).button(tr("Mégse"), "", || {});
        let win = d.win.clone();
        let (d, _) = d.raw(tr("Csatlakozás"), "suggested-action", clone!(#[weak(rename_to = ui)] self, #[weak] uri, #[weak] win, #[weak] err, move || {
            let line = format!("{} {}", address(&uri.text()).unwrap_or_default(), name.text().trim());
            let Some(p) = parse_places(&line).into_iter().next().filter(|p| p.uri.split("://").nth(1).is_some_and(|r| !r.trim_matches('/').is_empty())) else {
                err.set_css_classes(&["error"]);
                err.set_text(tr("Ez nem érvényes hálózati cím. Így kezdődjön: smb://szerver/…"));
                return;
            };
            if keep.is_active() {
                let mut v = places();
                v.retain(|q| q.uri != p.uri);
                v.push(p.clone());
                save_places(&v);
                ui.draw_sidebar();
            }
            win.close();
            ui.pane().go(&gio::File::for_uri(&p.uri));
        }));
        d.show();
        uri.grab_focus();
    }

    pub fn ask_thunar(self: &Rc<Self>) {
        let have = places();
        let all = thunar_places();
        let new: Vec<Place> = all.iter().filter(|p| !have.iter().any(|q| q.uri == p.uri)).cloned().collect();
        let d = Dialog::new(&self.win, tr("Átvétel a Thunarból"));
        if new.is_empty() {
            let t = if all.is_empty() { tr("A Thunar könyvjelzői között nincs hálózati meghajtó. Csak azt tudjuk átvenni, amit a Thunar oldalsávjára is felvettél.") } else { tr("A Thunar összes hálózati meghajtója szerepel már az oldalsávban.") };
            d.text(t).button(tr("Rendben"), "suggested-action", || {}).show();
            return;
        }
        let d = self.warn_card(d.text(tr("Ezeket a hálózati meghajtókat találtuk a Thunar könyvjelzői között. A tartósan elmentett jelszavakat a rendszer közös kulcstartójából használjuk, nem másoljuk máshová.")));
        let list = gtk::Box::new(gtk::Orientation::Vertical, 8);
        list.add_css_class("card");
        let checks: Vec<(gtk::CheckButton, Place)> = new
            .into_iter()
            .map(|p| {
                let b = gtk::Box::new(gtk::Orientation::Vertical, 0);
                b.append(&gtk::Label::builder().label(&p.name).xalign(0.0).attributes(&crate::pane::bold()).build());
                b.append(&gtk::Label::builder().label(&p.uri).xalign(0.0).ellipsize(gtk::pango::EllipsizeMode::Middle).css_classes(["mono", "dim"]).build());
                let c = gtk::CheckButton::builder().child(&b).active(true).build();
                list.append(&c);
                (c, p)
            })
            .collect();
        let sc = gtk::ScrolledWindow::builder().child(&list).propagate_natural_height(true).max_content_height(320).hscrollbar_policy(gtk::PolicyType::Never).build();
        d.add(&sc)
            .button(tr("Mégse"), "", || {})
            .button(tr("Átvétel"), "suggested-action", clone!(#[weak(rename_to = ui)] self, move || {
                let mut v = places();
                v.extend(checks.iter().filter(|(c, _)| c.is_active()).map(|(_, p)| p.clone()));
                save_places(&v);
                ui.draw_sidebar();
            }))
            .show();
    }
}
