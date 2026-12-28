//! Ki- és betömörítés a libarchive bsdtar programjával.
//!
//! A kitömörítés mindig egy új, ideiglenes mappába történik, és csak a kész tartalom kap végleges nevet:
//! így meglévő fájlt sosem ír felül, megszakításkor pedig nem marad félkész mappa.
//! A bsdtar magától elutasítja a célmappából kimutató („../”) neveket.
use std::fs;
use std::io::{Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Választható formátumok: kiterjesztés és a bsdtar kapcsolói.
pub const FORMATS: [(&str, &[&str]); 5] = [
    (".zip", &["--format", "zip"]),
    (".tar.gz", &["--format", "pax", "-z"]),
    (".tar.xz", &["--format", "pax", "-J"]),
    (".tar.zst", &["--format", "pax", "--zstd"]),
    (".7z", &["--format", "7zip"]),
];

const TARS: [&str; 13] = [".tar.gz", ".tar.bz2", ".tar.xz", ".tar.zst", ".tar.lzma", ".tar.lz4", ".tar.Z", ".tgz", ".tbz2", ".tbz", ".txz", ".tzst", ".tar"];
const PACKS: [&str; 10] = [".zip", ".7z", ".rar", ".jar", ".cab", ".cpio", ".iso", ".cbz", ".cbr", ".xpi"];
/// Egyetlen tömörített fájl, nem csomag.
const SINGLES: [&str; 6] = [".gz", ".bz2", ".xz", ".zst", ".lzma", ".lz4"];

fn ext_of<'a>(name: &str, list: &[&'a str]) -> Option<&'a str> {
    let low = name.to_lowercase();
    list.iter().find(|e| low.ends_with(&e.to_lowercase()) && low.len() > e.len()).copied()
}

pub fn is_archive(name: &str) -> bool {
    ext_of(name, &TARS).or_else(|| ext_of(name, &PACKS)).or_else(|| ext_of(name, &SINGLES)).is_some()
}

fn is_single(name: &str) -> bool {
    ext_of(name, &TARS).is_none() && ext_of(name, &PACKS).is_none() && ext_of(name, &SINGLES).is_some()
}

/// A csomag neve kiterjesztés nélkül.
pub fn stem(name: &str) -> &str {
    let e = ext_of(name, &TARS).or_else(|| ext_of(name, &PACKS)).or_else(|| ext_of(name, &SINGLES)).unwrap_or("");
    &name[..name.len() - e.len()]
}

#[derive(Debug)]
pub enum Fail {
    Cancelled,
    /// Nincs telepítve a bsdtar.
    Missing,
    Password,
    Text(String),
}

impl From<std::io::Error> for Fail {
    fn from(e: std::io::Error) -> Self {
        Fail::Text(e.to_string())
    }
}

/// Mit tegyen a futó művelet: a hívó mondja meg, a haladást pedig ő kapja.
pub trait Watch {
    fn cancelled(&self) -> bool;
    fn paused(&self) -> bool;
    fn progress(&self, done: u64);
}

fn run(mut cmd: Command, names: &[u8], secret: bool, w: &dyn Watch, done: impl Fn(u32) -> Option<u64>) -> Result<(), Fail> {
    // UTF-8 területi beállítás nélkül az ékezetes nevek nem csomagolhatók ki.
    // Saját munkamenetben nincs terminál, ezért a bsdtar a jelszót a bemenetről olvassa.
    // Így az sem a parancssorban, sem a folyamatlistában nem látszik.
    unsafe {
        use std::os::unix::process::CommandExt;
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let mut child = cmd.env("LC_ALL", "C.UTF-8").stdin(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| if e.kind() == std::io::ErrorKind::NotFound { Fail::Missing } else { e.into() })?;
    let pid = child.id();
    let mut input = child.stdin.take().expect("csővel indítottuk");
    let names = names.to_vec();
    let feed = std::thread::spawn(move || {
        let _ = input.write_all(&names);
    });
    let mut err = child.stderr.take().expect("csővel indítottuk");
    let errs = std::thread::spawn(move || {
        let mut v = vec![];
        let mut b = [0u8; 4096];
        // Csak a végét tartjuk meg, sok hibás fájlnál se nőjön a végtelenbe.
        while let Ok(n @ 1..) = err.read(&mut b) {
            v.extend_from_slice(&b[..n]);
            if v.len() > 65536 {
                v.drain(..v.len() - 32768);
            }
        }
        String::from_utf8_lossy(&v).into_owned()
    });
    let signal = |s: i32| unsafe {
        libc::kill(pid as i32, s);
    };
    let mut stopped = false;
    let status = loop {
        if w.cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(Fail::Cancelled);
        }
        if w.paused() != stopped {
            stopped = !stopped;
            signal(if stopped { libc::SIGSTOP } else { libc::SIGCONT });
        }
        if let Some(s) = child.try_wait()? {
            break s;
        }
        if let Some(n) = done(pid) {
            w.progress(n);
        }
        std::thread::sleep(std::time::Duration::from_millis(40));
    };
    let _ = feed.join();
    let errs = errs.join().unwrap_or_default();
    if status.success() {
        return Ok(());
    }
    let low = errs.to_lowercase();
    if (low.contains("passphrase") || low.contains("encrypted")) && !low.contains("not supported") && !low.contains("unsupported") && !secret {
        return Err(Fail::Password);
    }
    let last = errs.lines().rfind(|l| !l.trim().is_empty() && !l.contains("Error exit delayed")).unwrap_or("bsdtar");
    Err(Fail::Text(last.trim_start_matches("bsdtar: ").to_string()))
}

/// Hol tart a folyamat a megadott fájl olvasásában?
fn read_pos(pid: u32, file: &Path) -> Option<u64> {
    for e in fs::read_dir(format!("/proc/{pid}/fd")).ok()?.flatten() {
        if fs::read_link(e.path()).is_ok_and(|p| p == file) {
            let t = fs::read_to_string(format!("/proc/{pid}/fdinfo/{}", e.file_name().to_string_lossy())).ok()?;
            return t.lines().find_map(|l| l.strip_prefix("pos:")?.trim().parse().ok());
        }
    }
    None
}

/// Ideiglenes mappa törlése akkor is, ha a csomagban írásvédett mappák voltak.
pub fn wipe(p: &Path) {
    let Ok(m) = p.symlink_metadata() else { return };
    if m.is_dir() {
        let _ = fs::set_permissions(p, fs::Permissions::from_mode(0o700));
        for e in fs::read_dir(p).into_iter().flatten().flatten() {
            wipe(&e.path());
        }
        let _ = fs::remove_dir(p);
    } else {
        let _ = fs::remove_file(p);
    }
}

fn free_name(dir: &Path, name: &str) -> PathBuf {
    let mut p = dir.join(name);
    let mut n = 2;
    while p.symlink_metadata().is_ok() {
        p = dir.join(crate::ops::numbered(name, n));
        n += 1;
    }
    p
}

fn temp(dir: &Path) -> PathBuf {
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    dir.join(format!(".carin-{}-t{}.resz", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)))
}

/// A formátum saját kibontója, ha nincs bsdcat. (A Fedora például külön csomagban adja.)
fn own_tool(name: &str) -> &'static str {
    match ext_of(name, &SINGLES) {
        Some(".bz2") => "bzip2",
        Some(".xz" | ".lzma") => "xz",
        Some(".zst") => "zstd",
        Some(".lz4") => "lz4",
        _ => "gzip",
    }
}

/// Egyetlen tömörített fájl kibontása az első telepített programmal.
fn unpack_single(file: &Path, to: &Path, tools: &[&str], w: &dyn Watch) -> Result<(), Fail> {
    let mut last = Err(Fail::Missing);
    for t in tools {
        let mut c = Command::new(t);
        if *t != "bsdcat" {
            c.arg("-dc");
        }
        c.arg(file).stdout(fs::File::create(to)?);
        last = run(c, b"", true, w, |pid| read_pos(pid, file));
        if !matches!(last, Err(Fail::Missing)) {
            break;
        }
    }
    last
}

/// Kitömörít a `dir` mappába. Ha a csomagban egyetlen elem van, az kerül oda, különben egy, a csomagról elnevezett mappa.
pub fn extract(file: &Path, dir: &Path, password: Option<&str>, w: &dyn Watch) -> Result<PathBuf, Fail> {
    let file = &fs::canonicalize(file)?;
    let name = file.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let tmp = temp(dir);
    let pos = |pid| read_pos(pid, file);
    let r = (|| {
        if is_single(&name) {
            unpack_single(file, &tmp, &["bsdcat", own_tool(&name)], w)?;
            let to = free_name(dir, stem(&name));
            fs::rename(&tmp, &to)?;
            return Ok(to);
        }
        fs::create_dir(&tmp)?;
        let mut c = Command::new("bsdtar");
        c.arg("-xf").arg(file).arg("-C").arg(&tmp).args(["--no-same-owner", "--no-same-permissions"]).stdout(Stdio::null());
        let line = password.map(|p| format!("{p}\n")).unwrap_or_default();
        run(c, line.as_bytes(), false, w, pos)?;
        let mut inside: Vec<_> = fs::read_dir(&tmp)?.flatten().collect();
        // A macOS-es kísérőmappa ne számítson külön elemnek.
        if inside.len() == 2 {
            inside.retain(|e| e.file_name() != "__MACOSX");
        }
        if let [one] = inside.as_slice() {
            let to = free_name(dir, &one.file_name().to_string_lossy());
            let from = one.path();
            // Írásvédett mappát nem lehet áthelyezni, amíg nem írható.
            if from.symlink_metadata()?.is_dir() {
                let m = from.symlink_metadata()?.permissions().mode();
                fs::set_permissions(&from, fs::Permissions::from_mode(m | 0o700))?;
            }
            fs::rename(&from, &to)?;
            wipe(&tmp);
            return Ok(to);
        }
        let to = free_name(dir, stem(&name));
        fs::rename(&tmp, &to)?;
        Ok(to)
    })();
    if r.is_err() {
        wipe(&tmp);
    }
    r
}

/// A `dir` mappa megadott elemeit a `to` csomagba teszi. A formátumot a kiterjesztés dönti el.
pub fn compress(dir: &Path, names: &[std::ffi::OsString], to: &Path, w: &dyn Watch) -> Result<PathBuf, Fail> {
    let name = to.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let Some((_, opts)) = FORMATS.iter().find(|(e, _)| name.ends_with(e)) else { return Err(Fail::Text(name)) };
    let parent = to.parent().unwrap_or(dir);
    let tmp = temp(parent);
    let mut c = Command::new("bsdtar");
    // A neveket nullával elválasztva, a bemeneten adjuk át: így a „-C” vagy „@x” nevű fájl sem kapcsoló.
    c.arg("-cf").arg(&tmp).args(*opts).arg("-C").arg(dir).args(["--null", "-T", "-"]).stdout(Stdio::null());
    let mut list = vec![];
    for n in names {
        list.extend_from_slice(n.as_bytes());
        list.push(0);
    }
    let read = |pid: u32| fs::read_to_string(format!("/proc/{pid}/io")).ok()?.lines().find_map(|l| l.strip_prefix("rchar:")?.trim().parse().ok());
    let r = run(c, &list, true, w, read).and_then(|()| {
        let end = free_name(parent, &name);
        fs::rename(&tmp, &end)?;
        Ok(end)
    });
    if r.is_err() {
        wipe(&tmp);
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    struct Free;
    impl Watch for Free {
        fn cancelled(&self) -> bool {
            false
        }
        fn paused(&self) -> bool {
            false
        }
        fn progress(&self, _: u64) {}
    }
    struct StopAt(Cell<u32>);
    impl Watch for StopAt {
        fn cancelled(&self) -> bool {
            self.0.set(self.0.get() + 1);
            self.0.get() > 3
        }
        fn paused(&self) -> bool {
            false
        }
        fn progress(&self, _: u64) {}
    }

    fn dir(n: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("carin-csomag-{}-{n}", std::process::id()));
        wipe(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }
    fn have() -> bool {
        let ok = Command::new("bsdtar").arg("--version").output().is_ok();
        if !ok {
            eprintln!("kihagyva: nincs bsdtar");
        }
        ok
    }
    fn names(d: &Path) -> Vec<String> {
        let mut v: Vec<_> = fs::read_dir(d).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        v.sort();
        v
    }

    #[test]
    fn felismeres() {
        for n in ["a.zip", "A.ZIP", "b.tar.gz", "c.tgz", "d.7z", "e.rar", "log.gz"] {
            assert!(is_archive(n), "{n}");
        }
        for n in ["a.txt", "zip", ".zip", "kép.jpg", "doc.odt"] {
            assert!(!is_archive(n), "{n}");
        }
        assert_eq!((stem("mentés.tar.gz"), stem("a.b.zip"), stem("napló.txt.gz")), ("mentés", "a.b", "napló.txt"));
        assert!(is_single("napló.gz") && !is_single("a.tar.gz") && !is_single("a.tgz"));
    }

    #[test]
    fn oda_vissza_minden_formatum() {
        if !have() {
            return;
        }
        let d = dir("oda");
        fs::create_dir_all(d.join("be/ő mappa/üres")).unwrap();
        for n in ["ő mappa/ű fájl.txt", "@jel", "-C", "--furcsa név"] {
            fs::write(d.join("be").join(n), n).unwrap();
        }
        let items: Vec<_> = names(&d.join("be")).into_iter().map(Into::into).collect();
        for (e, _) in FORMATS {
            let a = compress(&d.join("be"), &items, &d.join(format!("csomag{e}")), &Free).unwrap();
            assert_eq!(a, d.join(format!("csomag{e}")));
            let out = extract(&a, &d, None, &Free).unwrap();
            assert!(out.file_name().unwrap().to_string_lossy().starts_with("csomag"), "{out:?}");
            assert_eq!(names(&out), names(&d.join("be")), "{e}");
            assert_eq!(fs::read_to_string(out.join("ő mappa/ű fájl.txt")).unwrap(), "ő mappa/ű fájl.txt");
            assert_eq!(fs::read_to_string(out.join("@jel")).unwrap(), "@jel");
            assert!(out.join("ő mappa/üres").is_dir());
        }
        assert!(names(&d).iter().all(|n| !n.contains("resz")), "{:?}", names(&d));
        wipe(&d);
    }

    #[test]
    fn semmit_nem_ir_felul() {
        if !have() {
            return;
        }
        let d = dir("felul");
        fs::write(d.join("a.txt"), "régi").unwrap();
        let z = compress(&d, &["a.txt".into()], &d.join("x.zip"), &Free).unwrap();
        fs::write(d.join("a.txt"), "új").unwrap();
        assert_eq!(extract(&z, &d, None, &Free).unwrap(), d.join("a (2).txt"));
        assert_eq!(fs::read_to_string(d.join("a.txt")).unwrap(), "új");
        assert_eq!(fs::read_to_string(d.join("a (2).txt")).unwrap(), "régi");
        assert_eq!(compress(&d, &["a.txt".into()], &d.join("x.zip"), &Free).unwrap(), d.join("x (2).zip"));
        wipe(&d);
    }

    #[test]
    fn kimutato_nevek_nem_jutnak_ki() {
        if !have() {
            return;
        }
        let d = dir("ki");
        fs::create_dir_all(d.join("cel/benn")).unwrap();
        fs::write(d.join("gonosz"), "x").unwrap();
        // A -P megtartja a „../” előtagot a csomagban.
        let ok = Command::new("bsdtar").args(["-P", "-cf"]).arg(d.join("cel/rossz.tar")).arg("-C").arg(d.join("cel/benn")).arg("../../gonosz").status().unwrap();
        assert!(ok.success());
        fs::remove_file(d.join("gonosz")).unwrap();
        assert!(extract(&d.join("cel/rossz.tar"), &d.join("cel"), None, &Free).is_err());
        assert!(!d.join("gonosz").exists());
        assert_eq!(names(&d.join("cel")), ["benn", "rossz.tar"]);
        wipe(&d);
    }

    #[test]
    fn hibas_csomag_es_megszakitas() {
        if !have() {
            return;
        }
        let d = dir("hiba");
        fs::write(d.join("rossz.zip"), "ez nem zip").unwrap();
        assert!(matches!(extract(&d.join("rossz.zip"), &d, None, &Free), Err(Fail::Text(_))));
        fs::write(d.join("nagy"), vec![9u8; 200 << 20]).unwrap();
        assert!(matches!(compress(&d, &["nagy".into()], &d.join("n.tar.xz"), &StopAt(Cell::new(0))), Err(Fail::Cancelled)));
        assert_eq!(names(&d), ["nagy", "rossz.zip"]);
        wipe(&d);
    }

    #[test]
    fn jelszavas_zip() {
        if !have() || Command::new("zip").arg("-v").output().is_err() {
            return;
        }
        let d = dir("jelszo");
        fs::write(d.join("titok.txt"), "x").unwrap();
        assert!(Command::new("zip").current_dir(&d).args(["-q", "-P", "Kulcs 1", "t.zip", "titok.txt"]).status().unwrap().success());
        fs::remove_file(d.join("titok.txt")).unwrap();
        assert!(matches!(extract(&d.join("t.zip"), &d, None, &Free), Err(Fail::Password)));
        assert!(matches!(extract(&d.join("t.zip"), &d, Some("rossz"), &Free), Err(Fail::Password)));
        assert_eq!(names(&d), ["t.zip"]);
        extract(&d.join("t.zip"), &d, Some("Kulcs 1"), &Free).unwrap();
        assert_eq!(names(&d), ["t.zip", "titok.txt"]);
        wipe(&d);
    }

    #[test]
    fn egyetlen_tomoritett_fajl() {
        if !have() || Command::new("gzip").arg("--version").output().is_err() {
            return;
        }
        let d = dir("egy");
        fs::write(d.join("napló.txt"), "sorok").unwrap();
        assert!(Command::new("gzip").arg(d.join("napló.txt")).status().unwrap().success());
        assert_eq!(extract(&d.join("napló.txt.gz"), &d, None, &Free).unwrap(), d.join("napló.txt"));
        assert_eq!(fs::read_to_string(d.join("napló.txt")).unwrap(), "sorok");
        // bsdcat nélkül (Fedora) a formátum saját programja bontja ki.
        let ki = d.join("ki.txt");
        unpack_single(&d.join("napló.txt.gz"), &ki, &["nincs-ilyen-program", own_tool("napló.txt.gz")], &Free).unwrap();
        assert_eq!(fs::read_to_string(&ki).unwrap(), "sorok");
        assert!(matches!(unpack_single(&d.join("napló.txt.gz"), &ki, &["nincs-ilyen-program"], &Free), Err(Fail::Missing)));
        assert_eq!((own_tool("a.XZ"), own_tool("a.zst"), own_tool("a.bz2")), ("xz", "zstd", "bzip2"));
        wipe(&d);
    }
}
