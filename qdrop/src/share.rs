// What the computer offers to the phone: files, folders and text. Files are opened when they are
// shared and served from that open handle, so renaming or swapping the path afterwards (or a
// symlink planted later) can't change what is sent. Folders are listed once when shared; their
// files are reopened one path component at a time with O_NOFOLLOW, so nothing outside the folder
// can be reached.

use rustix::fs::{AtFlags, Mode, OFlags};
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

pub const MAX_ITEMS: usize = 1000;
pub const MAX_FOLDER_FILES: usize = 20000;
const MAX_DEPTH: usize = 32;

pub struct FolderFile {
    pub rel: Vec<OsString>, // path components under the folder
    pub zip_name: String,   // "<folder>/<a>/<b>", UTF-8
    pub size: u64,
    pub mtime: i64,
}

pub enum Kind {
    File { file: Arc<File>, size: u64, mtime: i64 },
    Folder { root: Arc<OwnedFd>, files: Vec<FolderFile>, total: u64, skipped: usize },
    Text { text: String },
}

pub struct Item {
    pub id: u32,
    pub name: String, // display / download name (UTF-8)
    pub kind: Kind,
    pub temp: Option<PathBuf>, // clipboard image written by qdrop, removed with the item
    pub downloads: AtomicU32,
}

impl Item {
    pub fn size(&self) -> u64 {
        match &self.kind {
            Kind::File { size, .. } => *size,
            Kind::Folder { total, .. } => *total,
            Kind::Text { text } => text.len() as u64,
        }
    }
    pub fn is_text(&self) -> bool {
        matches!(self.kind, Kind::Text { .. })
    }
}

impl Drop for Item {
    fn drop(&mut self) {
        if let Some(p) = &self.temp {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// One file inside the "download all" zip.
pub struct ZipSource {
    pub name: String,
    pub size: u64,
    pub mtime: i64,
    pub crc: u32,
    pub src: Src,
}

pub enum Src {
    File(Arc<File>),
    InFolder(Arc<OwnedFd>, Vec<OsString>),
}

pub enum ZipState {
    NotNeeded,
    Preparing { done: Arc<AtomicU64>, total: u64 },
    Ready(Arc<crate::zip::Plan>),
    Failed(String),
}

pub struct ShareList {
    pub gen: u64,
    pub items: Vec<Arc<Item>>,
    pub zip: ZipState,
    next_id: u32,
}

pub type Shares = Arc<RwLock<ShareList>>;

pub fn new_shares() -> Shares {
    Arc::new(RwLock::new(ShareList { gen: 1, items: Vec::new(), zip: ZipState::NotNeeded, next_id: 1 }))
}

impl ShareList {
    pub fn find(&self, id: u32) -> Option<Arc<Item>> {
        self.items.iter().find(|i| i.id == id).cloned()
    }
    pub fn file_count(&self) -> usize {
        self.items
            .iter()
            .map(|i| match &i.kind {
                Kind::File { .. } => 1,
                Kind::Folder { files, .. } => files.len(),
                Kind::Text { .. } => 0,
            })
            .sum()
    }
    pub fn zip_wanted(&self) -> bool {
        self.file_count() >= 2 || self.items.iter().any(|i| matches!(i.kind, Kind::Folder { .. }))
    }
    pub fn zip_name(&self) -> String {
        let folders: Vec<_> = self.items.iter().filter(|i| !i.is_text()).collect();
        match folders.as_slice() {
            [one] if matches!(one.kind, Kind::Folder { .. }) => format!("{}.zip", one.name),
            _ => format!("qdrop-{}-files.zip", self.file_count()),
        }
    }
}

fn mtime_of(st: &rustix::fs::Stat) -> i64 {
    st.st_mtime as i64
}

fn os_lossy(s: &OsStr) -> String {
    String::from_utf8_lossy(s.as_bytes()).into_owned()
}

/// Make a shareable item from a path the user dropped/pasted/passed. Symlinks given directly are
/// followed (the user picked them); inside a folder they're skipped.
pub fn open_path(path: &Path) -> Result<(String, Kind), String> {
    let name = path.file_name().map(os_lossy).unwrap_or_else(|| "file".into());
    let fd = rustix::fs::open(path, OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK, Mode::empty())
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let st = rustix::fs::fstat(&fd).map_err(|e| e.to_string())?;
    let ft = rustix::fs::FileType::from_raw_mode(st.st_mode);
    match ft {
        rustix::fs::FileType::RegularFile => {
            // NONBLOCK was only for the open (a FIFO would block there); clear it for reads.
            let _ = rustix::fs::fcntl_setfl(&fd, OFlags::empty());
            Ok((name, Kind::File { file: Arc::new(File::from(fd)), size: st.st_size as u64, mtime: mtime_of(&st) }))
        }
        rustix::fs::FileType::Directory => {
            let dir = rustix::fs::openat(&fd, ".", OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty())
                .map_err(|e| e.to_string())?;
            let mut files = Vec::new();
            let mut skipped = 0;
            let mut total = 0u64;
            let zip_root = crate::util::sanitize_filename(&name);
            walk(&dir, &mut Vec::new(), &zip_root, 0, &mut files, &mut total, &mut skipped)?;
            Ok((name, Kind::Folder { root: Arc::new(dir), files, total, skipped }))
        }
        _ => Err(format!("{}: not a file or folder", path.display())),
    }
}

fn walk(
    dir: &OwnedFd,
    rel: &mut Vec<OsString>,
    zip_root: &str,
    depth: usize,
    out: &mut Vec<FolderFile>,
    total: &mut u64,
    skipped: &mut usize,
) -> Result<(), String> {
    if depth > MAX_DEPTH {
        *skipped += 1;
        return Ok(());
    }
    let d = rustix::fs::Dir::read_from(dir).map_err(|e| e.to_string())?;
    let mut names: Vec<OsString> = Vec::new();
    for ent in d {
        let Ok(ent) = ent else { break };
        let n = ent.file_name().to_bytes();
        if n == b"." || n == b".." {
            continue;
        }
        names.push(OsStr::from_bytes(n).to_os_string());
    }
    names.sort();
    for n in names {
        if out.len() >= MAX_FOLDER_FILES {
            return Err(format!("more than {MAX_FOLDER_FILES} files in the folder"));
        }
        let Ok(st) = rustix::fs::statat(dir, n.as_os_str(), AtFlags::SYMLINK_NOFOLLOW) else {
            *skipped += 1;
            continue;
        };
        match rustix::fs::FileType::from_raw_mode(st.st_mode) {
            rustix::fs::FileType::RegularFile => {
                rel.push(n);
                let mut zip_name = String::from(zip_root);
                for c in rel.iter() {
                    zip_name.push('/');
                    zip_name.push_str(&zip_component(c));
                }
                *total += st.st_size as u64;
                out.push(FolderFile { rel: rel.clone(), zip_name, size: st.st_size as u64, mtime: mtime_of(&st) });
                rel.pop();
            }
            rustix::fs::FileType::Directory => {
                let Ok(sub) = rustix::fs::openat(
                    dir,
                    n.as_os_str(),
                    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                    Mode::empty(),
                ) else {
                    *skipped += 1;
                    continue;
                };
                rel.push(n);
                walk(&sub, rel, zip_root, depth + 1, out, total, skipped)?;
                rel.pop();
            }
            _ => *skipped += 1, // symlinks, devices, sockets, FIFOs
        }
    }
    Ok(())
}

/// One path component inside the zip: never a separator or "..".
fn zip_component(c: &OsStr) -> String {
    let s = os_lossy(c).replace(['/', '\\'], "_");
    let s: String = s.chars().filter(|&ch| (ch as u32) >= 0x20 && ch != '\u{7f}').collect();
    if s.is_empty() || s == "." || s == ".." {
        "_".into()
    } else {
        s
    }
}

/// Open a file inside a shared folder: each directory component with O_NOFOLLOW|O_DIRECTORY and
/// the file itself with O_NOFOLLOW, so a symlink swapped in after sharing leads nowhere.
pub fn open_in_folder(root: &OwnedFd, rel: &[OsString]) -> std::io::Result<File> {
    let (last, dirs) = rel.split_last().ok_or(std::io::ErrorKind::NotFound)?;
    let mut cur: Option<OwnedFd> = None;
    for d in dirs {
        let base = match &cur {
            Some(f) => f.as_fd(),
            None => root.as_fd(),
        };
        let next = rustix::fs::openat(
            base,
            d.as_os_str(),
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        cur = Some(next);
    }
    let base = match &cur {
        Some(f) => f.as_fd(),
        None => root.as_fd(),
    };
    let fd = rustix::fs::openat(
        base,
        last.as_os_str(),
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
    )?;
    let st = rustix::fs::fstat(&fd)?;
    if rustix::fs::FileType::from_raw_mode(st.st_mode) != rustix::fs::FileType::RegularFile {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    rustix::fs::fcntl_setfl(&fd, OFlags::empty())?;
    Ok(File::from(fd))
}

/// Add items; returns how many were added and an error message for the first failure.
pub fn add(shares: &Shares, new: Vec<(String, Kind, Option<PathBuf>)>) -> usize {
    let mut l = shares.write().unwrap();
    let mut n = 0;
    for (name, kind, temp) in new {
        if l.items.len() >= MAX_ITEMS {
            break;
        }
        let id = l.next_id;
        l.next_id += 1;
        l.items.push(Arc::new(Item { id, name, kind, temp, downloads: AtomicU32::new(0) }));
        n += 1;
    }
    if n > 0 {
        l.gen += 1;
    }
    n
}

pub fn remove(shares: &Shares, id: u32) {
    let mut l = shares.write().unwrap();
    let before = l.items.len();
    l.items.retain(|i| i.id != id);
    if l.items.len() != before {
        l.gen += 1;
    }
}

pub fn clear(shares: &Shares) {
    let mut l = shares.write().unwrap();
    if !l.items.is_empty() {
        l.items.clear();
        l.gen += 1;
    }
}

/// After the list changed: start computing the zip's CRCs in the background (the zip is stored,
/// not compressed, so this reads at disk speed), or drop the old zip. `wake` is called when done.
pub fn refresh_zip(shares: &Shares, wake: impl Fn() + Send + 'static) {
    let (gen, sources, total) = {
        let mut l = shares.write().unwrap();
        if !l.zip_wanted() {
            l.zip = ZipState::NotNeeded;
            return;
        }
        let mut sources = Vec::new();
        let mut used = std::collections::HashSet::new();
        for it in &l.items {
            match &it.kind {
                Kind::File { file, size, mtime } => {
                    let mut name = crate::util::sanitize_filename(&it.name);
                    let mut k = 2;
                    while !used.insert(name.clone()) {
                        name = crate::util::numbered_name(&crate::util::sanitize_filename(&it.name), k);
                        k += 1;
                    }
                    sources.push(ZipSource { name, size: *size, mtime: *mtime, crc: 0, src: Src::File(file.clone()) });
                }
                Kind::Folder { root, files, .. } => {
                    for f in files {
                        let mut name = f.zip_name.clone();
                        let mut k = 2;
                        while !used.insert(name.clone()) {
                            name = format!("{} ({k})", f.zip_name);
                            k += 1;
                        }
                        sources.push(ZipSource {
                            name,
                            size: f.size,
                            mtime: f.mtime,
                            crc: 0,
                            src: Src::InFolder(root.clone(), f.rel.clone()),
                        });
                    }
                }
                Kind::Text { .. } => {}
            }
        }
        let total = sources.iter().map(|s| s.size).sum();
        let done = Arc::new(AtomicU64::new(0));
        l.zip = ZipState::Preparing { done: done.clone(), total };
        (l.gen, (sources, done), total)
    };
    let shares = shares.clone();
    std::thread::spawn(move || {
        let (mut sources, done) = sources;
        let result = hash_all(&shares, gen, &mut sources, &done);
        let mut l = shares.write().unwrap();
        if l.gen != gen {
            return; // list changed meanwhile; a newer thread owns l.zip
        }
        l.zip = match result {
            Ok(()) => ZipState::Ready(Arc::new(crate::zip::Plan::new(sources, gen, false))),
            Err(e) => ZipState::Failed(e),
        };
        drop(l);
        let _ = total;
        wake();
    });
}

fn hash_all(shares: &Shares, gen: u64, sources: &mut [ZipSource], done: &AtomicU64) -> Result<(), String> {
    use std::os::unix::fs::FileExt;
    let mut buf = vec![0u8; 1 << 20];
    for s in sources.iter_mut() {
        if shares.read().unwrap().gen != gen {
            return Err("changed".into());
        }
        let f = match &s.src {
            Src::File(f) => f.clone(),
            Src::InFolder(root, rel) => {
                Arc::new(open_in_folder(root, rel).map_err(|e| format!("{}: {e}", s.name))?)
            }
        };
        let mut h = crc32fast::Hasher::new();
        let mut off = 0u64;
        while off < s.size {
            let want = ((s.size - off) as usize).min(buf.len());
            let n = f.read_at(&mut buf[..want], off).map_err(|e| format!("{}: {e}", s.name))?;
            if n == 0 {
                return Err(format!("{} got shorter", s.name));
            }
            h.update(&buf[..n]);
            off += n as u64;
            done.fetch_add(n as u64, Ordering::Relaxed);
        }
        // Folder files are closed again here and reopened when sent (a big folder would otherwise
        // run into the open-files limit). The sender checks size and mtime still match.
        s.crc = h.finalize();
    }
    Ok(())
}
