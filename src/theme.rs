//! A rendszer GTK-témájának követése.
//!
//! * Ha a témának van GTK4-es változata, a GTK maga tölti be, mi csak az elrendezést adjuk hozzá.
//! * Ha csak GTK3-as (ilyen sok Xfce-téma), a színeit olvassuk ki, és azokkal rajzolunk.
//! * dwm és i3 alatt nincs beállításkezelő: ilyenkor a gtk-3.0/settings.ini tartalmát vesszük át, ahogy a GTK3-as programok.
use gtk::{gio, glib, glib::clone, prelude::*};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

pub struct Theme {
    skin: gtk::CssProvider,
    probe: gtk::Window,
    last: RefCell<Option<(String, bool)>>,
    /// A felhasználó saját sötét-világos beállítása, a téma miatti kapcsolás nélkül.
    base: Cell<bool>,
}

/// Kompozitor nélkül (dwm, i3) az áttetsző árnyék és a lekerekítés fekete keretként látszana.
const SOLID: &str = "popover { padding: 0; margin: 0; box-shadow: none; } popover > contents, popover.menu > contents { box-shadow: none; border-radius: 0; margin: 0; } tooltip, tooltip.background { box-shadow: none; border-radius: 0; margin: 0; }";

const FALLBACK: &str = "@define-color theme_bg_color #f6f5f4; @define-color theme_fg_color #2e3436; @define-color theme_base_color #ffffff; @define-color theme_text_color #000000; @define-color theme_selected_bg_color #3584e4; @define-color theme_selected_fg_color #ffffff; @define-color borders mix(@theme_fg_color, @theme_bg_color, 0.8);";

fn dirs() -> Vec<PathBuf> {
    let mut v = vec![glib::home_dir().join(".themes"), glib::user_data_dir().join("themes")];
    v.extend(glib::system_data_dirs().iter().map(|d| d.join("themes")));
    v
}

/// A téma legújabb almappája az adott GTK-hoz, például „gtk-3.20”.
fn find(roots: &[PathBuf], name: &str, major: &str) -> Option<PathBuf> {
    if name.is_empty() || name.contains('/') {
        return None;
    }
    roots.iter().find_map(|r| {
        let mut v: Vec<(u32, PathBuf)> = std::fs::read_dir(r.join(name))
            .ok()?
            .flatten()
            .filter_map(|e| Some((e.file_name().to_str()?.strip_prefix(major)?.parse().ok()?, e.path())))
            .filter(|(_, p)| p.join("gtk.css").is_file())
            .collect();
        v.sort();
        v.pop().map(|x| x.1)
    })
}

/// A témafájl színmeghatározásai, a hivatkozott fájlokkal együtt.
fn colors(css: &str, base: &Path, res: Option<&gio::Resource>, depth: u8, out: &mut String) {
    let mut rest = css;
    while let Some(i) = rest.find('@') {
        rest = &rest[i..];
        let Some(end) = rest.find([';', '{']) else { break };
        let line = rest[..end].trim();
        if let Some(d) = line.strip_prefix("@define-color") {
            // Csak egyszerű színek: a GTK3-as különleges függvényeket a GTK4 nem ismeri.
            if !d.contains("-gtk") && !d.contains('}') && !d.contains('"') && !d.contains("/*") {
                out.push_str(&format!("@define-color {};\n", d.trim()));
            }
        } else if line.starts_with("@import") && depth < 5 {
            let url = line.split(['"', '\'', '(', ')']).map(str::trim).find(|s| s.ends_with(".css"));
            if let Some(u) = url {
                if let Some(p) = u.strip_prefix("resource://") {
                    if let Some(b) = res.and_then(|r| r.lookup_data(p, gio::ResourceLookupFlags::NONE).ok()) {
                        colors(&String::from_utf8_lossy(&b), base, res, depth + 1, out);
                    }
                } else if let Ok(t) = std::fs::read_to_string(base.join(u)) {
                    let p = base.join(u);
                    colors(&t, p.parent().unwrap_or(base), res, depth + 1, out);
                }
            }
        }
        rest = &rest[1..];
    }
}

fn palette(dir: &Path, dark: bool) -> String {
    let file = if dark && dir.join("gtk-dark.css").is_file() { "gtk-dark.css" } else { "gtk.css" };
    let res = gio::Resource::load(dir.join("gtk.gresource")).ok();
    let mut out = String::new();
    colors(&std::fs::read_to_string(dir.join(file)).unwrap_or_default(), dir, res.as_ref(), 0, &mut out);
    out
}

/// Ha a GTK4 nem kapott beállítást sehonnan, a GTK3 beállításait használjuk.
fn inherit(s: &gtk::Settings) {
    let load = |v: &str| {
        let k = glib::KeyFile::new();
        k.load_from_file(glib::user_config_dir().join(v).join("settings.ini"), glib::KeyFileFlags::NONE).ok().map(|_| k)
    };
    let name = s.gtk_theme_name().unwrap_or_default();
    if !matches!(name.as_str(), "" | "Default" | "Adwaita" | "Empty") {
        return;
    }
    let (new, Some(old)) = (load("gtk-4.0"), load("gtk-3.0")) else { return };
    let get = |k: &str| {
        let set = new.as_ref().is_some_and(|n| n.has_key("Settings", k).unwrap_or(false));
        if set { None } else { old.string("Settings", k).ok().map(|v| v.trim().trim_matches('"').to_string()).filter(|v| !v.is_empty()) }
    };
    if let Some(v) = get("gtk-application-prefer-dark-theme") {
        s.set_gtk_application_prefer_dark_theme(matches!(v.as_str(), "1" | "true"));
    }
    if let Some(v) = get("gtk-icon-theme-name") {
        s.set_gtk_icon_theme_name(Some(&v));
    }
    if let Some(v) = get("gtk-font-name") {
        s.set_gtk_font_name(Some(&v));
    }
    if let Some(v) = get("gtk-cursor-theme-name") {
        s.set_gtk_cursor_theme_name(Some(&v));
    }
    if let Some(v) = get("gtk-theme-name").filter(|v| *v != name) {
        s.set_gtk_theme_name(Some(&v));
    }
}

impl Theme {
    pub fn follow(display: &gtk::gdk::Display) -> Rc<Self> {
        let add = |css: &str, prio: u32| {
            let p = gtk::CssProvider::new();
            p.load_from_string(css);
            gtk::style_context_add_provider_for_display(display, &p, prio);
            p
        };
        add(FALLBACK, gtk::STYLE_PROVIDER_PRIORITY_FALLBACK);
        add(include_str!("style.css"), gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 1);
        let solid = add("", gtk::STYLE_PROVIDER_PRIORITY_USER);
        let fit = move |d: &gtk::gdk::Display| solid.load_from_string(if d.is_composited() { "" } else { SOLID });
        fit(display);
        display.connect_composited_notify(fit);
        let me = Rc::new(Self { skin: add("", gtk::STYLE_PROVIDER_PRIORITY_APPLICATION), probe: gtk::Window::new(), last: RefCell::default(), base: Cell::new(false) });
        if let Some(s) = gtk::Settings::default() {
            if std::env::var_os("GTK_THEME").is_none() {
                inherit(&s);
            }
            me.apply();
            s.connect_gtk_theme_name_notify(clone!(#[weak] me, move |_| me.later()));
            s.connect_gtk_application_prefer_dark_theme_notify(clone!(#[weak] me, move |_| me.later()));
        }
        me
    }

    fn later(self: &Rc<Self>) {
        glib::idle_add_local_once(clone!(#[weak(rename_to = me)] self, move || me.apply()));
    }

    fn apply(&self) {
        let Some(s) = gtk::Settings::default() else { return };
        let env = std::env::var("GTK_THEME").unwrap_or_default();
        let (name, dark) = match env.split_once(':') {
            Some((n, v)) => (n.to_string(), v == "dark"),
            None if !env.is_empty() => (env, false),
            None => (s.gtk_theme_name().unwrap_or_default().to_string(), s.is_gtk_application_prefer_dark_theme()),
        };
        if self.last.borrow().as_ref() == Some(&(name.clone(), dark)) {
            return;
        }
        // Témaváltáskor az előző téma miatti sötét mód ne ragadjon be.
        let same = self.last.borrow().as_ref().is_some_and(|l| l.0 == name);
        if same || self.last.borrow().is_none() {
            self.base.set(dark);
        }
        let now = dark;
        let dark = self.base.get();
        let set = |want: bool| {
            self.last.replace(Some((name.clone(), want)));
            if want != now {
                s.set_gtk_application_prefer_dark_theme(want);
            }
        };
        let roots = dirs();
        if find(&roots, &name, "gtk-4.").is_some() {
            self.skin.load_from_string("");
            set(dark);
            return;
        }
        let pal = find(&roots, &name, "gtk-3.").map(|d| palette(&d, dark)).unwrap_or_default();
        let want = if pal.contains("theme_bg_color") {
            self.skin.load_from_string(&format!("{pal}\n{}", include_str!("skin.css")));
            // A be nem állított elemek is a téma világosságához igazodjanak.
            #[allow(deprecated)]
            let bg = self.probe.style_context().lookup_color("theme_bg_color");
            bg.is_some_and(|c| c.red() * 0.3 + c.green() * 0.59 + c.blue() * 0.11 < 0.5)
        } else {
            self.skin.load_from_string("");
            dark || name.to_lowercase().contains("dark")
        };
        set(want);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn szinek_kiolvasasa() {
        let d = std::env::temp_dir().join(format!("carin-tema-{}", std::process::id()));
        std::fs::create_dir_all(d.join("Proba/gtk-3.0")).unwrap();
        std::fs::create_dir_all(d.join("Proba/gtk-3.20")).unwrap();
        std::fs::write(d.join("Proba/gtk-3.0/gtk.css"), "regi").unwrap();
        std::fs::write(d.join("Proba/gtk-3.20/gtk.css"), "@import url(\"szin.css\");\nbutton { color: @x; }").unwrap();
        std::fs::write(d.join("Proba/gtk-3.20/szin.css"), "@define-color theme_bg_color #112233;\n@define-color b shade(@theme_bg_color, 0.8);\n@define-color rossz -gtk-valami(1);").unwrap();
        let f = find(&[d.clone()], "Proba", "gtk-3.").unwrap();
        assert!(f.ends_with("gtk-3.20"));
        assert!(find(&[d.clone()], "Proba", "gtk-4.").is_none());
        assert_eq!(palette(&f, false), "@define-color theme_bg_color #112233;\n@define-color b shade(@theme_bg_color, 0.8);\n");
        std::fs::remove_dir_all(d).unwrap();
    }
}
