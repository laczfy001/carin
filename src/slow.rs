//! Hálózati csatolások, amelyek bármikor elnémulhatnak.
//!
//! Ha a kiszolgáló nem válaszol, a rendszer minden rajta végzett hívást megállít, akár percekre. Ilyen hívás a fő
//! szálon az egész felületet befagyasztaná, ezért előbb a csatolások listájából, a meghajtó érintése nélkül
//! megnézzük, hogy egy útvonal ilyen helyre visz-e, és ha igen, csak külön szálon nyúlunk hozzá.
use gtk::{gio, glib, prelude::*};
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

/// Minden csatolás, amely várakoztathat. Az automatikus csatolási pont is ilyen: a megérintése indítja a csatolást.
fn slow_mounts(mounts: &str) -> Vec<PathBuf> {
    let un = |s: &str| s.replace("\\040", " ").replace("\\011", "\t").replace("\\134", "\\");
    mounts
        .lines()
        .filter_map(|l| {
            let mut p = l.split(' ');
            let (dir, ty) = (p.nth(1)?, p.next()?);
            let net = matches!(ty, "nfs" | "nfs4" | "cifs" | "smb3" | "smbfs" | "davfs" | "autofs" | "ceph" | "9p" | "afs") || ty.starts_with("fuse.") && !matches!(ty, "fuse.gvfsd-fuse" | "fuse.portal" | "fuse.ntfs-3g" | "fuse.ntfs" | "fuse.exfat" | "fuse.mergerfs" | "fuse.lxcfs") && !ty.to_lowercase().contains("appimage");
            net.then(|| PathBuf::from(un(dir)))
        })
        .collect()
}

/// A csatolási pont, amelyre az útvonal visz. A hivatkozásokat lépésenként követi, és a csatolás határánál megáll.
fn root_in(p: &Path, slow: &[PathBuf]) -> Option<PathBuf> {
    let mut todo: Vec<std::ffi::OsString> = vec![];
    let push = |todo: &mut Vec<std::ffi::OsString>, p: &Path| {
        for c in p.components().rev() {
            match c {
                Component::Normal(n) => todo.push(n.into()),
                Component::ParentDir => todo.push("..".into()),
                _ => {}
            }
        }
    };
    push(&mut todo, p);
    let mut at = PathBuf::from("/");
    let mut links = 0;
    while let Some(n) = todo.pop() {
        if n == ".." {
            at.pop();
            continue;
        }
        at.push(&n);
        if let Some(s) = slow.iter().find(|s| at == **s) {
            return Some(s.clone());
        }
        if let Ok(t) = std::fs::read_link(&at) {
            links += 1;
            if links > 40 {
                return None;
            }
            if t.is_absolute() { at = PathBuf::from("/") } else { at.pop(); }
            push(&mut todo, &t);
        }
    }
    None
}

/// Az a hálózati csatolás, amelyen ez a hely van. Helyi fájlnál és gvfs-címnél `None`.
pub fn mount_of(f: &gio::File) -> Option<PathBuf> {
    let p = f.path().filter(|_| f.is_native())?;
    let slow = slow_mounts(&std::fs::read_to_string("/proc/self/mounts").unwrap_or_default());
    if slow.is_empty() { None } else { root_in(&p, &slow) }
}

/// Megvan-e? Hálózati helyről azt feltételezzük, hogy igen: majd a betöltés kideríti.
pub fn exists(f: &gio::File) -> bool {
    mount_of(f).is_some() || f.query_exists(None::<&gio::Cancellable>)
}

/// Fájl vagy mappa figyelése. Eldobáskor leáll.
///
/// Hálózati helyen a GLib figyelője nem használható, külön szálról sem: amíg ott elakad, egy közös zárral az összes
/// többi figyelést is feltartja. Ezért ott saját, teljesen független inotify-t nyitunk.
pub enum Watch {
    Here(gio::FileMonitor),
    Away(OwnedFd),
}

impl Drop for Watch {
    fn drop(&mut self) {
        match self {
            Watch::Here(m) => {
                m.cancel();
            }
            // Erre ébred fel és lép ki a figyelő szál.
            Watch::Away(stop) => unsafe {
                libc::eventfd_write(stop.as_raw_fd(), 1);
            },
        }
    }
}

impl Watch {
    pub fn new(f: &gio::File, dir: bool, seen: impl Fn() + 'static) -> Option<Self> {
        if mount_of(f).is_none() {
            let (fl, no) = (gio::FileMonitorFlags::WATCH_MOVES, None::<&gio::Cancellable>);
            let m = if dir { f.monitor_directory(fl, no) } else { f.monitor_file(fl, no) }.ok()?;
            m.connect_changed(move |_, _, _, _| seen());
            return Some(Watch::Here(m));
        }
        Self::away(f, dir, seen)
    }

    fn away(f: &gio::File, dir: bool, seen: impl Fn() + 'static) -> Option<Self> {
        let p = f.path()?;
        // Fájlnál is a mappáját figyeljük, mert mentéskor a fájlt gyakran egy új váltja fel.
        let (at, name) = if dir { (p, None) } else { (p.parent()?.to_path_buf(), Some(p.file_name()?.to_os_string())) };
        let stop = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC) };
        if stop < 0 {
            return None;
        }
        let stop = unsafe { OwnedFd::from_raw_fd(stop) };
        let quit = stop.try_clone().ok()?;
        let (tx, rx) = async_channel::bounded::<()>(1);
        std::thread::spawn(move || listen(&at, name.as_deref(), &quit, &tx));
        glib::spawn_future_local(async move {
            while rx.recv().await.is_ok() {
                seen();
            }
        });
        Some(Watch::Away(stop))
    }
}

/// A figyelő szál. Ha a meghajtó néma, itt áll meg, és senki mást nem tart fel.
fn listen(at: &Path, name: Option<&std::ffi::OsStr>, quit: &OwnedFd, tx: &async_channel::Sender<()>) {
    let Ok(path) = std::ffi::CString::new(at.as_os_str().as_bytes()) else { return };
    let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC) };
    if fd < 0 {
        return;
    }
    let mut file = std::fs::File::from(unsafe { OwnedFd::from_raw_fd(fd) });
    let mask = libc::IN_MODIFY | libc::IN_ATTRIB | libc::IN_CLOSE_WRITE | libc::IN_MOVED_FROM | libc::IN_MOVED_TO | libc::IN_CREATE | libc::IN_DELETE | libc::IN_DELETE_SELF | libc::IN_MOVE_SELF | libc::IN_ONLYDIR;
    if unsafe { libc::inotify_add_watch(fd, path.as_ptr(), mask) } < 0 {
        return;
    }
    let mut buf = [0u8; 8192];
    const HEAD: usize = std::mem::size_of::<libc::inotify_event>();
    loop {
        let mut p = [libc::pollfd { fd, events: libc::POLLIN, revents: 0 }, libc::pollfd { fd: quit.as_raw_fd(), events: libc::POLLIN, revents: 0 }];
        if unsafe { libc::poll(p.as_mut_ptr(), 2, -1) } < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return;
        }
        if p[1].revents != 0 {
            return;
        }
        let Ok(n @ 1..) = file.read(&mut buf) else { return };
        let (mut at, mut hit, mut gone) = (0, false, false);
        while at + HEAD <= n {
            let mask = u32::from_ne_bytes(buf[at + 4..at + 8].try_into().unwrap());
            let len = u32::from_ne_bytes(buf[at + 12..at + 16].try_into().unwrap()) as usize;
            let who = buf[at + HEAD..(at + HEAD + len).min(n)].split(|b| *b == 0).next().unwrap_or_default();
            hit |= name.is_none_or(|x| x.as_bytes() == who);
            // Lecsatolás vagy a mappa törlése után nincs mit figyelni.
            gone |= mask & libc::IN_IGNORED != 0;
            at += HEAD + len;
        }
        // Ha már van el nem olvasott jelzés, több nem kell.
        if hit && matches!(tx.try_send(()), Err(async_channel::TrySendError::Closed(_))) || gone {
            return;
        }
    }
}

/// Hálózati helyen egyszerre legfeljebb néhány kérdést hagy függőben: egy elnémult meghajtónál a sok várakozó kérdés a többi műveletet is feltartaná.
#[derive(Default)]
pub struct Space(std::cell::RefCell<std::collections::HashMap<String, u32>>);

impl Space {
    /// A szabad és az összes hely. `None`, ha nem tudni, vagy az előző kérdésekre sincs még válasz.
    pub async fn space(&self, f: &gio::File) -> Option<(u64, u64)> {
        // Ugyanazon a csatoláson minden mappának ugyanaz a válasza.
        let key = mount_of(f).map_or_else(|| f.uri().to_string(), |p| p.display().to_string());
        {
            let mut m = self.0.borrow_mut();
            let n = m.entry(key.clone()).or_default();
            if *n >= 3 {
                return None;
            }
            *n += 1;
        }
        let r = f.query_filesystem_info_future("filesystem::free,filesystem::size", glib::Priority::LOW).await;
        {
            let mut m = self.0.borrow_mut();
            if let Some(n) = m.get_mut(&key) {
                *n -= 1;
            }
            m.retain(|_, n| *n > 0);
        }
        let i = r.ok().filter(|i| i.has_attribute("filesystem::free"))?;
        Some((i.attribute_uint64("filesystem::free"), i.attribute_uint64("filesystem::size")))
    }
}

/// Ha ennyi idő alatt egyetlen sor sem jött, szólunk, hogy a hely nem válaszol.
pub fn after(secs: u32, f: impl FnOnce() + 'static) {
    glib::timeout_add_seconds_local_once(secs, f);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn lassu_csatolasok() {
        let m = "//nas/a /mnt/a\\040b cifs rw 0 0\n/dev/sda1 / ext4 rw 0 0\ns:/x /n nfs4 rw 0 0\nsystemd-1 /auto autofs rw 0 0\ngvfsd-fuse /run/user/1/gvfs fuse.gvfsd-fuse rw 0 0\nnas: /s fuse.sshfs rw 0 0\n";
        assert_eq!(slow_mounts(m), ["/mnt/a b", "/n", "/auto", "/s"].map(PathBuf::from));
    }

    #[test]
    fn hivatkozas_halozatra() {
        let d = std::fs::canonicalize(std::env::temp_dir()).unwrap().join(format!("carin-lassu-{}", std::process::id()));
        std::fs::create_dir_all(d.join("nas/x")).unwrap();
        std::fs::create_dir_all(d.join("itt")).unwrap();
        symlink("../nas/x", d.join("itt/kepek")).unwrap();
        symlink("kor", d.join("kor")).unwrap();
        let nas = vec![d.join("nas")];
        assert_eq!(root_in(&d.join("nas/x/y"), &nas), Some(d.join("nas")));
        assert_eq!(root_in(&d.join("itt/kepek/z"), &nas), Some(d.join("nas")));
        assert_eq!(root_in(&d.join("itt"), &nas), None);
        assert_eq!(root_in(&d.join("nas/../itt"), &nas), Some(d.join("nas")), "a határon megáll");
        assert_eq!(root_in(&d.join("nasz"), &nas), None);
        assert_eq!(root_in(&d.join("kor"), &nas), None);
        std::fs::remove_dir_all(d).unwrap();
    }

    /// A saját figyelő mappánál minden változást, fájlnál csak a sajátját jelzi, és eldobáskor a szála leáll.
    #[test]
    fn figyeles() {
        let d = std::env::temp_dir().join(format!("carin-figyel-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let ctx = glib::MainContext::new();
        ctx.with_thread_default(|| {
            let hits = [0, 1].map(|_| std::rc::Rc::new(std::cell::Cell::new(0)));
            let count = |n: usize| {
                let h = hits[n].clone();
                move || h.set(h.get() + 1)
            };
            let w = [Watch::away(&gio::File::for_path(&d), true, count(0)).unwrap(), Watch::away(&gio::File::for_path(d.join("b")), false, count(1)).unwrap()];
            let wait = |ms: u128| {
                let t = std::time::Instant::now();
                while t.elapsed().as_millis() < ms {
                    ctx.iteration(false);
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
            };
            wait(150);
            std::fs::write(d.join("a"), "a").unwrap();
            wait(150);
            assert!(hits[0].get() > 0 && hits[1].get() == 0);
            std::fs::write(d.join("uj"), "b").unwrap();
            std::fs::rename(d.join("uj"), d.join("b")).unwrap();
            wait(150);
            assert!(hits[1].get() > 0);
            drop(w);
            wait(100);
            let before = hits[0].get();
            std::fs::write(d.join("c"), "c").unwrap();
            wait(150);
            assert_eq!(hits[0].get(), before);
        })
        .unwrap();
        std::fs::remove_dir_all(&d).unwrap();
    }
}
