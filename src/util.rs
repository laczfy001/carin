use crate::i18n::{decimal, tr};
use gtk::{gio, glib, prelude::*};
use std::path::PathBuf;

pub fn size(b: u64) -> String {
    size_in(b, decimal())
}

fn size_in(b: u64, point: &str) -> String {
    const U: [&str; 6] = ["B", "kB", "MB", "GB", "TB", "PB"];
    let (mut v, mut i) = (b as f64, 0);
    while v >= 999.5 && i < 5 {
        v /= 1000.0;
        i += 1;
    }
    if i == 0 || v >= 100.0 { format!("{v:.0} {}", U[i]) } else { format!("{v:.1} {}", U[i]).replace('.', point) }
}

pub fn date(t: i64) -> String {
    if t <= 0 {
        return "–".into();
    }
    glib::DateTime::from_unix_local(t).and_then(|d| d.format("%Y-%m-%d %H:%M")).map(|s| s.into()).unwrap_or_default()
}

pub fn modified(i: &gio::FileInfo) -> i64 {
    i.attribute_uint64("time::modified") as i64
}

pub fn is_dir(i: &gio::FileInfo) -> bool {
    match i.file_type() {
        gio::FileType::Directory | gio::FileType::Mountable => true,
        gio::FileType::Shortcut => i.attribute_string("standard::target-uri").is_some(),
        _ => false,
    }
}

pub fn file_of(i: &gio::FileInfo) -> gio::File {
    i.attribute_object("standard::file").and_downcast::<gio::File>().expect("a DirectoryList mindig beállítja")
}

pub fn ctype(i: &gio::FileInfo) -> String {
    i.attribute_string("standard::content-type").or_else(|| i.attribute_string("standard::fast-content-type")).map(|s| s.into()).unwrap_or_default()
}

/// A típus olvasható neve.
pub fn kind(i: &gio::FileInfo) -> String {
    if is_dir(i) { tr("Mappa").into() } else { gio::content_type_get_description(&ctype(i)).into() }
}

/// Rövid típus keskeny oszlopba: a kiterjesztés, annak híján a teljes név.
pub fn short_kind(i: &gio::FileInfo) -> String {
    if is_dir(i) {
        return tr("Mappa").into();
    }
    match ext(&i.display_name()) {
        Some(e) => e,
        None => kind(i),
    }
}

fn ext(name: &str) -> Option<String> {
    let (stem, e) = name.rsplit_once('.')?;
    (!stem.is_empty() && !e.is_empty() && e.chars().count() <= 6 && e.chars().all(|c| c.is_alphanumeric())).then(|| e.to_uppercase())
}

pub fn bytes(i: &gio::FileInfo) -> u64 {
    i.attribute_uint64("standard::size")
}

pub fn is_image(i: &gio::FileInfo) -> bool {
    i.file_type() == gio::FileType::Regular && ctype(i).starts_with("image/")
}

/// Szövegként szerkeszthető-e. Üres és ismeretlen típusú kis fájlnál is igaz: azt a szerkesztő dönti el.
pub fn is_text(i: &gio::FileInfo) -> bool {
    if i.file_type() != gio::FileType::Regular {
        return false;
    }
    let ct = ctype(i);
    let n = i.display_name().to_lowercase();
    gio::content_type_is_a(&ct, "text/plain")
        || ct.starts_with("text/")
        || matches!(ct.as_str(), "" | "application/x-zerosize" | "application/json" | "application/xml" | "application/toml" | "application/yaml" | "application/x-yaml" | "application/x-shellscript" | "application/x-desktop" | "application/javascript" | "application/sql" | "image/svg+xml")
        || [".nix", ".conf", ".config", ".cfg", ".ini", ".toml", ".yml", ".yaml", ".lock", ".env", ".service", ".rules", ".md", ".txt", ".log", ".srt"].iter().any(|e| n.ends_with(e))
        || ct == "application/octet-stream" && !n[1.min(n.len())..].contains('.') && bytes(i) < 1_000_000
}

pub fn is_appimage(i: &gio::FileInfo) -> bool {
    i.file_type() == gio::FileType::Regular && (matches!(ctype(i).as_str(), "application/vnd.appimage" | "application/x-iso9660-appimage" | "application/x-appimage") || i.display_name().to_lowercase().ends_with(".appimage"))
}

/// Olyan fájl, amelynek a futtatása értelmes: AppImage, program vagy parancsfájl.
pub fn is_program(i: &gio::FileInfo) -> bool {
    is_appimage(i) || i.file_type() == gio::FileType::Regular && gio::content_type_can_be_executable(&ctype(i)) && !ctype(i).eq("text/plain")
}

/// A képet csak akkor olvassuk be, ha elérhető útvonalon, és hálózatról nem túl nagy.
pub fn image_path(i: &gio::FileInfo) -> Option<PathBuf> {
    let mut f = file_of(i);
    if is_trash(&f) {
        // A kuka elemei mögött helyi fájl van.
        f = gio::File::for_uri(&i.attribute_string("standard::target-uri")?);
    }
    let max = if f.is_native() { 200_000_000 } else { 15_000_000 };
    (is_image(i) && bytes(i) <= max).then(|| f.path()).flatten()
}

pub fn mode(m: u32) -> String {
    "rwxrwxrwx".chars().enumerate().map(|(i, c)| if m >> (8 - i) & 1 == 1 { c } else { '-' }).collect()
}

/// A felszabadított memóriát vissza is adja a rendszernek. Nagy mappa vagy szöveg bezárása után érdemes hívni.
pub fn trim_later() {
    glib::timeout_add_local_once(std::time::Duration::from_secs(1), || {
        #[cfg(target_env = "gnu")]
        unsafe {
            libc::malloc_trim(0);
        }
    });
}

/// A beírt hely: cím, teljes útvonal, vagy az éppen nyitott mappához képest értendő név.
pub fn place_of(t: &str, here: &gio::File) -> gio::File {
    let t = t.trim();
    match address(t) {
        Some(u) => gio::File::for_uri(&u),
        None if t.starts_with(['/', '~']) => gio::File::for_parse_name(t),
        None => here.resolve_relative_path(t),
    }
}

pub fn home() -> gio::File {
    gio::File::for_path(glib::home_dir())
}

/// Kisbetű ékezet nélkül.
fn plain_letter(c: char) -> char {
    match c {
        'á' | 'à' | 'â' | 'ä' | 'ã' | 'å' => 'a',
        'é' | 'è' | 'ê' | 'ë' => 'e',
        'í' | 'ì' | 'î' | 'ï' => 'i',
        'ó' | 'ò' | 'ô' | 'ö' | 'õ' | 'ő' => 'o',
        'ú' | 'ù' | 'û' | 'ü' | 'ű' => 'u',
        'ç' => 'c',
        'ñ' => 'n',
        'ß' => 's',
        c => c,
    }
}

/// A név ezzel kezdődik-e. Az ékezet nélkül gépelt betű az ékezetesre is illik, fordítva nem.
pub fn starts_with(name: &str, key: &str) -> bool {
    let mut n = name.chars().flat_map(|c| c.to_lowercase());
    key.chars().all(|k| n.next().is_some_and(|c| c == k || plain_letter(c) == k))
}

pub fn is_trash(f: &gio::File) -> bool {
    f.has_uri_scheme("trash")
}

/// Úgy néz ki, mint egy cím vagy útvonal, nem mint egy szűrőszöveg?
pub fn is_address(t: &str) -> bool {
    let t = t.trim();
    t.contains("://") || t.starts_with(['/', '~']) || t.starts_with("\\\\")
}

/// A beírt címből szabványos cím: „cifs://”, „//szerver/megosztás” és „\\szerver\megosztás” is lehet.
/// A címbe írt jelszót kihagyjuk, azt a csatlakozás külön kéri be.
pub fn address(t: &str) -> Option<String> {
    let t = t.trim();
    let t = if t.starts_with("\\\\") { t.replace('\\', "/") } else { t.to_string() };
    let t = if t.starts_with("//") && !t.starts_with("///") { format!("smb:{t}") } else { t };
    let (scheme, rest) = t.split_once("://")?;
    let scheme = match scheme.to_lowercase().as_str() {
        "cifs" | "smb" => "smb".to_string(),
        "ssh" | "sftp" => "sftp".to_string(),
        s => s.to_string(),
    };
    let (auth, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let auth = match auth.rsplit_once('@') {
        Some((user, host)) => format!("{}@{host}", user.split(':').next().unwrap_or("")),
        None => auth.to_string(),
    };
    let path = glib::Uri::escape_string(path, Some("/%!$&'()*+,;=:@"), false);
    Some(format!("{scheme}://{auth}{path}"))
}

/// Olvasható név egy mappához vagy hálózati címhez.
pub fn label(f: &gio::File) -> String {
    if f.equal(&home()) {
        return tr("Saját mappa").into();
    }
    if is_trash(f) && f.parent().is_none() {
        return tr("Kuka").into();
    }
    let base = f.basename().map(|b| b.to_string_lossy().into_owned()).unwrap_or_default();
    if !base.is_empty() && base != "/" {
        return base;
    }
    if f.is_native() {
        return tr("Fájlrendszer").into();
    }
    match glib::Uri::parse(&f.uri(), glib::UriFlags::PARSE_RELAXED) {
        Ok(u) => {
            let p = u.path().trim_matches('/').to_string();
            let h = u.host().map(|h| h.to_string()).unwrap_or_default();
            match (h.is_empty(), p.is_empty()) {
                (true, _) => f.uri().into(),
                (_, true) => h,
                _ => format!("{h}/{p}"),
            }
        }
        Err(_) => f.uri().into(),
    }
}

pub fn config(name: &str) -> PathBuf {
    glib::user_config_dir().join("carin").join(name)
}

/// A program korábban Fájlkezelő néven futott: a beállításait egyszer átvesszük.
pub fn adopt_old_config() {
    let (old, new) = (glib::user_config_dir().join("fajlkezelo"), glib::user_config_dir().join("carin"));
    if new.exists() || !old.is_dir() || std::fs::create_dir_all(&new).is_err() {
        return;
    }
    for f in ["beallitasok.ini", "halozat"] {
        let _ = std::fs::copy(old.join(f), new.join(f));
    }
}

pub fn save(name: &str, text: &str) {
    let p = config(name);
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    if let Err(e) = glib::file_set_contents(&p, text.as_bytes()) {
        eprintln!("carin: {}: {e}", p.display());
    }
}

/// Elmentett hálózati meghajtó: cím és név.
#[derive(Clone, Debug, PartialEq)]
pub struct Place {
    pub uri: String,
    pub name: String,
}

pub fn places() -> Vec<Place> {
    parse_places(&std::fs::read_to_string(config("halozat")).unwrap_or_default())
}

pub fn save_places(v: &[Place]) {
    save("halozat", &v.iter().map(|p| format!("{} {}\n", p.uri, p.name)).collect::<String>());
}

/// A GTK könyvjelzőfájl formátuma: „cím név” soronként. A jelszót tartalmazó címből a jelszót kihagyjuk.
pub fn parse_places(text: &str) -> Vec<Place> {
    let mut v: Vec<Place> = vec![];
    for l in text.lines() {
        let (uri, name) = l.trim().split_once(' ').unwrap_or((l.trim(), ""));
        let Some(uri) = address(uri) else { continue };
        let scheme = uri.split("://").next().unwrap_or("");
        if !matches!(scheme, "smb" | "sftp" | "ssh" | "nfs" | "ftp" | "ftps" | "dav" | "davs" | "afp") {
            continue;
        }
        if v.iter().any(|p| p.uri.trim_end_matches('/') == uri.trim_end_matches('/')) {
            continue;
        }
        let name = if name.trim().is_empty() { label(&gio::File::for_uri(&uri)) } else { name.trim().into() };
        v.push(Place { uri, name });
    }
    v
}

/// A Thunar és a többi GTK-program közös könyvjelzői.
pub fn thunar_places() -> Vec<Place> {
    let a = std::fs::read_to_string(glib::user_config_dir().join("gtk-3.0/bookmarks")).unwrap_or_default();
    let b = std::fs::read_to_string(glib::home_dir().join(".gtk-bookmarks")).unwrap_or_default();
    parse_places(&format!("{a}\n{b}"))
}

/// Kézzel vagy fstabból csatolt hálózati fájlrendszerek. Csak a listát olvassa, a meghajtót nem érinti.
pub fn system_net_mounts(mounts: &str) -> Vec<(PathBuf, String)> {
    let un = |s: &str| s.replace("\\040", " ").replace("\\011", "\t").replace("\\134", "\\");
    mounts
        .lines()
        .filter_map(|l| {
            let mut p = l.split(' ');
            let (_, dir, ty) = (p.next()?, p.next()?, p.next()?);
            let kind = match ty {
                "nfs" | "nfs4" => "NFS",
                "cifs" | "smb3" => "CIFS",
                "fuse.sshfs" => "SSHFS",
                "fuse.rclone" => "rclone",
                "davfs" | "fuse.davfs" => "WebDAV",
                _ => return None,
            };
            Some((PathBuf::from(un(dir)), kind.into()))
        })
        .collect()
}

/// Az fstabban szereplő hálózati csatolás.
#[derive(Debug, PartialEq)]
pub struct NetEntry {
    pub dir: PathBuf,
    pub kind: &'static str,
    /// Rendszergazdai jog nélkül is csatolható.
    pub user: bool,
}

pub fn fstab_net(text: &str) -> Vec<NetEntry> {
    text.lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .filter_map(|l| {
            let p: Vec<&str> = l.split_whitespace().collect();
            let kind = match *p.get(2)? {
                "cifs" | "smb3" => "CIFS",
                "nfs" | "nfs4" => "NFS",
                "davfs" => "WebDAV",
                "fuse.sshfs" | "sshfs" => "SSHFS",
                _ => return None,
            };
            let user = p.get(3).is_some_and(|o| o.split(',').any(|o| matches!(o, "user" | "users")));
            let dir = PathBuf::from(p[1].replace("\\040", " "));
            dir.is_absolute().then_some(NetEntry { dir, kind, user })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn meretek() {
        assert_eq!(size_in(0, ","), "0 B");
        assert_eq!(size_in(999, ","), "999 B");
        assert_eq!(size_in(5_200_000, ","), "5,2 MB");
        assert_eq!(size_in(999_999, ","), "1,0 MB");
        assert_eq!(mode(0o100754), "rwxr-xr--");
    }
    #[test]
    fn beirt_hely() {
        let h = gio::File::for_path("/a/b");
        assert_eq!(place_of(" cel ", &h).path().unwrap(), PathBuf::from("/a/b/cel"));
        assert_eq!(place_of("../x", &h).path().unwrap(), PathBuf::from("/a/x"));
        assert_eq!(place_of("/c", &h).path().unwrap(), PathBuf::from("/c"));
        assert_eq!(place_of("smb://s/m", &h).uri(), "smb://s/m");
    }
    #[test]
    fn kiterjesztes() {
        assert_eq!(ext("a.tar.gz").as_deref(), Some("GZ"));
        assert_eq!(ext("flake.nix").as_deref(), Some("NIX"));
        assert!(ext(".bashrc").is_none() && ext("Makefile").is_none() && ext("a.").is_none() && ext("jegyzet. ma este").is_none());
    }
    #[test]
    fn konyvjelzok() {
        let v = parse_places("file:///home/x Képek\nsmb://nas.local/media NAS média\nsftp://pista:titok@iroda/munka\nsmb://nas.local/media/ ismét\nhibás sor\n");
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].name, "NAS média");
        assert_eq!(v[1].uri, "sftp://pista@iroda/munka");
    }
    #[test]
    fn nevkezdet() {
        assert!(starts_with("Árvíz.txt", "ar") && starts_with("Árvíz.txt", "ár") && starts_with("ŐSZ", "o"));
        assert!(!starts_with("Arany", "ár") && !starts_with("a", "ab"));
    }
    #[test]
    fn cimek() {
        let a = |t: &str| address(t).unwrap();
        assert_eq!(a("smb://192.168.1.10/média"), "smb://192.168.1.10/m%C3%A9dia");
        assert_eq!(a(" CIFS://192.168.1.10/kozos/al mappa "), "smb://192.168.1.10/kozos/al%20mappa");
        assert_eq!(a("//192.168.1.10/kozos"), "smb://192.168.1.10/kozos");
        assert_eq!(a("\\\\nas\\kozos\\x"), "smb://nas/kozos/x");
        assert_eq!(a("smb://pista:titok@nas/a%20b"), "smb://pista@nas/a%20b");
        assert!(address("/home/x").is_none() && address("képek").is_none());
        assert!(is_address("~/x") && is_address("//a/b") && !is_address("img_41"));
    }
    #[test]
    fn fstab() {
        let v = fstab_net("# //x /y cifs\n//nas/a /mnt/a\\040b cifs credentials=/etc/c,users,noauto 0 0\nUUID=1 / ext4 defaults 0 1\nnas:/m /mnt/m nfs defaults 0 0\n");
        assert_eq!(v.len(), 2);
        assert_eq!((v[0].dir.to_str().unwrap(), v[0].kind, v[0].user), ("/mnt/a b", "CIFS", true));
        assert!(!v[1].user);
    }
    #[test]
    fn csatolasok() {
        let v = system_net_mounts("nas:/m /mnt/a\\040b nfs4 rw 0 0\n/dev/sda1 / ext4 rw 0 0\n");
        assert_eq!(v, vec![(PathBuf::from("/mnt/a b"), "NFS".to_string())]);
    }
}
