//! A felület nyelve: magyar, angol, német, spanyol vagy francia, a rendszer nyelve szerint.
//! A forrásban a magyar szöveg a kulcs, a fordítások az i18n.txt fájlban vannak.
use gtk::glib;
use std::collections::HashMap;
use std::fmt::Display;
use std::sync::OnceLock;

const LANGS: [&str; 5] = ["hu", "en", "de", "es", "fr"];
const TABLE: &str = include_str!("i18n.txt");

fn rows() -> impl Iterator<Item = Vec<String>> {
    TABLE.lines().filter(|l| !l.starts_with("# ") && !l.is_empty()).map(|l| l.split(" | ").map(|c| c.replace("\\n", "\n")).collect())
}

/// Az első ismert nyelv a rendszer sorrendjében. Ha egyik sem ismert, angol.
fn pick<'a>(names: impl Iterator<Item = &'a str>) -> usize {
    names.filter_map(|n| LANGS.iter().position(|l| n.split(['_', '.', '@']).next() == Some(l))).next().unwrap_or(1)
}

fn lang() -> usize {
    static L: OnceLock<usize> = OnceLock::new();
    *L.get_or_init(|| pick(glib::language_names().iter().map(|s| s.as_str())))
}

fn find(key: &str) -> Option<&'static str> {
    static M: OnceLock<HashMap<&'static str, &'static str>> = OnceLock::new();
    M.get_or_init(|| {
        rows()
            .filter_map(|r| {
                let text = r.get(lang())?.trim_end_matches("#1").to_string();
                Some((&*Box::leak(r[0].clone().into_boxed_str()), &*Box::leak(text.into_boxed_str())))
            })
            .collect()
    })
    .get(key)
    .copied()
}

/// Egy szöveg a felület nyelvén.
pub fn tr(key: &'static str) -> &'static str {
    find(key).unwrap_or(key)
}

fn fill(t: &str, args: &[&dyn Display]) -> String {
    // Egy menetben cserélünk, így a behelyettesített fájlnévben lévő „{1}” érintetlen marad.
    let mut out = String::new();
    let mut rest = t;
    while let Some(i) = rest.find('{') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        match rest[1..].find('}').and_then(|e| Some((e, args.get(rest[1..1 + e].parse::<usize>().ok()?)?))) {
            Some((e, a)) => {
                out.push_str(&a.to_string());
                rest = &rest[e + 2..];
            }
            None => {
                out.push('{');
                rest = &rest[1..];
            }
        }
    }
    out + rest
}

/// Szöveg behelyettesítéssel: `{0}`, `{1}`…
pub fn trf(key: &'static str, args: &[&dyn Display]) -> String {
    fill(tr(key), args)
}

/// Darabszámos szöveg: a szám a `{0}`, és ha van a táblában egyes számú alak, azt használja.
pub fn trn(key: &'static str, n: u64) -> String {
    let one = n == 1 || (n == 0 && LANGS[lang()] == "fr");
    let t = if one { find(&format!("{key}#1")) } else { None };
    fill(t.unwrap_or_else(|| tr(key)), &[&n])
}

pub fn is_hungarian() -> bool {
    LANGS[lang()] == "hu"
}

/// Tizedesjel az adott nyelven.
pub fn decimal() -> &'static str {
    if LANGS[lang()] == "en" { "." } else { "," }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn holes(t: &str) -> HashSet<String> {
        (0..4).map(|n| format!("{{{n}}}")).filter(|h| t.contains(h)).collect()
    }

    #[test]
    fn minden_sor_teljes() {
        let mut seen = HashSet::new();
        for r in rows() {
            assert_eq!(r.len(), 5, "nem öt nyelv: {r:?}");
            assert!(seen.insert(r[0].clone()), "kétszer szerepel: {}", r[0]);
            for c in &r {
                assert!(!c.trim().is_empty(), "üres fordítás: {r:?}");
                assert_eq!(holes(c), holes(&r[0]), "eltérő behelyettesítés: {r:?}");
                assert_eq!(c.contains('…') && c.ends_with('…'), r[0].ends_with('…'), "eltérő …: {r:?}");
            }
        }
    }

    /// Minden, amit a forrás kér, szerepel a táblában, és a táblában nincs felesleges sor.
    #[test]
    fn minden_szoveg_le_van_forditva() {
        let src = [include_str!("ops.rs"), include_str!("util.rs"), include_str!("dialogs.rs"), include_str!("dnd.rs"), include_str!("editor.rs"), include_str!("openwith.rs"), include_str!("props.rs"), include_str!("sidebar.rs"), include_str!("pane.rs"), include_str!("tabs.rs"), include_str!("ui.rs")].join("\n");
        let mut used = HashSet::new();
        for f in ["tr(\"", "trf(\"", "trn(\""] {
            for (i, _) in src.match_indices(f) {
                if i > 0 && src.as_bytes()[i - 1].is_ascii_alphanumeric() {
                    continue;
                }
                let r = &src[i + f.len()..];
                used.insert(r[..r.find('"').unwrap()].replace("\\n", "\n"));
            }
        }
        let have: HashSet<String> = rows().map(|r| r[0].trim_end_matches("#1").to_string()).collect();
        assert!(used.len() > 150);
        assert_eq!(used.difference(&have).collect::<Vec<_>>(), Vec::<&String>::new(), "nincs lefordítva");
        assert_eq!(have.difference(&used).collect::<Vec<_>>(), Vec::<&String>::new(), "nem használt sor");
    }

    #[test]
    fn nyelvvalasztas() {
        assert_eq!(pick(["hu_HU.UTF-8", "hu_HU", "hu", "C"].into_iter()), 0);
        assert_eq!(pick(["de_AT.UTF-8", "de_AT", "de", "C"].into_iter()), 2);
        assert_eq!(pick(["sv_SE", "sv", "fr", "C"].into_iter()), 4);
        assert_eq!(pick(["pl_PL", "pl", "C"].into_iter()), 1);
        assert_eq!(pick(["C"].into_iter()), 1);
    }

    #[test]
    fn behelyettesites() {
        assert_eq!(fill("{1} / {0} {x}", &[&"a{1}", &2]), "2 / a{1} {x}");
    }
}
