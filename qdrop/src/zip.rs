// "Download all": an uncompressed (stored) zip written straight to the socket. The CRCs are known
// before sending starts (share::refresh_zip computes them), so the total length is exact, the
// phone shows real progress, and every entry has its sizes and CRC in the local header (no data
// descriptors, which some Android unzip code can't read for stored entries). Zip64 is used only
// when needed: entries of 4 GiB or more, more than 65534 entries, or offsets past 4 GiB.

use crate::share::{Src, ZipSource};

const U32_MAX: u64 = 0xFFFF_FFFF;

pub struct Plan {
    pub gen: u64,
    pub entries: Vec<ZipSource>,
    pub local_headers: Vec<Vec<u8>>,
    pub central: Vec<u8>, // central directory + end records
    pub total: u64,
}

fn dos_time(unix: i64) -> (u16, u16) {
    let secs = unix.max(315532800); // 1980-01-01, the earliest DOS date
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    // civil date from days since 1970 (H. Hinnant)
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let mut y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    if m <= 2 {
        y += 1;
    }
    let y = y.clamp(1980, 2107);
    let time = ((rem / 3600) << 11 | (rem % 3600 / 60) << 5 | (rem % 60) / 2) as u16;
    let date = (((y - 1980) << 9) | (m << 5) | d) as u16;
    (time, date)
}

fn p16(v: &mut Vec<u8>, x: u16) {
    v.extend_from_slice(&x.to_le_bytes());
}
fn p32(v: &mut Vec<u8>, x: u32) {
    v.extend_from_slice(&x.to_le_bytes());
}
fn p64(v: &mut Vec<u8>, x: u64) {
    v.extend_from_slice(&x.to_le_bytes());
}

impl Plan {
    /// `force64`: write Zip64 records even when not needed (tests).
    pub fn new(entries: Vec<ZipSource>, gen: u64, force64: bool) -> Plan {
        let mut local_headers = Vec::with_capacity(entries.len());
        let mut central = Vec::new();
        let mut off: u64 = 0;
        for e in &entries {
            let (t, d) = dos_time(e.mtime);
            let big = force64 || e.size >= U32_MAX;
            let ver: u16 = if big { 45 } else { 20 };
            let ut = (e.mtime.clamp(0, u32::MAX as i64)) as u32;
            let name = e.name.as_bytes();
            // local header
            let mut h = Vec::with_capacity(30 + name.len() + 29);
            p32(&mut h, 0x0403_4b50);
            p16(&mut h, ver);
            p16(&mut h, 0x0800); // UTF-8 names
            p16(&mut h, 0); // stored
            p16(&mut h, t);
            p16(&mut h, d);
            p32(&mut h, e.crc);
            let s32 = if big { U32_MAX as u32 } else { e.size as u32 };
            p32(&mut h, s32);
            p32(&mut h, s32);
            p16(&mut h, name.len() as u16);
            p16(&mut h, if big { 20 } else { 0 } + 9);
            h.extend_from_slice(name);
            if big {
                p16(&mut h, 0x0001);
                p16(&mut h, 16);
                p64(&mut h, e.size);
                p64(&mut h, e.size);
            }
            p16(&mut h, 0x5455); // extended timestamp: mtime in UTC
            p16(&mut h, 5);
            h.push(1);
            p32(&mut h, ut);
            // central directory entry
            let off_big = force64 || off >= U32_MAX;
            let mut z64 = Vec::new();
            if big {
                p64(&mut z64, e.size);
                p64(&mut z64, e.size);
            }
            if off_big {
                p64(&mut z64, off);
            }
            let cver: u16 = if big || off_big { 45 } else { 20 };
            p32(&mut central, 0x0201_4b50);
            p16(&mut central, 3 << 8 | 45); // made by: Unix, spec 4.5
            p16(&mut central, cver);
            p16(&mut central, 0x0800);
            p16(&mut central, 0);
            p16(&mut central, t);
            p16(&mut central, d);
            p32(&mut central, e.crc);
            p32(&mut central, s32);
            p32(&mut central, s32);
            p16(&mut central, name.len() as u16);
            p16(&mut central, (if z64.is_empty() { 0 } else { 4 + z64.len() } + 9) as u16);
            p16(&mut central, 0); // comment
            p16(&mut central, 0); // disk
            p16(&mut central, 0); // internal attributes
            p32(&mut central, 0o100644 << 16); // -rw-r--r--
            p32(&mut central, if off_big { U32_MAX as u32 } else { off as u32 });
            central.extend_from_slice(name);
            if !z64.is_empty() {
                p16(&mut central, 0x0001);
                p16(&mut central, z64.len() as u16);
                central.extend_from_slice(&z64);
            }
            p16(&mut central, 0x5455);
            p16(&mut central, 5);
            central.push(1);
            p32(&mut central, ut);
            off += h.len() as u64 + e.size;
            local_headers.push(h);
        }
        let cd_off = off;
        let cd_size = central.len() as u64;
        let n = entries.len() as u64;
        let need64 = force64 || n >= 0xFFFF || cd_off >= U32_MAX || cd_size >= U32_MAX;
        if need64 {
            let z64_off = cd_off + cd_size;
            p32(&mut central, 0x0606_4b50);
            p64(&mut central, 44);
            p16(&mut central, 3 << 8 | 45);
            p16(&mut central, 45);
            p32(&mut central, 0);
            p32(&mut central, 0);
            p64(&mut central, n);
            p64(&mut central, n);
            p64(&mut central, cd_size);
            p64(&mut central, cd_off);
            p32(&mut central, 0x0706_4b50);
            p32(&mut central, 0);
            p64(&mut central, z64_off);
            p32(&mut central, 1);
        }
        p32(&mut central, 0x0605_4b50);
        p16(&mut central, 0);
        p16(&mut central, 0);
        let n16 = if need64 { 0xFFFF } else { n as u16 };
        p16(&mut central, n16);
        p16(&mut central, n16);
        p32(&mut central, if need64 { U32_MAX as u32 } else { cd_size as u32 });
        p32(&mut central, if need64 { U32_MAX as u32 } else { cd_off as u32 });
        p16(&mut central, 0);
        let total = off + central.len() as u64;
        Plan { gen, entries, local_headers, central, total }
    }
}

/// Where the zip goes: a socket (sendfile) in the server, a Vec in tests.
pub trait Sink {
    fn bytes(&mut self, b: &[u8]) -> std::io::Result<()>;
    fn file(&mut self, f: &std::fs::File, len: u64) -> std::io::Result<()>;
}

/// Write the whole zip. Each file must still have the size and mtime it had when hashed;
/// otherwise this fails (the phone sees a broken download rather than a zip with bad data).
pub fn write(plan: &Plan, sink: &mut dyn Sink) -> std::io::Result<()> {
    for (e, h) in plan.entries.iter().zip(&plan.local_headers) {
        let f;
        let file = match &e.src {
            Src::File(file) => file.as_ref(),
            Src::InFolder(root, rel) => {
                f = crate::share::open_in_folder(root, rel)?;
                &f
            }
        };
        let st = rustix::fs::fstat(file)?;
        if st.st_size as u64 != e.size || (st.st_mtime as i64) != e.mtime {
            return Err(std::io::Error::other(format!("{} changed since it was shared", e.name)));
        }
        sink.bytes(h)?;
        sink.file(file, e.size)?;
    }
    sink.bytes(&plan.central)
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::os::unix::fs::FileExt;
    use std::sync::Arc;

    pub struct VecSink(pub Vec<u8>);
    impl Sink for VecSink {
        fn bytes(&mut self, b: &[u8]) -> std::io::Result<()> {
            self.0.extend_from_slice(b);
            Ok(())
        }
        fn file(&mut self, f: &std::fs::File, len: u64) -> std::io::Result<()> {
            let mut buf = vec![0u8; len as usize];
            f.read_exact_at(&mut buf, 0)?;
            self.0.extend_from_slice(&buf);
            Ok(())
        }
    }

    pub fn build(dir: &std::path::Path, force64: bool) -> Vec<u8> {
        let mut entries = Vec::new();
        for (name, data) in [("a.txt", &b"hello\n"[..]), ("sub/写真.bin", &[0u8, 1, 2, 255][..]), ("empty", &b""[..])] {
            let p = dir.join(name.replace('/', "_"));
            std::fs::write(&p, data).unwrap();
            let f = std::fs::File::open(&p).unwrap();
            let st = rustix::fs::fstat(&f).unwrap();
            entries.push(ZipSource {
                name: name.into(),
                size: data.len() as u64,
                mtime: st.st_mtime as i64,
                crc: crc32fast::hash(data),
                src: Src::File(Arc::new(f)),
            });
        }
        let plan = Plan::new(entries, 1, force64);
        let mut s = VecSink(Vec::new());
        write(&plan, &mut s).unwrap();
        assert_eq!(s.0.len() as u64, plan.total);
        s.0
    }

    #[test]
    fn dos_dates() {
        // 2024-02-29 13:45:30 UTC
        let (t, d) = dos_time(1709214330);
        assert_eq!(d >> 9, 2024 - 1980);
        assert_eq!((d >> 5) & 15, 2);
        assert_eq!(d & 31, 29);
        assert_eq!(t >> 11, 13);
        assert_eq!((t >> 5) & 63, 45);
        assert_eq!((t & 31) * 2, 30);
    }

    #[test]
    fn zip_is_valid() {
        // Checked with the system's unzip, when it is installed.
        for force64 in [false, true] {
            let dir = std::env::temp_dir().join(format!("qdrop-zip-test-{}-{force64}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let z = build(&dir, force64);
            let zp = dir.join("t.zip");
            std::fs::write(&zp, &z).unwrap();
            if let Ok(out) = std::process::Command::new("unzip").arg("-t").arg(&zp).output() {
                let s = String::from_utf8_lossy(&out.stdout);
                assert!(out.status.success(), "unzip -t failed: {s}");
                assert!(s.contains("No errors"), "{s}");
            }
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }
}
