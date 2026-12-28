# Carin

Kétpaneles grafikus fájlkezelő Linuxra, Rust és GTK4 alapon.

![Carin](docs/kepernyokep.png)

*Carin is a two-pane graphical file manager for Linux (Rust, GTK4) with tabs, previews and SMB/CIFS/SFTP/NFS drives.
The interface is available in English, German, Spanish, French and Hungarian.*

## Telepítés

A kész csomagok a tárhely **Releases** oldalán vannak.

| Rendszer | Parancs |
|---|---|
| Debian 13 | `sudo apt install ./carin_*.deb` |
| Fedora | `sudo dnf install ./carin-*.rpm` |
| Arch Linux | `sudo pacman -U carin-*.pkg.tar.zst` |
| NixOS, kipróbálás | `nix run github:laczfy001/carin` |

NixOS-re tartósan, a rendszer flake-jében:

    inputs.carin.url = "github:laczfy001/carin";
    # a modules listába:
    carin.nixosModules.default
    { programs.carin.enable = true; }

Arch alatt az SMB-hez a `gvfs-smb` csomag is kell.

## Fordítás forrásból

Rust 1.85, GTK 4.12, GtkSourceView 5 és `glib-compile-resources` kell hozzá (Debianon: `cargo libgtk-4-dev libgtksourceview-5-dev`).

    cargo test
    cargo build --release
    sudo ./install.sh

Csomag helyben: `csomagok/debian/deb.sh`, `csomagok/fedora/rpm.sh`, illetve `makepkg -si` a `csomagok/arch` mappában.

## Új kiadás

A GitHub minden feltöltésnél lefordítja és teszteli a programot mind a négy rendszeren. Kiadáshoz:

1. írd át a verziót a `Cargo.toml` fájlban, és futtass egy `cargo build` parancsot, hogy a `Cargo.lock` is frissüljön
2. `git commit -am "Carin 0.5.0" && git tag v0.5.0 && git push origin main v0.5.0`

## dwm és i3

A mentett hálózati jelszavakhoz futnia kell a kulcstartónak, a gvfs-hez pedig D-Bus munkamenetnek.
Ha a Thunar kérdés nélkül eléri a meghajtóidat, akkor nincs teendőd.

- **i3**, a `~/.config/i3/config` fájlba:

      exec --no-startup-id dbus-update-activation-environment --systemd DISPLAY XAUTHORITY
      exec --no-startup-id gnome-keyring-daemon --start --components=secrets

- **dwm**, a `~/.xinitrc` fájlba, az `exec dwm` sor elé:

      dbus-update-activation-environment --systemd DISPLAY XAUTHORITY
      gnome-keyring-daemon --start --components=secrets

A felugró ablakok mindkettőben maguktól lebegnek.

## Tömörített fájlok

A jobb gombos menüből: **Kitömörítés ide**, **Kitömörítés máshová…** és **Betömörítés…**

- kitömöríthető: zip, 7z, rar, tar (gz, bz2, xz, zst…), iso, cab, gz és hasonlók; a jelszavas zip is
- készíthető: zip, tar.gz, tar.xz, tar.zst, 7z

Meglévő fájlt egyik sem ír felül. A munkát a `bsdtar` program végzi (Debian: `libarchive-tools`, Fedora: `bsdtar`, Arch: `libarchive`).

## Hálózat

A címsorba (Ctrl+L, vagy kattintás az útvonal üres részére) és a felső mezőbe is írható cím:

    smb://192.168.1.10/megosztás
    cifs://192.168.1.10/megosztás
    //192.168.1.10/megosztás
    \\192.168.1.10\megosztás
    smb://192.168.1.10

Az utolsó a kiszolgáló megosztásait listázza. Felhasználónév is megadható: `smb://nev@192.168.1.10/megosztás`.

Az `/etc/fstab` CIFS- és NFS-sorai is megjelennek az oldalsávban, és onnan csatolhatók. Rendszergazdai jelszó
nélkül akkor megy, ha a sorban szerepel a `users` beállítás, például:

    //192.168.1.10/kozos /mnt/kozos cifs credentials=/etc/samba/kozos.cred,uid=1000,noauto,users 0 0

Ehhez a `cifs-utils` csomag kell. Régi, csak SMB1-et ismerő kiszolgálóhoz az `/etc/samba/smb.conf`
`[global]` részébe a `client min protocol = NT1` sor kell. Az SMB1 nem biztonságos, csak megbízható hálózaton használd.

## Nyelv

Magyar, angol, német, spanyol és francia. A rendszer nyelvét követi, minden más nyelvnél angolul jelenik meg.
Kipróbálás más nyelven: `LANGUAGE=de carin`. A szövegek a `src/i18n.txt` fájlban vannak, soronként öt nyelven;
a `cargo test` jelzi, ha valamelyik hiányzik.

## Téma

A Carin a rendszer GTK-témáját, ikonjait és betűtípusát használja. Xfce alatt a témaváltás azonnal érvényesül.
dwm és i3 alatt a `~/.config/gtk-4.0/settings.ini`, ennek hiányában a `~/.config/gtk-3.0/settings.ini` számít
(ezt írja például az lxappearance). Ha egy témának csak GTK3-as változata van, a Carin a színeit veszi át.

## Beállítások

- `~/.config/carin/beallitasok.ini`: nézetek, panelek, lapok
- `~/.config/carin/halozat`: hálózati meghajtók, soronként `cím név`. Jelszó sosem kerül bele.

## A forrás felépítése

| Fájl | Feladat |
|---|---|
| `src/ops.rs` | másolás, áthelyezés, törlés háttérszálon, tesztekkel |
| `src/archive.rs` | ki- és betömörítés, tesztekkel |
| `src/openwith.rs` | Megnyitás ezzel |
| `src/pane.rs` | egy fájlpanel és a három nézet |
| `src/tabs.rs` | lapok egypaneles módban |
| `src/sidebar.rs` | oldalsáv, hálózat, Thunar-átvétel |
| `src/ui.rs` | főablak, billentyűk, előnézet, folyamatjelző |
| `src/dialogs.rs` | felugró ablakok |
| `src/thumbs.rs` | bélyegképek |
| `src/i18n.rs`, `src/i18n.txt` | nyelvválasztás és fordítások |
| `src/theme.rs` | a rendszer témájának követése |
| `src/style.css` | elrendezés |
| `src/skin.css` | vezérlők a csak GTK3-as témákhoz |

## Licenc

A Carin szabad szoftver, a [GNU General Public License 3-as változata](LICENSE) (GPL-3.0-only) szerint használható,
módosítható és terjeszthető. Garancia nincs hozzá.
