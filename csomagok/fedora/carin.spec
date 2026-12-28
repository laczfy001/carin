# A verziót az rpm.sh adja át a Cargo.toml alapján.
%{!?carin_version:%global carin_version 0}
%global debug_package %{nil}

Name:           carin
Version:        %{carin_version}
Release:        1%{?dist}
Summary:        Two-pane graphical file manager
License:        GPL-3.0-only
Source0:        carin-%{version}.tar.gz

BuildRequires:  cargo
BuildRequires:  rust >= 1.85
BuildRequires:  gcc
BuildRequires:  pkgconfig(gtk4) >= 4.12
BuildRequires:  pkgconfig(gtksourceview-5)
BuildRequires:  glib2-devel
BuildRequires:  desktop-file-utils
BuildRequires:  bsdtar
Requires:       adwaita-icon-theme
Requires:       hicolor-icon-theme
Requires:       shared-mime-info
Requires:       librsvg2
Requires:       bsdtar
Recommends:     rsvg-pixbuf-loader
Recommends:     gvfs
Recommends:     gvfs-smb
Recommends:     gnome-keyring
Recommends:     glibc-gconv-extra
Recommends:     polkit
Suggests:       cifs-utils
Suggests:       fuse-libs

%description
Carin is a file manager with two panes or tabs, three view sizes, previews,
network drives (SMB, CIFS, SFTP, NFS) and safe, cancellable file operations.

%prep
%autosetup -n carin-%{version}

%build
cargo build --release --locked

%check
cargo test --locked
desktop-file-validate data/hu.carin.Carin.desktop

%install
DESTDIR=%{buildroot} PREFIX=%{_prefix} ./install.sh

%files
%license LICENSE
%{_bindir}/carin
%{_datadir}/applications/hu.carin.Carin.desktop
%{_datadir}/icons/hicolor/*/apps/hu.carin.Carin.*
%{_docdir}/carin/
