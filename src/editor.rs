//! Beépített szövegszerkesztő: saját ablak, lapokkal. A fájlkezelő bezárása után is nyitva marad.
//!
//! A mentés soha nem ír felül közben megváltozott fájlt kérdés nélkül, és a kódolást, a BOM-ot
//! és a sorvégeket olyannak hagyja, amilyen a fájlban volt.
use crate::dialogs::{self, Dialog};
use crate::i18n::{is_hungarian, tr, trf};
use crate::ops::display;
use crate::util::*;
use gtk::{gdk, gio, glib, glib::clone, prelude::*};
use sourceview5 as sv;
use sv::prelude::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const MAX: u64 = 50_000_000;
/// Ekkora fájl fölött a színezés lassítaná a gépelést.
const MAX_COLOR: usize = 3_000_000;

// ---- Kódolás, sorvégek, behúzás ----

#[derive(Clone, Copy, Debug, PartialEq)]
enum Enc {
    Utf8,
    Utf8Bom,
    Utf16Le,
    Utf16Be,
    /// Windows-1250 magyar, Windows-1252 más nyelven.
    Local,
    Latin1,
}

impl Enc {
    const ALL: [Enc; 6] = [Enc::Utf8, Enc::Utf8Bom, Enc::Utf16Le, Enc::Utf16Be, Enc::Local, Enc::Latin1];

    fn name(self) -> &'static str {
        match self {
            Enc::Utf8 => "UTF-8",
            Enc::Utf8Bom => "UTF-8 BOM",
            Enc::Utf16Le => "UTF-16 LE",
            Enc::Utf16Be => "UTF-16 BE",
            Enc::Local => if is_hungarian() { "Windows-1250" } else { "Windows-1252" },
            Enc::Latin1 => "ISO-8859-1",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Eol {
    Lf,
    Crlf,
    /// Vegyes: a szöveg változatlanul megy vissza.
    Mixed,
}

struct Text {
    text: String,
    enc: Enc,
    eol: Eol,
    /// Nem szöveg: csak megnézni szabad.
    binary: bool,
}

fn decode(b: &[u8]) -> Text {
    let utf16 = |b: &[u8], f: fn([u8; 2]) -> u16| -> Option<String> {
        if b.len() % 2 != 0 {
            return None;
        }
        let v: Vec<u16> = b.chunks_exact(2).map(|c| f([c[0], c[1]])).collect();
        String::from_utf16(&v).ok()
    };
    let found = match b {
        [0xef, 0xbb, 0xbf, r @ ..] => std::str::from_utf8(r).ok().map(|s| (s.to_string(), Enc::Utf8Bom)),
        [0xff, 0xfe, r @ ..] => utf16(r, u16::from_le_bytes).map(|s| (s, Enc::Utf16Le)),
        [0xfe, 0xff, r @ ..] => utf16(r, u16::from_be_bytes).map(|s| (s, Enc::Utf16Be)),
        _ => std::str::from_utf8(b).ok().map(|s| (s.to_string(), Enc::Utf8)),
    }
    .filter(|(s, _)| !s.contains('\0'));
    let (text, enc) = match found {
        Some(x) => x,
        // A nulla bájt biztos jele annak, hogy ez nem szöveg.
        None if b.contains(&0) => return Text { text: String::from_utf8_lossy(b).replace('\0', "␀"), enc: Enc::Utf8, eol: Eol::Mixed, binary: true },
        None => match from_local(b) {
            Some(s) => (s, Enc::Local),
            None => (b.iter().map(|c| *c as char).collect(), Enc::Latin1),
        },
    };
    let (all, cr) = (text.matches('\n').count(), text.matches("\r\n").count());
    let (text, eol) = match cr {
        0 => (text, Eol::Lf),
        n if n == all => (text.replace("\r\n", "\n"), Eol::Crlf),
        _ => (text, Eol::Mixed),
    };
    Text { text, enc, eol, binary: false }
}

/// Csak akkor jó, ha visszaalakítva bájtra ugyanazt adja.
fn from_local(b: &[u8]) -> Option<String> {
    let (t, _) = glib::convert(b, "UTF-8", Enc::Local.name()).ok()?;
    let s = String::from_utf8(t.to_vec()).ok()?;
    (encode(&s, Enc::Local, Eol::Mixed)? == b).then_some(s)
}

/// `None`, ha a szöveg egy betűje nem írható le ebben a kódolásban.
fn encode(t: &str, enc: Enc, eol: Eol) -> Option<Vec<u8>> {
    let t = match eol {
        Eol::Mixed => t.to_string(),
        Eol::Lf => t.replace("\r\n", "\n"),
        Eol::Crlf => t.replace("\r\n", "\n").replace('\n', "\r\n"),
    };
    Some(match enc {
        Enc::Utf8 => t.into_bytes(),
        Enc::Utf8Bom => [b"\xef\xbb\xbf", t.as_bytes()].concat(),
        Enc::Utf16Le => [0xff, 0xfe].into_iter().chain(t.encode_utf16().flat_map(u16::to_le_bytes)).collect(),
        Enc::Utf16Be => [0xfe, 0xff].into_iter().chain(t.encode_utf16().flat_map(u16::to_be_bytes)).collect(),
        Enc::Latin1 => t.chars().map(|c| u8::try_from(c as u32).ok()).collect::<Option<_>>()?,
        Enc::Local => glib::convert(t.as_bytes(), Enc::Local.name(), "UTF-8").ok()?.0.to_vec(),
    })
}

/// Milyen behúzást használ a szöveg? 0 = tabulátor, különben a szóközök száma.
fn indent_of(t: &str) -> Option<u32> {
    let (mut tabs, mut by) = (0, [0u32; 9]);
    let mut last = 0;
    for l in t.lines().take(2000).filter(|l| !l.trim().is_empty()) {
        if l.starts_with('\t') {
            tabs += 1;
            continue;
        }
        let n = l.len() - l.trim_start_matches(' ').len();
        if n > last && n - last <= 8 {
            by[n - last] += 1;
        }
        last = n;
    }
    let best = [2usize, 4, 8].into_iter().max_by_key(|n| (by[*n], 8 - n)).unwrap();
    if tabs > by[best] {
        Some(0)
    } else if by[best] > 0 {
        Some(best as u32)
    } else {
        None
    }
}

const INDENTS: [u32; 4] = [2, 4, 8, 0];

/// A rendszergazdaként futó mentés. A tartalom a bemeneten jön; csak hiánytalanul átvett fájl kerül a helyére.
const ROOT_SAVE: &str = r#"set -e
PATH="$PATH:/usr/bin:/bin:/run/current-system/sw/bin"
t=$(mktemp -- "$1.carin-XXXXXX")
trap 'rm -f -- "$t"' EXIT
if [ -e "$1" ]; then cp -a -- "$1" "$t"; else chmod 644 -- "$t"; fi
cat > "$t"
[ "$(wc -c < "$t")" -eq "$2" ]
mv -f -- "$t" "$1""#;

// ---- Ablak ----

struct Doc {
    page: gtk::ScrolledWindow,
    view: sv::View,
    buf: sv::Buffer,
    find: sv::SearchContext,
    tab: gtk::Label,
    file: RefCell<gio::File>,
    etag: RefCell<Option<String>>,
    enc: Cell<Enc>,
    eol: Cell<Eol>,
    indent: Cell<u32>,
    binary: bool,
    /// Más program átírta, amíg itt mentetlen módosítás volt.
    stale: Cell<bool>,
    busy: Cell<bool>,
    /// Minden módosításnál nő: így derül ki, ha mentés közben is gépeltek.
    edits: Cell<u64>,
    watch: RefCell<Option<gio::FileMonitor>>,
}

impl Doc {
    fn name(&self) -> String {
        display(&self.file.borrow())
    }

    fn text(&self) -> String {
        self.buf.text(&self.buf.start_iter(), &self.buf.end_iter(), true).into()
    }

    /// Bezárás. A GtkSourceView sorszámozója körbehivatkozással életben tartja a nézetet,
    /// ezért legalább a szöveget elvesszük tőle: az a nagy, a nézet maga kicsi.
    fn free(&self) {
        self.watch.take();
        self.view.set_buffer(None::<&gtk::TextBuffer>);
    }

    fn set_indent(&self, n: u32) {
        self.indent.set(n);
        self.view.set_insert_spaces_instead_of_tabs(n > 0);
        self.view.set_tab_width(if n > 0 { n } else { 4 });
        self.view.set_indent_width(-1);
    }
}

pub struct Editor {
    win: gtk::ApplicationWindow,
    book: gtk::Notebook,
    docs: RefCell<Vec<Rc<Doc>>>,
    b_save: gtk::Button,
    b_undo: gtk::Button,
    b_redo: gtk::Button,
    b_find: gtk::ToggleButton,
    path: gtk::Label,
    bar: gtk::Box,
    q: gtk::Entry,
    w: gtk::Entry,
    hits: gtk::Label,
    rules: sv::SearchSettings,
    pos: gtk::Label,
    state: gtk::Label,
    d_lang: gtk::DropDown,
    d_indent: gtk::DropDown,
    d_enc: gtk::DropDown,
    d_eol: gtk::DropDown,
    langs: Vec<String>,
    wrap: Cell<bool>,
    numbers: Cell<bool>,
    quiet: Cell<bool>,
    closing: Cell<bool>,
    /// Éppen betöltődő fájlok száma.
    opening: Cell<u32>,
    b_menu: gtk::MenuButton,
    /// A nyitott ablak önmagát tartja életben; bezáráskor ez elengedi, különben a szövegek is a memóriában maradnának.
    keep: RefCell<Option<Rc<Self>>>,
}

/// Kérdés, amelynek a válaszára várni lehet. Bezáráskor `None`.
async fn ask(win: &impl IsA<gtk::Window>, title: &str, text: &str, buttons: &[(&str, &str)]) -> Option<usize> {
    let (tx, rx) = async_channel::bounded(1);
    let mut d = Dialog::new(win, title).text(text);
    for (n, (label, class)) in buttons.iter().enumerate() {
        let tx = tx.clone();
        d = d.button(label, class, move || {
            let _ = tx.try_send(Some(n));
        });
    }
    d.win.connect_destroy(move |_| {
        let _ = tx.try_send(None);
    });
    d.show();
    rx.recv().await.ok().flatten()
}

fn find_button(icon: &str, tip: &str) -> gtk::Button {
    gtk::Button::builder().icon_name(icon).tooltip_text(tip).focus_on_click(false).build()
}

fn find_toggle(label: &str, tip: &str) -> gtk::ToggleButton {
    gtk::ToggleButton::builder().label(label).tooltip_text(tip).focus_on_click(false).build()
}

fn small_drop(names: &[&str], tip: &str) -> gtk::DropDown {
    let d = gtk::DropDown::from_strings(names);
    d.set_tooltip_text(Some(tip));
    d.add_css_class("flat");
    d
}

impl Editor {
    pub fn new(app: &gtk::Application) -> Rc<Self> {
        sv::init();
        let kf = glib::KeyFile::new();
        let _ = kf.load_from_file(config("szerkeszto.ini"), glib::KeyFileFlags::NONE);
        let flag = |k: &str| kf.boolean("szerkeszto", k).unwrap_or(true);
        let num = |k: &str, d: i32| kf.integer("szerkeszto", k).unwrap_or(d).clamp(300, 8000);

        let win = gtk::ApplicationWindow::builder().application(app).title(tr("Szerkesztő")).default_width(num("szelesseg", 900)).default_height(num("magassag", 700)).css_classes(["background", "carin", "editor"]).build();
        win.set_icon_name(Some("hu.carin.Carin"));

        let top = gtk::Box::builder().spacing(4).margin_top(7).margin_bottom(7).margin_start(10).margin_end(10).build();
        let b_save = gtk::Button::builder().label(tr("Mentés")).tooltip_text("Ctrl+S").css_classes(["suggested-action"]).focus_on_click(false).build();
        let flat = |icon: &str, tip: &str| gtk::Button::builder().icon_name(icon).tooltip_text(tip).focus_on_click(false).css_classes(["flat"]).build();
        let b_undo = flat("edit-undo-symbolic", tr("Visszavonás (Ctrl+Z)"));
        let b_redo = flat("edit-redo-symbolic", tr("Újra (Ctrl+Shift+Z)"));
        let path = gtk::Label::builder().xalign(0.0).hexpand(true).ellipsize(gtk::pango::EllipsizeMode::Start).css_classes(["mono", "dim"]).margin_start(8).margin_end(8).build();
        let b_find = gtk::ToggleButton::builder().label(tr("Keresés")).tooltip_text("Ctrl+F").focus_on_click(false).build();
        let menu = gio::Menu::new();
        for items in [&[(tr("Mentés más néven…"), "win.maskent"), (tr("Ugrás sorra…"), "win.sorra")][..], &[(tr("Sorszámok"), "win.sorszam"), (tr("Sortörés"), "win.sortores")]] {
            let s = gio::Menu::new();
            for (t, a) in items {
                s.append(Some(t), Some(a));
            }
            menu.append_section(None, &s);
        }
        let b_menu = gtk::MenuButton::builder().icon_name("fk-beallitas-symbolic").tooltip_text(tr("Beállítások (F10)")).menu_model(&menu).css_classes(["flat"]).build();
        if let Some(p) = b_menu.popover() {
            p.set_has_arrow(false);
            p.set_halign(gtk::Align::End);
        }
        for w in [b_save.upcast_ref::<gtk::Widget>(), b_undo.upcast_ref(), b_redo.upcast_ref(), path.upcast_ref(), b_find.upcast_ref(), b_menu.upcast_ref()] {
            top.append(w);
        }

        let bar = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(6).margin_start(10).margin_end(10).margin_bottom(7).visible(false).build();
        let rules = sv::SearchSettings::builder().wrap_around(true).build();
        let size_group = gtk::SizeGroup::new(gtk::SizeGroupMode::Horizontal);
        let row = |t: &str, e: &gtk::Entry| {
            let b = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            let l = gtk::Label::builder().label(t).xalign(0.0).css_classes(["dim"]).build();
            size_group.add_widget(&l);
            b.append(&l);
            b.append(e);
            bar.append(&b);
            b
        };
        let q = gtk::Entry::builder().hexpand(true).css_classes(["mono"]).build();
        let w = gtk::Entry::builder().hexpand(true).css_classes(["mono"]).build();
        let r1 = row(tr("Keresés"), &q);
        let hits = gtk::Label::builder().width_chars(9).build();
        let (b_prev, b_next) = (find_button("go-up-symbolic", tr("Előző találat (Shift+F3)")), find_button("go-down-symbolic", tr("Következő találat (F3)")));
        let (t_case, t_word, t_re) = (find_toggle("Aa", tr("Kis- és nagybetű számít")), find_toggle(tr("Egész szó"), tr("Csak egész szavak")), find_toggle(".*", tr("Reguláris kifejezés")));
        t_case.bind_property("active", &rules, "case-sensitive").build();
        t_word.bind_property("active", &rules, "at-word-boundaries").build();
        t_re.bind_property("active", &rules, "regex-enabled").build();
        let b_close = flat("window-close-symbolic", tr("Bezárás"));
        for x in [hits.upcast_ref::<gtk::Widget>(), b_prev.upcast_ref(), b_next.upcast_ref(), t_case.upcast_ref(), t_word.upcast_ref(), t_re.upcast_ref(), b_close.upcast_ref()] {
            r1.append(x);
        }
        let r2 = row(tr("Csere erre"), &w);
        let b_one = gtk::Button::builder().label(tr("Csere")).focus_on_click(false).build();
        let b_all = gtk::Button::builder().label(tr("Összes cseréje")).focus_on_click(false).build();
        r2.append(&b_one);
        r2.append(&b_all);

        let book = gtk::Notebook::builder().scrollable(true).vexpand(true).focusable(false).margin_start(10).margin_end(10).build();
        book.add_css_class("texts");
        book.set_overflow(gtk::Overflow::Hidden);

        let foot = gtk::Box::builder().spacing(4).margin_top(4).margin_bottom(4).margin_start(10).margin_end(10).build();
        let pos = gtk::Label::builder().css_classes(["small"]).margin_end(12).build();
        let state = gtk::Label::builder().xalign(0.0).hexpand(true).ellipsize(gtk::pango::EllipsizeMode::End).css_classes(["small"]).build();
        let lm = sv::LanguageManager::default();
        let mut all: Vec<(String, String)> = lm.language_ids().iter().filter_map(|i| lm.language(i)).filter(|l| !l.is_hidden()).map(|l| (l.name().to_string(), l.id().to_string())).collect();
        all.sort_by_key(|x| x.0.to_lowercase());
        all.insert(0, (tr("Sima szöveg").into(), String::new()));
        let names: Vec<&str> = all.iter().map(|x| x.0.as_str()).collect();
        let d_lang = small_drop(&names, tr("Színezés"));
        d_lang.set_expression(Some(gtk::PropertyExpression::new(gtk::StringObject::static_type(), None::<&gtk::Expression>, "string")));
        d_lang.set_enable_search(true);
        d_lang.set_search_match_mode(gtk::StringFilterMatchMode::Substring);
        let ind: Vec<String> = INDENTS.iter().map(|n| if *n == 0 { tr("Tabulátor").to_string() } else { trf("{0} szóköz", &[n]) }).collect();
        let d_indent = small_drop(&ind.iter().map(|s| s.as_str()).collect::<Vec<_>>(), tr("Behúzás"));
        let d_enc = small_drop(&Enc::ALL.map(|e| e.name()), tr("Kódolás a mentéshez"));
        let d_eol = small_drop(&["LF", "CRLF"], tr("Sorvégek"));
        for x in [pos.upcast_ref::<gtk::Widget>(), state.upcast_ref(), d_lang.upcast_ref(), d_indent.upcast_ref(), d_enc.upcast_ref(), d_eol.upcast_ref()] {
            foot.append(x);
        }

        let body = gtk::Box::new(gtk::Orientation::Vertical, 0);
        body.append(&top);
        body.append(&bar);
        body.append(&book);
        body.append(&foot);
        // Csempéző ablakkezelőben keskenyebb is lehet, mint a sávok igénye.
        win.set_child(Some(&gtk::ScrolledWindow::builder().child(&body).hscrollbar_policy(gtk::PolicyType::External).vscrollbar_policy(gtk::PolicyType::Never).build()));

        let me = Rc::new(Self {
            win: win.clone(), book, docs: RefCell::default(), b_save, b_undo, b_redo, b_find, path, bar, q, w, hits, rules, pos, state, d_lang, d_indent, d_enc, d_eol,
            langs: all.into_iter().map(|x| x.1).collect(), wrap: Cell::new(flag("sortores")), numbers: Cell::new(flag("sorszam")), quiet: Cell::new(false), closing: Cell::new(false), opening: Cell::new(0), b_menu, keep: RefCell::default(),
        });
        me.keep.replace(Some(me.clone()));
        me.wire(&[b_prev, b_next, b_one, b_all, b_close]);
        me
    }

    fn wire(self: &Rc<Self>, b: &[gtk::Button; 5]) {
        self.b_save.connect_clicked(clone!(#[weak(rename_to = me)] self, move |_| me.save_now(false)));
        self.b_undo.connect_clicked(clone!(#[weak(rename_to = me)] self, move |_| if let Some(d) = me.doc() { d.buf.undo() }));
        self.b_redo.connect_clicked(clone!(#[weak(rename_to = me)] self, move |_| if let Some(d) = me.doc() { d.buf.redo() }));
        self.b_find.connect_toggled(clone!(#[weak(rename_to = me)] self, move |t| me.show_find(t.is_active())));
        b[0].connect_clicked(clone!(#[weak(rename_to = me)] self, move |_| me.step(false)));
        b[1].connect_clicked(clone!(#[weak(rename_to = me)] self, move |_| me.step(true)));
        b[2].connect_clicked(clone!(#[weak(rename_to = me)] self, move |_| me.replace_one()));
        b[3].connect_clicked(clone!(#[weak(rename_to = me)] self, move |_| me.replace_all()));
        b[4].connect_clicked(clone!(#[weak(rename_to = me)] self, move |_| me.b_find.set_active(false)));
        self.q.connect_changed(clone!(#[weak(rename_to = me)] self, move |e| {
            let t = e.text();
            me.rules.set_search_text(Some(t.as_str()).filter(|t| !t.is_empty()));
            me.nearest();
        }));
        self.q.connect_activate(clone!(#[weak(rename_to = me)] self, move |_| me.step(true)));
        self.w.connect_activate(clone!(#[weak(rename_to = me)] self, move |_| me.replace_one()));

        self.book.connect_switch_page(clone!(#[weak(rename_to = me)] self, move |_, _, _| {
            glib::idle_add_local_once(move || me.refresh());
        }));
        self.d_lang.connect_selected_notify(clone!(#[weak(rename_to = me)] self, move |d| if let Some(doc) = me.chosen() {
            let l = me.langs.get(d.selected() as usize).filter(|i| !i.is_empty()).and_then(|i| sv::LanguageManager::default().language(i));
            doc.buf.set_language(l.as_ref());
            doc.buf.set_highlight_syntax(l.is_some());
        }));
        self.d_indent.connect_selected_notify(clone!(#[weak(rename_to = me)] self, move |d| if let Some(doc) = me.chosen() {
            doc.set_indent(INDENTS[(d.selected() as usize).min(3)]);
        }));
        self.d_enc.connect_selected_notify(clone!(#[weak(rename_to = me)] self, move |d| if let Some(doc) = me.chosen() {
            doc.enc.set(Enc::ALL[(d.selected() as usize).min(5)]);
            doc.buf.set_modified(true);
        }));
        self.d_eol.connect_selected_notify(clone!(#[weak(rename_to = me)] self, move |d| if let Some(doc) = me.chosen() {
            doc.eol.set(if d.selected() == 1 { Eol::Crlf } else { Eol::Lf });
            doc.buf.set_modified(true);
        }));

        let act = |n: &str, f: fn(&Rc<Self>)| {
            let a = gio::SimpleAction::new(n, None);
            a.connect_activate(clone!(#[weak(rename_to = me)] self, move |_, _| f(&me)));
            self.win.add_action(&a);
        };
        act("maskent", |e| e.save_now(true));
        act("sorra", Self::ask_line);
        for (n, get) in [("sorszam", (|e: &Self| &e.numbers) as fn(&Self) -> &Cell<bool>), ("sortores", |e| &e.wrap)] {
            let a = gio::SimpleAction::new_stateful(n, None, &get(self).get().to_variant());
            a.connect_activate(clone!(#[weak(rename_to = me)] self, move |a, _| {
                let on = !get(&me).get();
                get(&me).set(on);
                a.set_state(&on.to_variant());
                for d in me.docs.borrow().iter() {
                    me.dress(d);
                }
                me.remember();
            }));
            self.win.add_action(&a);
        }

        let k = gtk::EventControllerKey::builder().propagation_phase(gtk::PropagationPhase::Capture).build();
        k.connect_key_pressed(clone!(#[weak(rename_to = me)] self, #[upgrade_or] glib::Propagation::Proceed, move |_, key, _, m| me.key(key, m)));
        self.win.add_controller(k);
        self.win.connect_close_request(clone!(#[weak(rename_to = me)] self, #[upgrade_or] glib::Propagation::Proceed, move |_| me.close_all()));
        if let Some(s) = gtk::Settings::default() {
            let later = clone!(#[weak(rename_to = me)] self, move |_: &gtk::Settings| {
                glib::timeout_add_local_once(std::time::Duration::from_millis(150), clone!(#[weak] me, move || me.scheme()));
            });
            s.connect_gtk_theme_name_notify(later.clone());
            s.connect_gtk_application_prefer_dark_theme_notify(later);
        }
    }

    pub fn alive(&self) -> bool {
        !self.closing.get()
    }

    fn doc(&self) -> Option<Rc<Doc>> {
        let p = self.book.nth_page(self.book.current_page())?;
        self.docs.borrow().iter().find(|d| d.page.upcast_ref::<gtk::Widget>() == &p).cloned()
    }

    /// Az aktuális lap, ha a felhasználó kattintott a listában, és nem mi állítottuk át.
    fn chosen(&self) -> Option<Rc<Doc>> {
        if self.quiet.get() { None } else { self.doc() }
    }

    fn remember(&self) {
        let k = glib::KeyFile::new();
        k.set_boolean("szerkeszto", "sorszam", self.numbers.get());
        k.set_boolean("szerkeszto", "sortores", self.wrap.get());
        k.set_integer("szerkeszto", "szelesseg", self.win.width().max(300));
        k.set_integer("szerkeszto", "magassag", self.win.height().max(300));
        save("szerkeszto.ini", &k.to_data());
    }

    fn error(&self, title: &str, t: &str) {
        Dialog::new(&self.win, title).text(t).button(tr("Rendben"), "suggested-action", || {}).show();
    }

    // ---- Megnyitás ----

    pub fn open(self: &Rc<Self>, f: &gio::File) {
        self.win.present();
        let known = self.docs.borrow().iter().find(|d| d.file.borrow().equal(f)).cloned();
        if let Some(d) = known {
            self.book.set_current_page(self.book.page_num(&d.page));
            d.view.grab_focus();
            return;
        }
        let (me, f) = (self.clone(), f.clone());
        self.opening.set(self.opening.get() + 1);
        glib::spawn_future_local(async move {
            let r = me.load(&f).await;
            me.opening.set(me.opening.get() - 1);
            if let Err(e) = r {
                if !e.is_empty() {
                    ask(&me.win, tr("Nem nyitható meg"), &trf("„{0}”: {1}", &[&display(&f), &e]), &[(tr("Rendben"), "suggested-action")]).await;
                }
                me.leave_if_empty();
            }
        });
    }

    fn leave_if_empty(&self) {
        // Több fájl megnyitásakor az egyik hibája ne zárja be a még töltődőket.
        if self.docs.borrow().is_empty() && self.opening.get() == 0 && !self.closing.get() {
            self.gone();
            self.win.destroy();
        }
    }

    fn gone(&self) {
        self.closing.set(true);
        for d in self.docs.take() {
            d.free();
        }
        self.keep.take();
        trim_later();
    }

    /// Üres hibaszöveg: a felhasználó elállt tőle.
    async fn load(self: &Rc<Self>, f: &gio::File) -> Result<(), String> {
        let msg = |e: glib::Error| e.message().to_string();
        let i = f.query_info_future("standard::type,standard::size,standard::content-type", gio::FileQueryInfoFlags::NONE, glib::Priority::DEFAULT).await.map_err(msg)?;
        if i.file_type() != gio::FileType::Regular {
            return Err(tr("Ez nem szerkeszthető fájl.").into());
        }
        if bytes(&i) > MAX {
            return Err(trf("A fájl túl nagy a szerkesztőnek ({0}).", &[&size(bytes(&i))]));
        }
        let (raw, etag) = f.load_contents_future().await.map_err(msg)?;
        let t = decode(&raw);
        if t.binary {
            let r = ask(&self.win, tr("Ez nem tűnik szövegfájlnak"), &trf("A „{0}” olyan adatot tartalmaz, amelyet szövegként mentve tönkretennél. Megnézni meg lehet, módosítani nem.", &[&display(f)]), &[(tr("Mégse"), ""), (tr("Megnyitás olvasásra"), "suggested-action")]).await;
            if r != Some(1) {
                return Err(String::new());
            }
        }
        // Amíg olvastuk vagy kérdeztünk, egy másik kattintás is megnyithatta.
        if self.docs.borrow().iter().any(|d| d.file.borrow().equal(f)) || self.closing.get() {
            return Err(String::new());
        }
        self.add(f, t, etag.map(String::from), &ctype(&i));
        Ok(())
    }

    fn add(self: &Rc<Self>, f: &gio::File, t: Text, etag: Option<String>, ct: &str) {
        let buf = sv::Buffer::new(None);
        let view = sv::View::with_buffer(&buf);
        view.set_monospace(true);
        view.set_auto_indent(true);
        view.set_smart_backspace(true);
        view.set_highlight_current_line(true);
        view.set_top_margin(6);
        view.set_bottom_margin(6);
        view.set_left_margin(8);
        view.set_right_margin(8);
        view.set_editable(!t.binary);
        let page = gtk::ScrolledWindow::builder().child(&view).vexpand(true).build();

        // Nagyon hosszú sornál (egybeírt JSON) a színezés percekig is eltarthatna.
        let color = t.text.len() < MAX_COLOR && !t.binary && t.text.lines().all(|l| l.len() < 20_000);
        let lang = sv::LanguageManager::default().guess_language(f.basename(), Some(ct).filter(|c| !c.is_empty()));
        buf.set_language(lang.as_ref().filter(|_| color));
        buf.set_highlight_syntax(color);
        buf.begin_irreversible_action();
        buf.set_text(&t.text);
        buf.end_irreversible_action();
        buf.place_cursor(&buf.start_iter());
        buf.set_modified(false);

        let find = sv::SearchContext::new(&buf, Some(&self.rules));
        find.set_highlight(self.b_find.is_active());
        let tab = gtk::Label::builder().ellipsize(gtk::pango::EllipsizeMode::Middle).max_width_chars(26).build();
        let head = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let x = gtk::Button::builder().icon_name("window-close-symbolic").tooltip_text(tr("Bezárás")).focusable(false).css_classes(["flat", "tabclose"]).valign(gtk::Align::Center).build();
        head.append(&tab);
        head.append(&x);
        let ind = indent_of(&t.text).unwrap_or(if lang.as_ref().is_some_and(|l| matches!(l.id().as_str(), "makefile" | "go")) { 0 } else if lang.as_ref().is_some_and(|l| matches!(l.id().as_str(), "nix" | "yaml" | "json" | "lua" | "html" | "xml")) { 2 } else { 4 });
        let d = Rc::new(Doc {
            page, view, buf, find, tab, file: RefCell::new(f.clone()), etag: RefCell::new(etag), enc: Cell::new(t.enc), eol: Cell::new(t.eol), indent: Cell::new(ind), binary: t.binary,
            stale: Cell::new(false), busy: Cell::new(false), edits: Cell::new(0), watch: RefCell::default(),
        });
        d.set_indent(ind);
        self.dress(&d);
        x.connect_clicked(clone!(#[weak(rename_to = me)] self, #[weak] d, move |_| me.close_doc(&d)));
        let mid = gtk::GestureClick::builder().button(gdk::BUTTON_MIDDLE).build();
        mid.connect_released(clone!(#[weak(rename_to = me)] self, #[weak] d, move |_, _, _, _| me.close_doc(&d)));
        head.add_controller(mid);
        d.buf.connect_modified_changed(clone!(#[weak(rename_to = me)] self, #[weak] d, move |_| me.mark(&d)));
        d.buf.connect_changed(clone!(#[weak] d, move |_| d.edits.set(d.edits.get() + 1)));
        d.buf.connect_cursor_position_notify(clone!(#[weak(rename_to = me)] self, move |_| me.where_am_i()));
        d.buf.connect_can_undo_notify(clone!(#[weak(rename_to = me)] self, move |_| me.buttons()));
        d.buf.connect_can_redo_notify(clone!(#[weak(rename_to = me)] self, move |_| me.buttons()));
        d.find.connect_occurrences_count_notify(clone!(#[weak(rename_to = me)] self, move |_| me.count()));

        self.docs.borrow_mut().push(d.clone());
        let n = self.book.append_page(&d.page, Some(&head));
        self.book.set_tab_reorderable(&d.page, true);
        self.book.set_current_page(Some(n));
        self.watch(&d);
        self.scheme();
        self.mark(&d);
        self.refresh();
        d.view.grab_focus();
    }

    /// Sorszámok és sortörés.
    fn dress(&self, d: &Doc) {
        d.view.set_show_line_numbers(self.numbers.get());
        d.view.set_wrap_mode(if self.wrap.get() { gtk::WrapMode::WordChar } else { gtk::WrapMode::None });
    }

    /// A kódszínek világos vagy sötét alaphoz; a hátteret és a betűszínt a rendszer témája adja.
    fn scheme(&self) {
        #[allow(deprecated)]
        let bg = self.win.style_context().lookup_color("theme_base_color");
        let dark = bg.is_some_and(|c| c.red() * 0.3 + c.green() * 0.59 + c.blue() * 0.11 < 0.5);
        let m = sv::StyleSchemeManager::default();
        let s = m.scheme(if dark { "Adwaita-dark" } else { "Adwaita" }).or_else(|| m.scheme(if dark { "oblivion" } else { "classic" }));
        for d in self.docs.borrow().iter() {
            d.buf.set_style_scheme(s.as_ref());
        }
    }

    // ---- Kijelzés ----

    fn mark(&self, d: &Rc<Doc>) {
        let n = d.name();
        let t = if d.buf.is_modified() { format!("● {n}") } else { n };
        // A pont helye előre megvan, így gépeléskor nem ugrik a fül.
        d.tab.set_width_chars((d.name().chars().count() as i32 + 2).clamp(6, 26));
        d.tab.set_text(&t);
        d.tab.set_tooltip_text(Some(&d.file.borrow().parse_name()));
        self.buttons();
    }

    fn buttons(&self) {
        let Some(d) = self.doc() else { return };
        self.b_save.set_sensitive(d.buf.is_modified() && !d.binary && !d.busy.get());
        self.b_undo.set_sensitive(d.buf.can_undo());
        self.b_redo.set_sensitive(d.buf.can_redo());
        let n = d.name();
        self.win.set_title(Some(&format!("{}{n} – {}", if d.buf.is_modified() { "● " } else { "" }, tr("Szerkesztő"))));
        self.state.set_text(if d.binary {
            tr("Csak olvasható")
        } else if d.busy.get() {
            tr("Mentés…")
        } else if d.stale.get() {
            tr("Mentetlen módosítás, és a fájl a lemezen is megváltozott")
        } else if d.buf.is_modified() {
            tr("Mentetlen módosítás")
        } else {
            tr("Mentve")
        });
        if d.stale.get() && !d.busy.get() { self.state.add_css_class("error") } else { self.state.remove_css_class("error") }
    }

    fn where_am_i(&self) {
        let Some(d) = self.doc() else { return };
        let i = d.buf.iter_at_offset(d.buf.cursor_position());
        self.pos.set_text(&trf("{0}. sor, {1}. oszlop", &[&(i.line() + 1), &(i.line_offset() + 1)]));
        self.count();
    }

    fn refresh(&self) {
        let Some(d) = self.doc() else { return };
        self.quiet.set(true);
        let id = d.buf.language().map(|l| l.id().to_string()).unwrap_or_default();
        self.d_lang.set_selected(self.langs.iter().position(|x| *x == id).unwrap_or(0) as u32);
        self.d_indent.set_selected(INDENTS.iter().position(|x| *x == d.indent.get()).unwrap_or(1) as u32);
        self.d_enc.set_selected(Enc::ALL.iter().position(|x| *x == d.enc.get()).unwrap_or(0) as u32);
        self.d_eol.set_selected((d.eol.get() == Eol::Crlf) as u32);
        self.quiet.set(false);
        self.path.set_text(&d.file.borrow().parse_name());
        self.path.set_tooltip_text(Some(&d.file.borrow().parse_name()));
        for x in [&self.d_enc, &self.d_eol, &self.d_indent] {
            x.set_sensitive(!d.binary);
        }
        self.buttons();
        self.where_am_i();
    }

    // ---- Keresés ----

    fn show_find(&self, on: bool) {
        self.bar.set_visible(on);
        for d in self.docs.borrow().iter() {
            d.find.set_highlight(on);
        }
        let Some(d) = self.doc() else { return };
        if on {
            // A kijelölt szó legyen a keresett szöveg.
            if let Some((a, b)) = d.buf.selection_bounds().filter(|(a, b)| a.line() == b.line()) {
                self.q.set_text(&d.buf.text(&a, &b, false));
            }
            self.q.grab_focus();
            self.count();
        } else {
            d.view.grab_focus();
        }
    }

    fn select(&self, d: &Doc, a: &gtk::TextIter, b: &gtk::TextIter) {
        d.buf.select_range(a, b);
        d.view.scroll_to_mark(&d.buf.get_insert(), 0.12, false, 0.0, 0.0);
    }

    /// Az a találat, amelyen állunk. X11 alatt a beviteli mezőbe lépve a szövegből eltűnhet a kijelölés:
    /// ilyenkor a kurzornál kezdődő találat számít.
    fn current(&self, d: &Doc) -> Option<(gtk::TextIter, gtk::TextIter)> {
        if let Some((a, b)) = d.buf.selection_bounds() {
            return (d.find.occurrence_position(&a, &b) > 0).then_some((a, b));
        }
        let cur = d.buf.iter_at_offset(d.buf.cursor_position());
        d.find.forward(&cur).filter(|(a, _, _)| *a == cur).map(|(a, b, _)| (a, b))
    }

    /// Gépelés közben a kurzortól az első találatra ugrik.
    fn nearest(&self) {
        let Some(d) = self.doc() else { return };
        let from = d.buf.selection_bounds().map_or_else(|| d.buf.iter_at_offset(d.buf.cursor_position()), |s| s.0);
        if let Some((a, b, _)) = d.find.forward(&from) {
            self.select(&d, &a, &b);
        }
        self.count();
    }

    fn step(&self, next: bool) {
        let Some(d) = self.doc() else { return };
        let cur = d.buf.iter_at_offset(d.buf.cursor_position());
        let (a, b) = self.current(&d).or_else(|| d.buf.selection_bounds()).unwrap_or((cur, cur));
        let r = if next { d.find.forward(&b) } else { d.find.backward(&a) };
        if let Some((a, b, _)) = r {
            self.select(&d, &a, &b);
        }
        self.count();
    }

    fn replace_one(&self) {
        let Some(d) = self.doc().filter(|d| !d.binary) else { return };
        if let Some((mut a, mut b)) = self.current(&d) {
            if let Err(e) = d.find.replace(&mut a, &mut b, &self.w.text()) {
                self.error(tr("Csere"), e.message());
                return;
            }
            d.buf.place_cursor(&b);
        }
        self.step(true);
    }

    fn replace_all(&self) {
        let Some(d) = self.doc().filter(|d| !d.binary) else { return };
        if let Err(e) = d.find.replace_all(&self.w.text()) {
            self.error(tr("Csere"), e.message());
        }
    }

    fn count(&self) {
        let Some(d) = self.doc().filter(|_| self.bar.is_visible()) else { return };
        let all = d.find.occurrences_count();
        let at = self.current(&d).map_or(0, |(a, b)| d.find.occurrence_position(&a, &b));
        let bad = d.find.regex_error().is_some();
        self.hits.set_text(&if self.q.text().is_empty() || all < 0 && !bad {
            String::new()
        } else if bad {
            tr("Hibás minta").into()
        } else if all == 0 {
            tr("Nincs").into()
        } else if at > 0 {
            format!("{at} / {all}")
        } else {
            format!("{all}")
        });
    }

    fn ask_line(self: &Rc<Self>) {
        let Some(d) = self.doc() else { return };
        let e = gtk::Entry::builder().input_purpose(gtk::InputPurpose::Digits).activates_default(true).build();
        let dlg = Dialog::new(&self.win, tr("Ugrás sorra")).add(&dialogs::text(&trf("1 és {0} között", &[&d.buf.line_count()]))).add(&e).button(tr("Mégse"), "", || {}).button(tr("Ugrás"), "suggested-action", clone!(#[weak(rename_to = me)] self, #[strong] e, move || {
            if let Ok(n) = e.text().trim().parse::<i32>() {
                if let Some(i) = d.buf.iter_at_line((n - 1).clamp(0, d.buf.line_count() - 1)) {
                    me.select(&d, &i, &i);
                    d.view.grab_focus();
                }
            }
        }));
        dlg.show();
        e.grab_focus();
    }

    // ---- Billentyűk ----

    fn key(self: &Rc<Self>, key: gdk::Key, m: gdk::ModifierType) -> glib::Propagation {
        use gdk::Key as K;
        let ctrl = m.contains(gdk::ModifierType::CONTROL_MASK) && !m.contains(gdk::ModifierType::ALT_MASK);
        let shift = m.contains(gdk::ModifierType::SHIFT_MASK);
        // Nyitott listánál vagy menünél azé a billentyűzet.
        if gtk::prelude::GtkWindowExt::focus(&self.win).is_some_and(|w| w.ancestor(gtk::Popover::static_type()).is_some()) {
            return glib::Propagation::Proceed;
        }
        match key.to_lower() {
            K::F10 => self.b_menu.popup(),
            K::s if ctrl => self.save_now(shift),
            K::f if ctrl => {
                self.b_find.set_active(true);
                self.show_find(true);
            }
            K::h | K::r if ctrl => {
                self.b_find.set_active(true);
                self.show_find(true);
                if !self.q.text().is_empty() {
                    self.w.grab_focus();
                }
            }
            K::g if ctrl => self.ask_line(),
            K::w if ctrl => if let Some(d) = self.doc() { self.close_doc(&d) },
            K::q if ctrl => self.win.close(),
            K::Tab | K::Page_Down if ctrl => {
                let n = self.book.n_pages();
                self.book.set_current_page(Some((self.book.current_page().unwrap_or(0) + 1) % n.max(1)));
            }
            K::ISO_Left_Tab | K::Page_Up if ctrl => {
                let n = self.book.n_pages().max(1);
                self.book.set_current_page(Some((self.book.current_page().unwrap_or(0) + n - 1) % n));
            }
            K::F3 => self.step(!shift),
            K::Escape if self.bar.is_visible() => self.b_find.set_active(false),
            _ => return glib::Propagation::Proceed,
        }
        glib::Propagation::Stop
    }

    // ---- Mentés ----

    fn save_now(self: &Rc<Self>, elsewhere: bool) {
        let Some(d) = self.doc() else { return };
        if d.binary || (!elsewhere && !d.buf.is_modified()) {
            return;
        }
        let me = self.clone();
        glib::spawn_future_local(async move {
            me.save(&d, elsewhere).await;
            d.view.grab_focus();
        });
    }

    async fn pick(&self, d: &Doc) -> Option<gio::File> {
        let f = d.file.borrow().clone();
        let fd = gtk::FileDialog::builder().title(tr("Mentés más néven")).initial_name(d.name()).build();
        if f.is_native() {
            fd.set_initial_folder(f.parent().as_ref());
        }
        fd.save_future(Some(&self.win)).await.ok()
    }

    /// Igaz, ha a tartalom a lemezre került.
    async fn save(self: &Rc<Self>, d: &Rc<Doc>, elsewhere: bool) -> bool {
        if d.busy.replace(true) {
            return false;
        }
        self.buttons();
        let ok = self.save_steps(d, elsewhere).await;
        d.busy.set(false);
        self.mark(d);
        ok
    }

    async fn save_steps(self: &Rc<Self>, d: &Rc<Doc>, mut elsewhere: bool) -> bool {
        let mut to = d.file.borrow().clone();
        // Más helyre mentve a fájlválasztó már rákérdezett a felülírásra.
        let mut etag = d.etag.borrow().clone();
        let mut root = false;
        loop {
            if elsewhere {
                let Some(f) = self.pick(d).await else { return false };
                etag = if f.equal(&*d.file.borrow()) { d.etag.borrow().clone() } else { None };
                (to, root, elsewhere) = (f, false, false);
            }
            let edits = d.edits.get();
            let Some(raw) = encode(&d.text(), d.enc.get(), d.eol.get()) else {
                let r = ask(&self.win, tr("Ez a kódolás nem elég"), &trf("A szövegben olyan betű is van, amely {0} kódolással nem írható le.", &[&d.enc.get().name()]), &[(tr("Mégse"), ""), (tr("Mentés UTF-8 kódolással"), "suggested-action")]).await;
                if r != Some(1) {
                    return false;
                }
                d.enc.set(Enc::Utf8);
                self.refresh();
                continue;
            };
            let r = if root {
                self.save_as_root(&to, raw, etag.as_deref()).await
            } else {
                to.replace_contents_future(raw, etag.as_deref(), false, gio::FileCreateFlags::NONE).await.map(|x| x.1.map(String::from).unwrap_or_default()).map_err(|x| x.1)
            };
            match r {
                Ok(tag) => {
                    let moved = !to.equal(&*d.file.borrow());
                    d.etag.replace(Some(tag).filter(|t| !t.is_empty()));
                    d.stale.set(false);
                    if moved {
                        d.file.replace(to.clone());
                        self.watch(d);
                        if d.buf.language().is_none() && d.buf.char_count() < MAX_COLOR as i32 {
                            let l = sv::LanguageManager::default().guess_language(to.basename(), None);
                            d.buf.set_language(l.as_ref());
                            d.buf.set_highlight_syntax(l.is_some());
                        }
                    }
                    // Ha mentés közben is gépeltek, az a rész még nincs kiírva.
                    if d.edits.get() == edits {
                        d.buf.set_modified(false);
                    }
                    self.refresh();
                    return true;
                }
                Err(e) if e.matches(gio::IOErrorEnum::WrongEtag) => {
                    let t = trf("Egy másik program módosította a „{0}” fájlt, mióta megnyitottad. Ha a tiédet tartod meg, a másik változat elvész.", &[&d.name()]);
                    match ask(&self.win, tr("A fájl közben megváltozott"), &t, &[(tr("Betöltöm az újat"), ""), (tr("Mentés más néven…"), ""), (tr("Megtartom az enyémet"), "suggested-action")]).await {
                        Some(0) => {
                            self.reload(d).await;
                            return false;
                        }
                        Some(1) => elsewhere = true,
                        Some(2) => etag = None,
                        _ => return false,
                    }
                }
                Err(e) if e.matches(gio::IOErrorEnum::PermissionDenied) && to.path().is_some() && !root => {
                    let t = trf("A „{0}” fájlt ezzel a felhasználóval nem lehet írni. A rendszer bekéri a rendszergazdai jelszót.", &[&to.parse_name()]);
                    match ask(&self.win, tr("Rendszergazdai jog kell"), &t, &[(tr("Mentés más néven…"), ""), (tr("Mégse"), ""), (tr("Mentés rendszergazdaként"), "suggested-action")]).await {
                        Some(0) => elsewhere = true,
                        Some(2) => root = true,
                        _ => return false,
                    }
                }
                Err(e) if e.matches(gio::IOErrorEnum::Cancelled) => return false,
                Err(e) => {
                    let t = trf("„{0}”: {1}", &[&display(&to), &e.message()]);
                    match ask(&self.win, tr("A mentés nem sikerült"), &t, &[(tr("Mégse"), ""), (tr("Mentés más néven…"), "suggested-action")]).await {
                        Some(1) => elsewhere = true,
                        _ => return false,
                    }
                }
            }
        }
    }

    async fn tag(f: &gio::File) -> Option<String> {
        let i = f.query_info_future("etag::value", gio::FileQueryInfoFlags::NONE, glib::Priority::DEFAULT).await.ok()?;
        i.etag().map(|e| e.to_string())
    }

    async fn save_as_root(&self, to: &gio::File, raw: Vec<u8>, etag: Option<&str>) -> Result<String, glib::Error> {
        let fail = |t: &str| glib::Error::new(gio::IOErrorEnum::Failed, t);
        if etag.is_some() && Self::tag(to).await.is_some_and(|t| Some(t.as_str()) != etag) {
            return Err(glib::Error::new(gio::IOErrorEnum::WrongEtag, ""));
        }
        let Some(exe) = glib::find_program_in_path("pkexec") else {
            return Err(fail(tr("Hiányzik a pkexec program, ezért a rendszergazdai jelszót nem lehet bekérni.")));
        };
        // Hivatkozás helyett a célját írjuk, különben a hivatkozás szűnne meg.
        let path = to.path().ok_or_else(|| fail("?"))?;
        let path = std::fs::canonicalize(&path).unwrap_or(path);
        let len = raw.len().to_string();
        let args = [exe.as_os_str(), "/bin/sh".as_ref(), "-c".as_ref(), ROOT_SAVE.as_ref(), "carin".as_ref(), path.as_os_str(), len.as_ref()];
        let p = gio::Subprocess::newv(&args, gio::SubprocessFlags::STDIN_PIPE | gio::SubprocessFlags::STDERR_PIPE)?;
        let r = p.communicate_future(Some(&glib::Bytes::from_owned(raw))).await;
        match p.exit_status() {
            0 => Ok(Self::tag(to).await.unwrap_or_default()),
            126 => Err(glib::Error::new(gio::IOErrorEnum::Cancelled, "")),
            127 => Err(fail(tr("A jelszót nem lehetett bekérni. dwm és i3 alatt ehhez egy polkit-ügynöknek is futnia kell, például az lxpolkit programnak."))),
            _ => Err(fail(&r.ok().and_then(|x| x.1).map(|b| String::from_utf8_lossy(&b).trim().to_string()).filter(|t| !t.is_empty()).unwrap_or_else(|| tr("Ismeretlen hiba").into()))),
        }
    }

    // ---- Változás a lemezen ----

    fn watch(self: &Rc<Self>, d: &Rc<Doc>) {
        let f = d.file.borrow().clone();
        d.watch.take();
        if !f.is_native() {
            return;
        }
        let Ok(m) = f.monitor_file(gio::FileMonitorFlags::WATCH_MOVES, None::<&gio::Cancellable>) else { return };
        let wait: Rc<Cell<bool>> = Rc::default();
        m.connect_changed(clone!(#[weak(rename_to = me)] self, #[weak] d, move |_, _, _, _| {
            if wait.replace(true) {
                return;
            }
            let wait = wait.clone();
            glib::timeout_add_local_once(std::time::Duration::from_millis(300), clone!(#[weak] me, #[weak] d, move || {
                wait.set(false);
                glib::spawn_future_local(async move { me.compare(&d).await });
            }));
        }));
        d.watch.replace(Some(m));
    }

    async fn compare(self: &Rc<Self>, d: &Rc<Doc>) {
        let f = d.file.borrow().clone();
        let Some(tag) = Self::tag(&f).await else { return };
        if d.busy.get() || d.etag.borrow().as_deref() == Some(tag.as_str()) {
            return;
        }
        if d.buf.is_modified() {
            d.stale.set(true);
            self.buttons();
        } else {
            self.reload(d).await;
        }
    }

    async fn reload(self: &Rc<Self>, d: &Rc<Doc>) {
        let f = d.file.borrow().clone();
        let edits = d.edits.get();
        let Ok((raw, etag)) = f.load_contents_future().await else { return };
        let t = decode(&raw);
        // Betöltés közben elkezdett gépelést nem dobunk el; nem szöveggé vált fájlt nem veszünk át.
        if t.binary != d.binary || d.edits.get() != edits {
            d.stale.set(true);
            self.buttons();
            return;
        }
        let i = d.buf.iter_at_offset(d.buf.cursor_position());
        let (line, col) = (i.line(), i.line_offset());
        // Visszavonható, így a korábbi szöveg sem vész el.
        d.buf.begin_user_action();
        d.buf.set_text(&t.text);
        d.buf.end_user_action();
        if let Some(mut i) = d.buf.iter_at_line(line.min(d.buf.line_count() - 1)) {
            for _ in 0..col {
                if i.ends_line() || !i.forward_char() {
                    break;
                }
            }
            d.buf.place_cursor(&i);
        }
        d.enc.set(t.enc);
        d.eol.set(t.eol);
        d.etag.replace(etag.map(String::from));
        d.stale.set(false);
        d.buf.set_modified(false);
        self.mark(d);
        self.refresh();
    }

    // ---- Bezárás ----

    /// Igaz, ha a lap bezárható: mentve van, vagy a módosítást elvetik.
    async fn settle(self: &Rc<Self>, d: &Rc<Doc>) -> bool {
        if !d.buf.is_modified() || d.binary {
            return true;
        }
        self.book.set_current_page(self.book.page_num(&d.page));
        let t = trf("A „{0}” fájlban mentetlen módosítás van. Ha nem mented, elvész.", &[&d.name()]);
        match ask(&self.win, tr("Mented a módosításokat?"), &t, &[(tr("Elvetés"), ""), (tr("Mégse"), ""), (tr("Mentés"), "suggested-action")]).await {
            Some(0) => true,
            Some(2) => self.save(d, false).await && !d.buf.is_modified(),
            _ => false,
        }
    }

    fn remove(&self, d: &Rc<Doc>) {
        self.docs.borrow_mut().retain(|x| !Rc::ptr_eq(x, d));
        self.book.remove_page(self.book.page_num(&d.page));
        d.free();
        trim_later();
    }

    fn close_doc(self: &Rc<Self>, d: &Rc<Doc>) {
        let (me, d) = (self.clone(), d.clone());
        glib::spawn_future_local(async move {
            if me.settle(&d).await {
                me.remove(&d);
                if me.docs.borrow().is_empty() {
                    me.remember();
                    me.leave_if_empty();
                } else if let Some(d) = me.doc() {
                    me.refresh();
                    d.view.grab_focus();
                }
            }
        });
    }

    fn close_all(self: &Rc<Self>) -> glib::Propagation {
        self.remember();
        if !self.docs.borrow().iter().any(|d| d.buf.is_modified() && !d.binary) {
            self.gone();
            return glib::Propagation::Proceed;
        }
        let me = self.clone();
        glib::spawn_future_local(async move {
            let all = me.docs.borrow().clone();
            for d in all {
                if !me.settle(&d).await {
                    return;
                }
                me.remove(&d);
            }
            me.leave_if_empty();
        });
        glib::Propagation::Stop
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn same(b: &[u8], enc: Enc, eol: Eol) {
        let t = decode(b);
        assert!(!t.binary);
        assert_eq!((t.enc, t.eol), (enc, eol));
        assert_eq!(encode(&t.text, t.enc, t.eol).unwrap(), b, "nem ugyanaz jött vissza");
    }

    /// Módosítás nélkül mentve minden fájl bájtra ugyanaz marad.
    #[test]
    fn oda_vissza() {
        same("árvíz\nx".as_bytes(), Enc::Utf8, Eol::Lf);
        same(b"", Enc::Utf8, Eol::Lf);
        same(b"a\r\nb\r\n", Enc::Utf8, Eol::Crlf);
        same(b"a\r\nb\nc\r", Enc::Utf8, Eol::Mixed);
        same("\u{feff}é\n".as_bytes(), Enc::Utf8Bom, Eol::Lf);
        same(b"\xff\xfea\0\x51\x01\r\0\n\0", Enc::Utf16Le, Eol::Crlf);
        same(b"\xfe\xff\0a\x01\x51", Enc::Utf16Be, Eol::Lf);
        // Csupasz rendszeren a kódtábla hiányozhat, ilyenkor az ISO-8859-1 lép be; a bájtok akkor is épek maradnak.
        let b = b"t\xfbr\xf5 k\xf6r";
        same(b, decode(b).enc, Eol::Lf);
        // Van benne olyan bájt, amely a Windows-kódolásokban nem létezik.
        same(b"\xe9\x81\x98\x83\n\xff", decode(b"\xe9\x81\x98\x83\n\xff").enc, Eol::Lf);
    }

    #[test]
    fn nem_szoveg() {
        assert!(decode(b"\x7fELF\0\0\x01").binary);
        assert!(decode(b"abc\0").binary);
        assert!(encode("日本", Enc::Local, Eol::Lf).is_none());
        assert!(encode("ő", Enc::Latin1, Eol::Lf).is_none());
    }

    #[test]
    fn behuzas() {
        assert_eq!(indent_of("{\n  a = {\n    b = 1;\n  };\n}\n"), Some(2));
        assert_eq!(indent_of("fn a() {\n    if x {\n        y\n    }\n}\n"), Some(4));
        assert_eq!(indent_of("a:\n\tb\n\tc\n"), Some(0));
        assert_eq!(indent_of("egy\nkettő\n"), None);
    }

    /// A rendszergazdai mentés héjprogramja: jogokat megtart, csonka adatot nem ír ki.
    #[test]
    fn rendszergazdai_mentes() {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("carin-szerk-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let run = |name: &str, data: &[u8], len: usize| {
            let mut p = std::process::Command::new("/bin/sh").args(["-c", ROOT_SAVE, "carin"]).arg(dir.join(name)).arg(len.to_string()).stdin(std::process::Stdio::piped()).stderr(std::process::Stdio::null()).spawn().unwrap();
            p.stdin.take().unwrap().write_all(data).unwrap();
            p.wait().unwrap().success()
        };
        let f = dir.join("a b's.conf");
        std::fs::write(&f, "régi").unwrap();
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o640)).unwrap();
        assert!(run("a b's.conf", b"uj tartalom", 11));
        assert_eq!(std::fs::read(&f).unwrap(), b"uj tartalom");
        assert_eq!(std::fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o640);
        assert!(!run("a b's.conf", b"csonka", 99));
        assert_eq!(std::fs::read(&f).unwrap(), b"uj tartalom");
        assert!(run("uj.conf", b"", 0));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2, "átmeneti fájl maradt");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
