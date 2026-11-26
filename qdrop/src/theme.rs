// omarchy_theme: watch the folder holding the current Omarchy theme (same approach as qnote).
// `omarchy theme set` replaces its "theme" folder and rewrites "theme.name". On a fresh install
// that folder may not exist yet; then the closest existing parent is watched for the next folder
// down, and the watch moves down as each one appears.

use rustix::fs::inotify::{self, CreateFlags, WatchFlags};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};

pub struct Watch {
    fd: OwnedFd,
    wd: i32,
    wait: String, // name awaited in the watched parent ("" = watching the theme folder)
    pub reload_at: u64,
}

impl Watch {
    pub fn new(enabled: bool) -> Option<Watch> {
        if !enabled {
            return None;
        }
        let fd = inotify::init(CreateFlags::NONBLOCK | CreateFlags::CLOEXEC).ok()?;
        let mut w = Watch { fd, wd: -1, wait: String::new(), reload_at: 0 };
        w.rewatch();
        Some(w)
    }

    fn rewatch(&mut self) {
        if self.wd >= 0 {
            let _ = inotify::remove_watch(&self.fd, self.wd);
        }
        self.wd = -1;
        self.wait.clear();
        let mut dir = crate::config::omarchy_current_dir();
        loop {
            let flags = WatchFlags::MOVED_TO | WatchFlags::CREATE | WatchFlags::CLOSE_WRITE | WatchFlags::ONLYDIR;
            if let Ok(wd) = inotify::add_watch(&self.fd, &dir, flags) {
                self.wd = wd;
                return;
            }
            let Some(name) = dir.file_name().map(|n| n.to_string_lossy().into_owned()) else { return };
            self.wait = name;
            if !dir.pop() || dir.as_os_str().is_empty() {
                return;
            }
        }
    }

    pub fn fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }

    pub fn read(&mut self) {
        let mut buf = [MaybeUninit::<u8>::uninit(); 4096];
        let mut rewatch = false;
        let mut reload = false;
        {
            let mut r = inotify::Reader::new(&self.fd, &mut buf);
            while let Ok(ev) = r.next() {
                if ev.wd() != self.wd {
                    continue;
                }
                let name = ev.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                if !self.wait.is_empty() {
                    rewatch |= name == self.wait;
                } else if name == "theme" || name == "theme.name" {
                    reload = true;
                }
            }
        }
        if rewatch {
            self.rewatch();
            reload = true; // the theme may have landed before the new watch was set
        }
        if reload {
            self.reload_at = crate::util::now_ms() + 200; // let it settle
        }
    }
}
