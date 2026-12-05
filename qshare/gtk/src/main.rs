//! qshare-gtk: the qshare window. Plain GTK 4 (no libadwaita), so it takes the desktop's
//! own theme on XFCE, Hyprland/Omarchy, GNOME or KDE, light or dark, on Wayland and X11.
//! All the logic is qshare-core; root steps go to `qshare-helper` through pkexec, service
//! actions to systemd through polkit.
#![forbid(unsafe_code)]

mod root;
mod ui;

use gtk::{glib, prelude::*};
use std::path::PathBuf;

pub const APP_ID: &str = "org.qshare.Qshare";

fn main() -> glib::ExitCode {
    // Our own options; GTK gets only the program name.
    let args: Vec<String> = std::env::args().collect();
    let mut conf = PathBuf::from("/etc/samba/smb.conf");
    let mut fstab = PathBuf::from("/etc/fstab");
    let mut it = args.iter().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--conf" => conf = it.next().map(PathBuf::from).unwrap_or(conf),
            "--fstab" => fstab = it.next().map(PathBuf::from).unwrap_or(fstab),
            "--version" => {
                println!("qshare-gtk {}", env!("CARGO_PKG_VERSION"));
                return glib::ExitCode::SUCCESS;
            }
            "-h" | "--help" => {
                println!("qshare-gtk [--conf FILE] [--fstab FILE]\n  File sharing (Samba) and network drives, in a window. The terminal version is qshare.");
                return glib::ExitCode::SUCCESS;
            }
            _ => {}
        }
    }
    let abs = |p: PathBuf| std::path::absolute(&p).unwrap_or(p);
    let (conf, fstab) = (abs(conf), abs(fstab));
    // One window per user: launching again brings the open one to the front (GTK sends the
    // second launch's "activate" to the first over D-Bus, then the second one exits).
    let app = gtk::Application::builder().application_id(APP_ID).build();
    app.connect_activate(move |app| match app.active_window().or_else(|| app.windows().into_iter().next()) {
        Some(w) => {
            w.set_visible(true);
            w.present();
        }
        None => ui::build(app, conf.clone(), fstab.clone()),
    });
    app.run_with_args(&args[..1])
}
