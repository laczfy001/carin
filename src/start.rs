//! Programok indítása úgy, hogy ne a Carin részének számítsanak.
//!
//! A systemd a gyermekfolyamatokat a szülő csoportjában hagyja, így a rendszerfigyelő a Carinhoz
//! számolná az innen indított programok memóriáját, és memóriahiánynál együtt is állítaná le őket.
//! Ezért minden program saját egységet kap, ahogy a GNOME is teszi. Systemd nélkül minden a régi módon megy.
use gtk::{gio, glib, prelude::*};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

/// Az egységnévben a kötőjel elválasztó, ezért a névben jelölni kell.
fn escape(id: &str) -> String {
    let mut out = String::new();
    for b in id.bytes().take(80) {
        match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'.' => out.push(b as char),
            _ => out.push_str(&format!("\\x{b:02x}")),
        }
    }
    out
}

fn unit_name(id: &str, pid: u32) -> String {
    format!("app-carin-{}-{pid}.scope", escape(id))
}

/// A folyamat és minden leszármazottja.
fn family(pid: u32) -> Vec<u32> {
    let mut pairs = vec![];
    for e in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Some(p) = e.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else { continue };
        let Ok(s) = std::fs::read_to_string(e.path().join("stat")) else { continue };
        // A név zárójelben áll, és szóköz is lehet benne: az utolsó zárójel után jön az állapot és a szülő.
        if let Some(q) = s.rsplit_once(')').and_then(|x| x.1.split_whitespace().nth(1)).and_then(|x| x.parse::<u32>().ok()) {
            pairs.push((p, q));
        }
    }
    let mut all = vec![pid];
    let mut n = 0;
    while n < all.len() {
        let parent = all[n];
        all.extend(pairs.iter().filter(|x| x.1 == parent && x.0 != parent).map(|x| x.0));
        n += 1;
    }
    all
}

/// Saját egységbe teszi a folyamatot. Várakozik, ezért nem a fő szálról kell hívni.
fn own_scope(pid: u32, id: &str, name: &str) -> bool {
    if !std::path::Path::new("/run/systemd/system").exists() {
        return false;
    }
    let none = None::<&gio::Cancellable>;
    let Ok(bus) = gio::bus_get_sync(gio::BusType::Session, none) else { return false };
    let unit = unit_name(id, pid);
    // A Delegate nélkül a systemd nem engedne utólag folyamatot áttenni ide.
    let props: Vec<(&str, glib::Variant)> = vec![("Description", name.to_variant()), ("PIDs", family(pid).to_variant()), ("CollectMode", "inactive-or-failed".to_variant()), ("Delegate", true.to_variant())];
    let aux: Vec<(&str, Vec<(&str, glib::Variant)>)> = vec![];
    let args = (unit.as_str(), "fail", props, aux).to_variant();
    let call = |what: &str, args: &glib::Variant| bus.call_sync(Some("org.freedesktop.systemd1"), "/org/freedesktop/systemd1", "org.freedesktop.systemd1.Manager", what, Some(args), None, gio::DBusCallFlags::NO_AUTO_START, 2000, none);
    if let Err(e) = call("StartTransientUnit", &args) {
        eprintln!("carin: {unit}: {}", e.message());
        return false;
    }
    // A hívás csak sorba állítja a kérést; az átkerülést meg kell várni.
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(1) {
        match std::fs::read_to_string(format!("/proc/{pid}/cgroup")) {
            Ok(s) if s.contains("app-carin-") && s.contains(&format!("-{pid}.scope")) => {
                // Ami közben indult, még a régi csoportba született: azt is áttesszük.
                let late: Vec<u32> = family(pid).into_iter().filter(|p| std::fs::read_to_string(format!("/proc/{p}/cgroup")).is_ok_and(|s| !s.contains(&format!("-{pid}.scope")))).collect();
                if !late.is_empty() {
                    if let Err(e) = call("AttachProcessesToUnit", &(unit.as_str(), "", late).to_variant()) {
                        eprintln!("carin: {unit}: {}", e.message());
                    }
                }
                return true;
            }
            Ok(_) => std::thread::sleep(Duration::from_millis(5)),
            Err(_) => return false,
        }
    }
    false
}

fn pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut p = [0; 2];
    if unsafe { libc::pipe2(p.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { (OwnedFd::from_raw_fd(p[0]), OwnedFd::from_raw_fd(p[1])) })
}

/// Elindítja a programot. Az új folyamat a tényleges indulás előtt megvárja, hogy a saját egységébe
/// kerüljön, így az általa indított folyamatok is mind oda tartoznak. Várakozik: külön szálról hívandó.
pub fn spawn(mut c: Command, id: &str, name: &str) -> io::Result<Child> {
    let (pid_r, pid_w) = pipe()?;
    let (go_r, go_w) = pipe()?;
    let (pr, pw, gr, gw) = (pid_r.as_raw_fd(), pid_w.as_raw_fd(), go_r.as_raw_fd(), go_w.as_raw_fd());
    // Fork után csak közvetlen rendszerhívások szerepelhetnek.
    unsafe {
        c.pre_exec(move || {
            libc::close(pr);
            libc::close(gw);
            let pid = libc::getpid().to_ne_bytes();
            libc::write(pw, pid.as_ptr().cast(), pid.len());
            let mut b = 0u8;
            libc::read(gr, (&mut b as *mut u8).cast(), 1);
            Ok(())
        });
    }
    std::thread::scope(|s| {
        // A spawn addig nem tér vissza, amíg a program el nem indult, ezért külön szálon fut.
        let t = s.spawn(move || c.spawn());
        let mut p = libc::pollfd { fd: pr, events: libc::POLLIN, revents: 0 };
        // Ha a folyamat létre sem jött, nincs mire várni.
        while unsafe { libc::poll(&mut p, 1, 20) } == 0 && !t.is_finished() {}
        if p.revents & libc::POLLIN != 0 {
            let mut b = [0u8; 4];
            if unsafe { libc::read(pr, b.as_mut_ptr().cast(), 4) } == 4 {
                own_scope(u32::from_ne_bytes(b), id, name);
            }
        }
        unsafe { libc::write(gw, [1u8].as_ptr().cast(), 1) };
        t.join().unwrap_or_else(|_| Err(io::Error::other("spawn")))
    })
}

/// Indítási környezet telepített programokhoz: elindulásuk után ezek is saját egységbe kerülnek.
pub fn context(w: &impl IsA<gtk::Widget>) -> gtk::gdk::AppLaunchContext {
    let ctx = w.display().app_launch_context();
    ctx.connect_launched(|_, app, data| {
        // D-Buson indított programnál nincs azonosító: azt eleve a systemd kezeli.
        let Some(pid) = glib::VariantDict::new(Some(data)).lookup::<i32>("pid").ok().flatten().filter(|p| *p > 0) else { return };
        let id = app.id().map(|i| i.trim_end_matches(".desktop").to_string()).unwrap_or_else(|| app.name().to_string());
        let name = app.name().to_string();
        std::thread::spawn(move || own_scope(pid as u32, &id, &name));
    });
    ctx
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn egysegnev() {
        assert_eq!(unit_name("org.gnome.TextEditor", 12), "app-carin-org.gnome.TextEditor-12.scope");
        assert_eq!(unit_name("Epic Games-1.0", 7), "app-carin-Epic\\x20Games\\x2d1.0-7.scope");
        assert_eq!(escape("ő"), "\\xc5\\x91");
    }

    #[test]
    fn leszarmazottak() {
        let mut c = Command::new("/bin/sh").args(["-c", "sleep 5 & wait"]).spawn().unwrap();
        let t = Instant::now();
        while family(c.id()).len() < 2 && t.elapsed().as_secs() < 3 {
            std::thread::sleep(Duration::from_millis(10));
        }
        let f = family(c.id());
        assert!(f.len() == 2 && f[0] == c.id());
        let _ = Command::new("kill").arg(f[1].to_string()).status();
        let _ = c.wait();
    }

    /// Systemd nélkül is elindul, a hibát pedig jelzi.
    #[test]
    fn inditas() {
        let mut c = Command::new("/bin/sh");
        c.args(["-c", "exit 3"]);
        assert_eq!(spawn(c, "proba", "Próba").unwrap().wait().unwrap().code(), Some(3));
        assert_eq!(spawn(Command::new("/nincs/ilyen"), "x", "x").unwrap_err().kind(), io::ErrorKind::NotFound);
    }
}
