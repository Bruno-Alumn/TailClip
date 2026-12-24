//! Several files, or a folder, as one clip: a ZIP file that every device can open, packed so
//! simply that each app reads and writes it without help (docs/design/protocol.md, "Several
//! files and folders"). The same files always give the same bytes, so a bundle has a SHA-256
//! like any other file.

use crate::{safe_file_name, sha256_file};
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// The most a bundle holds, in bytes of its files together, as for a single file.
pub const MAX_BYTES: u64 = 150_000_000;
/// The most files and folders in it.
pub const MAX_ENTRIES: usize = 2_000;
/// Files that systems leave in folders for themselves.
const CLUTTER: [&str; 3] = [".DS_Store", "Thumbs.db", "desktop.ini"];

pub struct Packed {
    pub path: PathBuf,
    pub sha256: String,
    pub size: u64,
    /// "Photos.zip", or "a.pdf and 2 more.zip".
    pub name: String,
    /// How many files and folders were copied, not counting what is in the folders.
    pub items: u32,
}

/// One file or folder of a bundle.
#[derive(Debug, Clone, PartialEq)]
struct Entry {
    /// From the top of the bundle, with "/" between folders.
    name: String,
    folder: bool,
    size: u64,
}

/// Packs files and folders into `dir`, under the SHA-256 of the result. None if there is
/// nothing to pack or too much of it.
pub fn pack(paths: &[PathBuf], dir: &Path) -> io::Result<Option<Packed>> {
    let Some((names, entries)) = collect(paths) else { return Ok(None) };
    fs::create_dir_all(dir)?;
    let part = dir.join(format!("{}.part", uuid::Uuid::new_v4().simple()));
    let made = write_zip(&part, &entries).and_then(|()| sha256_file(&part)).and_then(|(sha256, size)| {
        let path = dir.join(&sha256);
        fs::rename(&part, &path)?;
        Ok(Packed { path, sha256, size, name: format!("{}.zip", title(&names)), items: names.len() as u32 })
    });
    if made.is_err() {
        let _ = fs::remove_file(&part);
    }
    made.map(Some)
}

fn title(names: &[String]) -> String {
    match names {
        [one] => one.clone(),
        [first, more @ ..] => format!("{first} and {} more", more.len()),
        [] => String::new(),
    }
}

/// A file or folder of a bundle, and where it is on this computer.
type Source = (Entry, PathBuf);
/// One in a bundle, where its bytes start there, and their checksum.
type Stored = (Entry, u64, u32);

/// The names at the top, and everything to pack with where it is on this computer. None if
/// there is nothing, or too much.
fn collect(paths: &[PathBuf]) -> Option<(Vec<String>, Vec<Source>)> {
    let (mut names, mut entries, mut bytes) = (Vec::new(), Vec::new(), 0);
    let mut taken = HashSet::new();
    for path in paths {
        let (Some(name), Ok(meta)) = (path.file_name(), path.metadata()) else { continue };
        let name = name.to_string_lossy();
        // Two files of one name, from different folders.
        let name = (1..).map(|n| numbered(&name, n, meta.is_dir())).find(|n| taken.insert(n.to_lowercase()))?;
        if add(&mut entries, &mut bytes, name.clone(), path, &meta)? {
            names.push(name);
        }
    }
    (!names.is_empty()).then_some((names, entries))
}

/// Adds a file or a folder with what is in it. Whether it was added; None if it gets too much.
fn add(entries: &mut Vec<Source>, bytes: &mut u64, name: String, path: &Path, meta: &fs::Metadata) -> Option<bool> {
    let folder = meta.is_dir();
    if !folder && !meta.is_file() {
        return Some(false);
    }
    let size = if folder { 0 } else { meta.len() };
    *bytes += size;
    if *bytes > MAX_BYTES || entries.len() >= MAX_ENTRIES || name.len() > 4_000 {
        return None;
    }
    entries.push((Entry { name: name.clone(), folder, size }, path.to_path_buf()));
    if folder {
        // In a fixed order, whatever the file system's is.
        let mut inside = BTreeMap::new();
        for e in fs::read_dir(path).into_iter().flatten().flatten() {
            let own = e.file_name().to_string_lossy().into_owned();
            // Not what a link points to: it may lead back here, or anywhere.
            if let Some(m) = e.metadata().ok().filter(|_| !CLUTTER.contains(&own.as_str())) {
                inside.insert(own, (e.path(), m));
            }
        }
        for (own, (path, meta)) in inside {
            add(entries, bytes, format!("{name}/{own}"), &path, &meta)?;
        }
    }
    Some(true)
}

/// "a.pdf", then "a (2).pdf", "a (3).pdf".
fn numbered(name: &str, n: u32, folder: bool) -> String {
    let dot = name.rfind('.').filter(|i| *i > 0 && !folder).unwrap_or(name.len());
    if n == 1 { name.into() } else { format!("{} ({n}){}", &name[..dot], &name[dot..]) }
}

fn write_zip(to: &Path, entries: &[Source]) -> io::Result<()> {
    let mut out = BufWriter::new(File::create_new(to)?);
    let (mut at, mut list) = (0u64, Vec::new());
    for (e, path) in entries {
        let name = if e.folder { format!("{}/", e.name) } else { e.name.clone() };
        let head = |crc: u32, size: u32| {
            let mut h = Vec::new();
            // Version 2.0, names in UTF-8, not compressed, and a date that is always the same.
            for v in [20u16, 0x0800, 0, 0, 0x0021] {
                h.extend(v.to_le_bytes());
            }
            for v in [crc, size, size] {
                h.extend(v.to_le_bytes());
            }
            h.extend((name.len() as u16).to_le_bytes());
            h.extend(0u16.to_le_bytes());
            h
        };
        out.write_all(b"PK\x03\x04")?;
        out.write_all(&head(0, 0))?;
        out.write_all(name.as_bytes())?;
        let (mut crc, mut size) = (Crc::new(), 0u64);
        if !e.folder {
            let mut from = File::open(path)?;
            let mut buf = vec![0u8; 1 << 16];
            loop {
                let n = from.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                size += n as u64;
                if size > MAX_BYTES {
                    return Err(io::Error::other("a file grew while it was packed"));
                }
                crc.add(&buf[..n]);
                out.write_all(&buf[..n])?;
            }
            out.seek(SeekFrom::Start(at + 4))?;
            out.write_all(&head(crc.value(), size as u32))?;
            out.seek(SeekFrom::End(0))?;
        }
        list.extend(b"PK\x01\x02");
        list.extend(0x0314u16.to_le_bytes()); // Made on a Unix system, for the modes below.
        list.extend(head(crc.value(), size as u32));
        list.extend([0u8; 6]);
        let mode: u32 = if e.folder { 0o40755 << 16 | 0x10 } else { 0o100644 << 16 };
        list.extend(mode.to_le_bytes());
        list.extend((at as u32).to_le_bytes());
        list.extend(name.as_bytes());
        at += 30 + name.len() as u64 + size;
    }
    out.write_all(&list)?;
    out.write_all(b"PK\x05\x06\0\0\0\0")?;
    for _ in 0..2 {
        out.write_all(&(entries.len() as u16).to_le_bytes())?;
    }
    out.write_all(&(list.len() as u32).to_le_bytes())?;
    out.write_all(&(at as u32).to_le_bytes())?;
    out.write_all(&[0, 0])?;
    out.flush()
}

/// A bundle's files and folders, with where each one's bytes start and their checksum. None
/// if it isn't packed as described: it came from another device.
fn read_zip(zip: &mut (impl Read + Seek)) -> Option<Vec<Stored>> {
    let long = zip.seek(SeekFrom::End(0)).ok()?;
    let mut end = [0u8; 22];
    zip.seek(SeekFrom::Start(long.checked_sub(22)?)).ok()?;
    zip.read_exact(&mut end).ok()?;
    let u16_at = |b: &[u8], i: usize| u16::from_le_bytes([b[i], b[i + 1]]);
    let u32_at = |b: &[u8], i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
    let (count, length, start) = (u16_at(&end, 10) as usize, u32_at(&end, 12) as u64, u32_at(&end, 16) as u64);
    if &end[..4] != b"PK\x05\x06" || start + length + 22 != long || count == 0 || count > MAX_ENTRIES || length > 10_000_000 {
        return None;
    }
    let mut list = vec![0u8; length as usize];
    zip.seek(SeekFrom::Start(start)).ok()?;
    zip.read_exact(&mut list).ok()?;
    let (mut entries, mut names, mut rest, mut at) = (Vec::new(), HashSet::new(), &list[..], 0u64);
    for _ in 0..count {
        let h = rest.get(..46).filter(|h| &h[..4] == b"PK\x01\x02")?;
        let (size, long) = (u32_at(h, 20), u16_at(h, 28) as usize);
        // Not compressed, nothing extra, and one after the other: so what comes out is never
        // more than what came in.
        if u16_at(h, 10) != 0 || u32_at(h, 24) != size || u16_at(h, 30) != 0 || u16_at(h, 32) != 0 || u32_at(h, 42) as u64 != at {
            return None;
        }
        let name = std::str::from_utf8(rest.get(46..46 + long)?).ok()?;
        rest = &rest[46 + long..];
        let folder = name.ends_with('/');
        let clean = name.strip_suffix('/').unwrap_or(name).split('/').map(|part| (!part.is_empty()).then(|| safe_file_name(part))).collect::<Option<Vec<_>>>()?.join("/");
        if (folder && size != 0) || !names.insert(clean.to_lowercase()) {
            return None;
        }
        entries.push((Entry { name: clean, folder, size: size as u64 }, at + 30 + long as u64, u32_at(h, 16)));
        at += 30 + long as u64 + size as u64;
    }
    // Every folder is listed before what is in it.
    let mut folders = HashSet::new();
    for (e, ..) in &entries {
        if e.name.rsplit_once('/').is_some_and(|(parent, _)| !folders.contains(parent)) {
            return None;
        }
        if e.folder {
            folders.insert(e.name.as_str());
        }
    }
    (at == start && rest.is_empty()).then_some(entries)
}

/// Puts what a bundle holds into `dir`, next to what is there: nothing is overwritten, and
/// what an earlier unpacking left and is still the same is used again. Returns the files and
/// folders at its top. Without `save` only finds them. None if the bundle is damaged or
/// something can't be saved; then nothing is left behind.
pub fn unpack(zip: &Path, dir: &Path, save: bool) -> Option<Vec<PathBuf>> {
    let mut zip = BufReader::new(File::open(zip).ok()?);
    let entries = read_zip(&mut zip)?;
    let mut tops: Vec<Vec<Stored>> = Vec::new();
    for e in entries {
        match tops.last_mut() {
            Some(top) if e.0.name.starts_with(&format!("{}/", top[0].0.name)) => top.push(e),
            _ if e.0.name.contains('/') => return None,
            _ => tops.push(vec![e]),
        }
    }
    // Everything is unpacked aside first, so a full disk leaves no half of it.
    let aside = dir.join(format!(".{}.part", uuid::Uuid::new_v4().simple()));
    let done = place(&mut zip, &tops, dir, &aside, save);
    let _ = fs::remove_dir_all(&aside);
    done
}

fn place(zip: &mut (impl Read + Seek), tops: &[Vec<Stored>], dir: &Path, aside: &Path, save: bool) -> Option<Vec<PathBuf>> {
    let (mut found, mut moves) = (Vec::new(), Vec::new());
    for (i, top) in tops.iter().enumerate() {
        let (name, folder) = (&top[0].0.name, top[0].0.folder);
        let to = (1..1_000).map(|n| dir.join(numbered(name, n, folder))).find(|p| !found.contains(p) && (fs::symlink_metadata(p).is_err() || holds(p, top)))?;
        if fs::symlink_metadata(&to).is_err() {
            if !save {
                return None;
            }
            let from = aside.join(i.to_string());
            fs::create_dir_all(aside).ok()?;
            for (e, at, crc) in top {
                let to = from.join(e.name.strip_prefix(name.as_str()).unwrap_or_default().trim_start_matches('/'));
                if e.folder {
                    fs::create_dir(to).ok()?;
                } else {
                    // `join` with nothing leaves a "/" at the end, which no file has.
                    let to: PathBuf = to.components().collect();
                    copy_out(zip, *at, e.size, *crc, &to)?;
                }
            }
            moves.push((from, to.clone()));
        }
        found.push(to);
    }
    for (i, (from, to)) in moves.iter().enumerate() {
        if fs::rename(from, to).is_err() {
            for (from, to) in &moves[..i] {
                let _ = fs::rename(to, from);
            }
            return None;
        }
    }
    Some(found)
}

fn copy_out(zip: &mut (impl Read + Seek), at: u64, size: u64, crc: u32, to: &Path) -> Option<()> {
    zip.seek(SeekFrom::Start(at)).ok()?;
    let mut out = File::create_new(to).ok()?;
    let (mut left, mut sum, mut buf) = (size, Crc::new(), vec![0u8; 1 << 16]);
    while left > 0 {
        let n = left.min(buf.len() as u64) as usize;
        zip.read_exact(&mut buf[..n]).ok()?;
        sum.add(&buf[..n]);
        out.write_all(&buf[..n]).ok()?;
        left -= n as u64;
    }
    (sum.value() == crc).then_some(())
}

/// Whether a file or folder is just what the bundle holds under this name.
fn holds(path: &Path, top: &[Stored]) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else { return false };
    if meta.is_dir() != top[0].0.folder || (!meta.is_dir() && (!meta.is_file() || meta.len() != top[0].0.size)) {
        return false;
    }
    let (mut there, mut bytes) = (Vec::new(), 0);
    if add(&mut there, &mut bytes, top[0].0.name.clone(), path, &meta) != Some(true) || there.len() != top.len() {
        return false;
    }
    let want: BTreeMap<&str, _> = top.iter().map(|(e, _, crc)| (e.name.as_str(), (e, crc))).collect();
    there.iter().all(|(e, path)| want.get(e.name.as_str()).is_some_and(|(w, crc)| *w == e && (e.folder || crc_of(path).is_ok_and(|c| c == **crc))))
}

fn crc_of(path: &Path) -> io::Result<u32> {
    let (mut from, mut crc, mut buf) = (File::open(path)?, Crc::new(), vec![0u8; 1 << 16]);
    loop {
        match from.read(&mut buf)? {
            0 => return Ok(crc.value()),
            n => crc.add(&buf[..n]),
        }
    }
}

/// The checksum ZIP files use.
struct Crc(u32);

impl Crc {
    const TABLE: [u32; 256] = {
        let (mut table, mut i) = ([0u32; 256], 0);
        while i < 256 {
            let (mut c, mut bit) = (i as u32, 0);
            while bit < 8 {
                c = if c & 1 == 1 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
                bit += 1;
            }
            table[i] = c;
            i += 1;
        }
        table
    };

    fn new() -> Self {
        Self(!0)
    }

    fn add(&mut self, bytes: &[u8]) {
        self.0 = bytes.iter().fold(self.0, |c, b| Self::TABLE[((c ^ u32::from(*b)) & 0xFF) as usize] ^ (c >> 8));
    }

    fn value(&self) -> u32 {
        !self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder that goes away with the test.
    struct Dir(PathBuf);

    impl Dir {
        fn new() -> Self {
            let d = std::env::temp_dir().join(format!("tailclip-bundle-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&d).unwrap();
            Self(d)
        }

        fn put(&self, name: &str, bytes: &[u8]) -> PathBuf {
            let p = self.0.join(name);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, bytes).unwrap();
            p
        }

        fn names(&self) -> Vec<String> {
            let mut n: Vec<_> = fs::read_dir(&self.0).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
            n.sort();
            n
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// What docs/design/bundle.zip holds. The Mac's test packs the same files and compares too;
    /// the Android test unpacks it.
    fn sample(d: &Dir) -> Vec<PathBuf> {
        d.put("Trip/notes.txt", "Zug um 9\n".as_bytes());
        d.put("Trip/Fotos/übersicht.txt", b"1\n2\n3\n");
        d.put("Trip/Fotos/.DS_Store", b"clutter");
        fs::create_dir_all(d.0.join("Trip/empty")).unwrap();
        vec![d.put("a.txt", b"first"), d.0.join("Trip"), d.put("other/a.txt", b"second")]
    }

    #[test]
    fn the_same_files_give_the_same_bytes_as_on_a_mac() {
        let (from, to) = (Dir::new(), Dir::new());
        let p = pack(&sample(&from), &to.0).unwrap().unwrap();
        assert_eq!((p.name.as_str(), p.items), ("a.txt and 2 more.zip", 3));
        if std::env::var_os("TAILCLIP_WRITE_SAMPLE").is_some() {
            fs::copy(&p.path, concat!(env!("CARGO_MANIFEST_DIR"), "/../docs/design/bundle.zip")).unwrap();
        }
        let known = include_bytes!("../../docs/design/bundle.zip");
        assert!(fs::read(&p.path).unwrap() == known, "not the bytes in docs/design/bundle.zip");
        assert_eq!((p.sha256.as_str(), p.size), (crate::sha256_hex(known).as_str(), known.len() as u64));
        assert_eq!(p.path, to.0.join(&p.sha256));
        assert_eq!(to.names(), [p.sha256], "nothing else is left behind");
    }

    #[test]
    fn a_phone_packs_the_same_bytes() {
        let (from, to) = (Dir::new(), Dir::new());
        let files = [from.put("1/ä.txt", b"first"), from.put("2/Ä.txt", b"second"), from.put("leer", b"")];
        let p = pack(&files, &to.0).unwrap().unwrap();
        // Android's test has the same files and the same SHA-256.
        assert_eq!((p.name.as_str(), p.sha256.as_str()), ("ä.txt and 2 more.zip", "91396efce6ab838cf24081ac3b987e19f2d9974e1eed0f5fc0f6f4004eede494"));
    }

    #[test]
    fn files_and_folders_arrive_as_they_were() {
        let (from, blobs, to) = (Dir::new(), Dir::new(), Dir::new());
        let zip = pack(&sample(&from), &blobs.0).unwrap().unwrap().path;
        assert_eq!(unpack(&zip, &to.0, false), None, "only looked for");
        assert!(to.names().is_empty());

        let got = unpack(&zip, &to.0, true).unwrap();
        assert_eq!(got, ["a.txt", "Trip", "a (2).txt"].map(|n| to.0.join(n)));
        assert_eq!(to.names(), ["Trip", "a (2).txt", "a.txt"]);
        assert_eq!(fs::read(to.0.join("a (2).txt")).unwrap(), b"second");
        assert_eq!(fs::read(to.0.join("Trip/Fotos/übersicht.txt")).unwrap(), b"1\n2\n3\n");
        assert!(to.0.join("Trip/empty").is_dir() && !to.0.join("Trip/Fotos/.DS_Store").exists());

        // Again: what is there already is used, unless it has changed since.
        assert_eq!(unpack(&zip, &to.0, true).unwrap(), got);
        assert_eq!(unpack(&zip, &to.0, false).unwrap(), got);
        to.put("Trip/notes.txt", b"Zug um 8\n");
        to.put("a.txt", b"FIRST");
        assert_eq!(unpack(&zip, &to.0, false), None);
        assert_eq!(unpack(&zip, &to.0, true).unwrap(), ["a (3).txt", "Trip (2)", "a (2).txt"].map(|n| to.0.join(n)));
        assert_eq!(fs::read(to.0.join("a.txt")).unwrap(), b"FIRST", "nothing is overwritten");
    }

    #[test]
    fn one_folder_is_named_after_it_and_too_much_is_not_packed() {
        let (from, to) = (Dir::new(), Dir::new());
        from.put("v1.2/a", b"x");
        let p = pack(&[from.0.join("v1.2"), from.0.join("gone")], &to.0).unwrap().unwrap();
        assert_eq!((p.name.as_str(), p.items), ("v1.2.zip", 1));
        assert_eq!(numbered("v1.2", 2, true), "v1.2 (2)");
        assert_eq!(numbered(".env", 2, false), ".env (2)");

        assert!(pack(&[from.0.join("gone")], &to.0).unwrap().is_none());
        File::create(from.0.join("v1.2/big")).unwrap().set_len(MAX_BYTES).unwrap();
        assert!(pack(&[from.0.join("v1.2")], &to.0).unwrap().is_none());
        fs::remove_file(from.0.join("v1.2/big")).unwrap();
        for i in 0..MAX_ENTRIES {
            from.put(&format!("v1.2/{i}"), b"");
        }
        assert!(pack(&[from.0.join("v1.2")], &to.0).unwrap().is_none());
    }

    #[cfg(unix)]
    #[test]
    fn links_inside_folders_are_left_out() {
        let (from, to, out) = (Dir::new(), Dir::new(), Dir::new());
        from.put("d/a", b"x");
        from.put("secret", b"s");
        std::os::unix::fs::symlink(from.0.join("d"), from.0.join("d/loop")).unwrap();
        std::os::unix::fs::symlink(from.0.join("secret"), from.0.join("d/link")).unwrap();
        let p = pack(&[from.0.join("d")], &to.0).unwrap().unwrap();
        let got = unpack(&p.path, &out.0, true).unwrap();
        assert_eq!(fs::read_dir(&got[0]).unwrap().count(), 1);
    }

    /// A bundle with these names, as another device might make it up.
    fn made_up(d: &Dir, names: &[&str]) -> PathBuf {
        let empty = d.put("empty", b"abc");
        let entries: Vec<_> = names.iter().map(|n| (Entry { name: n.trim_end_matches('/').into(), folder: n.ends_with('/'), size: 0 }, empty.clone())).collect();
        let zip = d.0.join(format!("{}.zip", uuid::Uuid::new_v4()));
        write_zip(&zip, &entries).unwrap();
        zip
    }

    #[test]
    fn a_bundle_cannot_reach_outside_its_folder() {
        let (from, to) = (Dir::new(), Dir::new());
        let inside = to.0.join("in");
        fs::create_dir(&inside).unwrap();
        for names in [&["../x"][..], &["/x"], &["a/", "a/../../x"], &["a//x"], &["a/x"], &["a", "a/x"], &["a", "A"], &["b/", "a", "b/x"], &["a/", "a/b/c"], &[]] {
            assert_eq!(unpack(&made_up(&from, names), &inside, true), None, "{names:?}");
            assert_eq!(to.names(), ["in"], "{names:?}");
            assert_eq!(fs::read_dir(&inside).unwrap().count(), 0, "{names:?}");
        }
        // Harmless once cleaned.
        assert_eq!(unpack(&made_up(&from, &[".."]), &inside, true).unwrap(), [inside.join("clip")]);
    }

    #[test]
    fn a_damaged_bundle_is_turned_down() {
        let (from, blobs, to) = (Dir::new(), Dir::new(), Dir::new());
        let zip = fs::read(pack(&sample(&from), &blobs.0).unwrap().unwrap().path).unwrap();
        assert!(read_zip(&mut io::Cursor::new(&zip)).is_some());
        // Any byte of its list, and any length.
        let mut turned_down = 0;
        for i in 0..zip.len() {
            let mut bad = zip.clone();
            bad[i] ^= 0x55;
            let p = from.put("bad", &bad);
            turned_down += usize::from(unpack(&p, &to.0, true).is_none());
            assert!(read_zip(&mut io::Cursor::new(&zip[..i])).is_none());
        }
        assert!(turned_down > 100, "{turned_down}");
        assert!(to.names().iter().all(|n| !n.ends_with(".part")), "{:?}", to.names());
        // What another program packed, for one: compressed.
        assert!(read_zip(&mut io::Cursor::new(b"PK\x05\x06\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0")).is_none());
    }
}
