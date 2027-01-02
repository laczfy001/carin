mod archive;
mod dialogs;
mod dnd;
mod editor;
mod i18n;
mod openwith;
mod ops;
mod pane;
mod props;
mod sidebar;
mod slow;
mod start;
mod tabs;
mod theme;
mod thumbs;
mod ui;
mod util;

use gtk::{gio, glib, prelude::*};

fn main() -> glib::ExitCode {
    gio::resources_register_include!("ikonok.gresource").expect("a beépített ikonok épek");
    util::adopt_old_config();
    glib::set_application_name("Carin");
    let app = gtk::Application::builder()
        .application_id("hu.carin.Carin")
        .flags(gio::ApplicationFlags::HANDLES_OPEN | gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.connect_activate(|a| ui::Ui::start(a, &[]));
    app.connect_open(|a, files, _| ui::Ui::start(a, files));
    app.run()
}
