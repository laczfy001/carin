use std::{env, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=data");
    let out = env::var("OUT_DIR").unwrap();
    let ok = Command::new("glib-compile-resources")
        .args(["--sourcedir=data/icons", "--sourcedir=data", "data/ikonok.gresource.xml"])
        .arg(format!("--target={out}/ikonok.gresource"))
        .status();
    assert!(ok.is_ok_and(|s| s.success()), "A glib-compile-resources nem futott le. Telepítsd a libgtk-4-dev csomagot.");
}
