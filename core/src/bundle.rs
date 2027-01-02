//! Several files, or a folder, as one clip: a ZIP file that every device can open, packed so
//! simply that each app reads and writes it without help (docs/design/protocol.md, "Several
//! files and folders"). The same files always give the same bytes, so a bundle has a SHA-256
//! like any other file.

use crate::{safe_file_name, sha256_file};
use flate2::Crc;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

/// The most a bundle takes up, in bytes: every device fetches it without asking.
pub const MAX_BYTES: u64 = crate::MAX_UNASKED;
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
    /// How many files and folders were left out because they can't be read.
    pub unreadable: usize,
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
    let Some(packed) = pack_aside(paths, dir)? else { return Ok(None) };
    let path = dir.join(&packed.sha256);
    fs::rename(&packed.path, &path).inspect_err(|_| drop(fs::remove_file(&packed.path)))?;
    Ok(Some(Packed { path, ..packed }))
}

/// The SHA-256 of what `pack` would make of these. None of it stays in `dir`.
pub fn sha256(paths: &[PathBuf], dir: &Path) -> Option<String> {
    let made = pack_aside(paths, dir).ok()??;
    let _ = fs::remove_file(made.path);
    Some(made.sha256)
}

/// The same as `pack`, but the result stays under a name that nobody looks for. Whoever calls this moves
/// it to its place or deletes it.
pub(crate) fn pack_aside(paths: &[PathBuf], dir: &Path) -> io::Result<Option<Packed>> {
    let Ok(Collected { names, entries, unreadable, .. }) = collect(paths) else { return Ok(None) };
    if names.is_empty() {
        return Ok(None);
    }
    fs::create_dir_all(dir)?;
    let part = dir.join(format!("{}.part", uuid::Uuid::new_v4().simple()));
    let (sha256, size) = write_zip(&part, &entries).inspect_err(|_| drop(fs::remove_file(&part)))?;
    Ok(Some(Packed { path: part, sha256, size, name: format!("{}.zip", title(&names)), items: names.len() as u32, unreadable }))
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

#[derive(Default)]
struct Collected {
    /// The names at the top.
    names: Vec<String>,
    /// Everything to pack, with where it is on this computer.
    entries: Vec<Source>,
    /// What the ZIP file takes up.
    bytes: u64,
    unreadable: usize,
}

/// Whether `pack` turns these down because they are too large together, or too many.
pub fn is_too_much(paths: &[PathBuf]) -> bool {
    collect(paths).is_err()
}

struct TooMuch;

fn collect(paths: &[PathBuf]) -> Result<Collected, TooMuch> {
    let mut all = Collected { bytes: 22, ..Default::default() };
    let mut taken = HashSet::new();
    for path in paths {
        let (Some(name), Ok(meta)) = (path.file_name(), path.metadata()) else { continue };
        if !all.can_read(path, &meta) {
            continue;
        }
        // Two files of one name, from different folders.
        let name = free_name(&name.to_string_lossy(), meta.is_dir(), &mut taken);
        if all.add(name.clone(), path, &meta)? {
            all.names.push(name);
        }
    }
    Ok(all)
}

impl Collected {
    /// One file that is locked or belongs to someone else must not keep back all the others.
    fn can_read(&mut self, path: &Path, meta: &fs::Metadata) -> bool {
        let ok = if meta.is_dir() { fs::read_dir(path).is_ok() } else { !meta.is_file() || File::open(path).is_ok() };
        self.unreadable += usize::from(!ok);
        ok
    }

    /// Adds a file or a folder with what is in it. Whether it was added.
    fn add(&mut self, name: String, path: &Path, meta: &fs::Metadata) -> Result<bool, TooMuch> {
        let folder = meta.is_dir();
        if !folder && !meta.is_file() {
            return Ok(false);
        }
        let size = if folder { 0 } else { meta.len() };
        // With its two headers, which carry its name.
        self.bytes += size + 76 + 2 * (name.len() as u64 + u64::from(folder));
        if self.bytes > MAX_BYTES || self.entries.len() >= MAX_ENTRIES || name.len() > 4_000 {
            return Err(TooMuch);
        }
        self.entries.push((Entry { name: name.clone(), folder, size }, path.to_path_buf()));
        if folder {
            let mut taken = HashSet::new();
            for (own, path, meta) in inside(path) {
                if self.can_read(&path, &meta) {
                    // Linux can have an "a" next to an "A", or names that aren't text and look the same once they are.
                    let own = free_name(&own, meta.is_dir(), &mut taken);
                    self.add(format!("{name}/{own}"), &path, &meta)?;
                }
            }
        }
        Ok(true)
    }
}

/// What is in a folder, in a fixed order, whatever the file system's is.
fn inside(folder: &Path) -> Vec<(String, PathBuf, fs::Metadata)> {
    let mut found: Vec<_> = fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        // Not what a link points to: it may lead back here, or anywhere.
        .filter_map(|e| Some((e.file_name().to_string_lossy().into_owned(), e.path(), e.metadata().ok()?)))
        .filter(|(name, ..)| !CLUTTER.contains(&name.as_str()))
        .collect();
    found.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
    found
}

/// Tells whether files and folders are still what they were: what is there, how large, and when
/// it was last changed. None if one of them is gone.
pub fn state_of(paths: &[PathBuf]) -> Option<Vec<(PathBuf, u64, std::time::SystemTime)>> {
    let mut found = Vec::new();
    // Follow top-level symlinks (matching `collect`), while `inside()` stays non-following.
    let mut waiting: Vec<_> = paths.iter().map(|p| Some((p.clone(), fs::metadata(p).ok()?))).collect::<Option<_>>()?;
    while let Some((path, meta)) = waiting.pop() {
        if meta.is_dir() {
            // Not when the folder itself was changed: looking into it can be enough for that.
            waiting.extend(inside(&path).into_iter().map(|(_, p, m)| (p, m)));
            found.push((path, 0, std::time::UNIX_EPOCH));
        } else {
            found.push((path, meta.len(), meta.modified().ok()?));
        }
    }
    Some(found)
}

/// The name, or the next of "a (2).pdf", "a (3).pdf" that isn't taken, whatever its case.
fn free_name(name: &str, folder: bool, taken: &mut HashSet<String>) -> String {
    (1..).map(|n| numbered(name, n, folder)).find(|n| taken.insert(n.to_lowercase())).unwrap_or_default()
}

/// "a.pdf", then "a (2).pdf", "a (3).pdf".
fn numbered(name: &str, n: u32, folder: bool) -> String {
    let dot = name.rfind('.').filter(|i| *i > 0 && !folder).unwrap_or(name.len());
    if n == 1 { name.into() } else { format!("{} ({n}){}", &name[..dot], &name[dot..]) }
}

/// How much of a file is read at once. One that fits is written in one go, and read once.
const PIECE: usize = 1 << 18;

/// Writes the ZIP file and returns its SHA-256 and size.
fn write_zip(to: &Path, entries: &[Source]) -> io::Result<(String, u64)> {
    let mut out = BufWriter::with_capacity(PIECE, File::create_new(to)?);
    // Of what has been written so far, as long as nothing in it had to be changed.
    let mut hasher = Some(Sha256::new());
    let put = |out: &mut BufWriter<File>, hasher: &mut Option<Sha256>, bytes: &[u8]| {
        if let Some(h) = hasher {
            h.update(bytes);
        }
        out.write_all(bytes)
    };
    let (mut at, mut list, mut buf) = (0u64, Vec::new(), vec![0u8; PIECE]);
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
        let mut from = if e.folder { None } else { Some(File::open(path)?) };
        let mut n = from.as_mut().map_or(Ok(0), |f| fill(f, &mut buf))?;
        let (mut crc, mut size) = (Crc::new(), n as u64);
        let around = at + list.len() as u64 + 76 + 2 * name.len() as u64 + 22;
        if around.saturating_add(size) > MAX_BYTES {
            return Err(io::Error::other("a file grew while it was packed"));
        }
        crc.update(&buf[..n]);
        // The checksum comes before the bytes: that of a longer file is filled in afterwards.
        let whole = n < buf.len();
        put(&mut out, &mut hasher, b"PK\x03\x04")?;
        put(&mut out, &mut hasher, &if whole { head(crc.sum(), size as u32) } else { head(0, 0) })?;
        put(&mut out, &mut hasher, name.as_bytes())?;
        put(&mut out, &mut hasher, &buf[..n])?;
        if let Some(from) = from.as_mut().filter(|_| !whole) {
            hasher = None;
            loop {
                n = from.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                size += n as u64;
                if around.saturating_add(size) > MAX_BYTES {
                    return Err(io::Error::other("a file grew while it was packed"));
                }
                crc.update(&buf[..n]);
                out.write_all(&buf[..n])?;
            }
            out.seek(SeekFrom::Start(at + 4))?;
            out.write_all(&head(crc.sum(), size as u32))?;
            out.seek(SeekFrom::End(0))?;
        }
        list.extend(b"PK\x01\x02");
        list.extend(0x0314u16.to_le_bytes()); // Made on a Unix system, for the modes below.
        list.extend(head(crc.sum(), size as u32));
        list.extend([0u8; 6]);
        let mode: u32 = if e.folder { 0o40755 << 16 | 0x10 } else { 0o100644 << 16 };
        list.extend(mode.to_le_bytes());
        list.extend((at as u32).to_le_bytes());
        list.extend(name.as_bytes());
        at += 30 + name.len() as u64 + size;
    }
    let long = list.len() as u32;
    list.extend(b"PK\x05\x06\0\0\0\0");
    for _ in 0..2 {
        list.extend((entries.len() as u16).to_le_bytes());
    }
    list.extend(long.to_le_bytes());
    list.extend((at as u32).to_le_bytes());
    list.extend([0, 0]);
    put(&mut out, &mut hasher, &list)?;
    out.flush()?;
    match hasher {
        Some(h) => Ok((hex::encode(h.finalize()), at + list.len() as u64)),
        None => sha256_file(to),
    }
}

/// Reads until `buf` is full or the file ends. Returns how much there was.
fn fill(from: &mut impl Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match from.read(&mut buf[n..])? {
            0 => break,
            more => n += more,
        }
    }
    Ok(n)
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
    let aside = part_in(dir);
    let done = place(&mut zip, &tops, dir, &aside, save);
    let _ = fs::remove_dir_all(&aside);
    done
}

/// Held while a name is looked for or taken, so that no clip sees another one's half done.
/// Other programs don't have it: a name can still be taken in between.
static PLACING: Mutex<()> = Mutex::new(());

fn placing() -> MutexGuard<'static, ()> {
    PLACING.lock().unwrap_or_else(|e| e.into_inner())
}

/// Where the files and folders of `top` are, or would go, and whether they are there. Looking
/// again would take another clip's for them, if they came in between.
fn room(dir: &Path, found: &[PathBuf], top: &[Stored]) -> Option<(PathBuf, bool)> {
    // Most disks take "a" and "A" for the same name.
    let lower = |p: &Path| p.file_name().map(|n| n.to_string_lossy().to_lowercase());
    (1..1_000).map(|n| dir.join(numbered(&top[0].0.name, n, top[0].0.folder))).find_map(|p| match () {
        _ if found.iter().any(|f| lower(f) == lower(&p)) => None,
        _ if fs::symlink_metadata(&p).is_err() => Some((p, false)),
        _ => holds(&p, top).then_some((p, true)),
    })
}

fn place(zip: &mut (impl Read + Seek), tops: &[Vec<Stored>], dir: &Path, aside: &Path, save: bool) -> Option<Vec<PathBuf>> {
    let (mut found, mut moves) = (Vec::<PathBuf>::new(), Vec::new());
    for (i, top) in tops.iter().enumerate() {
        let name = &top[0].0.name;
        let (to, there) = {
            let _alone = placing();
            room(dir, &found, top)?
        };
        if !there {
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
            moves.push((from, i));
        }
        found.push(to);
    }
    move_all(&moves, tops, dir, &mut found).then_some(found)
}

/// Moves what was unpacked aside to where it was `found` that it goes, or to the next free name.
/// All of it or nothing.
fn move_all(moves: &[(PathBuf, usize)], tops: &[Vec<Stored>], dir: &Path, found: &mut [PathBuf]) -> bool {
    let _alone = placing();
    let mut moved = Vec::new();
    'moves: for (from, i) in moves {
        for _ in 0..1_000 {
            match move_new(from, &found[*i]) {
                Ok(()) => {
                    moved.push((from, found[*i].clone()));
                    continue 'moves;
                }
                // Another clip's file of that name came first: the next name, then.
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(_) => break,
            }
            found[*i] = PathBuf::new();
            let Some((to, there)) = room(dir, found, &tops[*i]) else { break };
            found[*i] = to;
            // Not one of `moved`: it is another clip's, too.
            if there {
                continue 'moves;
            }
        }
        for (from, to) in moved {
            let _ = fs::rename(to, from);
        }
        return false;
    }
    true
}

/// Moves a file or folder to where nothing is. A rename would replace a file that has come to
/// be there since it was looked for.
fn move_new(from: &Path, to: &Path) -> io::Result<()> {
    if from.is_file() {
        match fs::hard_link(from, to) {
            // It is there. The other name goes with the folder it is in, or is left to `tidy`.
            Ok(()) => return fs::remove_file(from).or(Ok(())),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Err(e),
            // Not every file system has links, and FAT, on a memory card, doesn't.
            Err(_) => return claim(from, to),
        }
    }
    if cfg!(unix) {
        // Only one can create the folder, and then replaces the empty one.
        fs::create_dir(to)?;
        return fs::rename(from, to).inspect_err(|_| {
            let _ = fs::remove_dir(to);
        });
    }
    let there = || fs::symlink_metadata(to).is_ok();
    if there() {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    // Windows has several errors for a folder that came to be there just now.
    fs::rename(from, to).map_err(|e| if there() { io::ErrorKind::AlreadyExists.into() } else { e })
}

/// Moves a file without links: only one can create the name, and then replaces what it created.
fn claim(from: &Path, to: &Path) -> io::Result<()> {
    File::create_new(to)?;
    fs::rename(from, to).inspect_err(|_| {
        let _ = fs::remove_file(to);
    })
}

/// Where a file called `name` is in `dir`, or would go: "a.pdf", "a (2).pdf" and so on. Also
/// whether it is there, with that SHA-256. With its `size`, only files as long as it are read.
pub fn find_saved(dir: &Path, name: &str, sha: &str, size: Option<u64>) -> (PathBuf, bool) {
    let _alone = placing();
    look_for(dir, name, sha, size)
}

/// The same for who is `placing` already.
fn look_for(dir: &Path, name: &str, sha: &str, size: Option<u64>) -> (PathBuf, bool) {
    // Another device chose the name; it must not lead out of this folder.
    let name = &safe_file_name(name);
    for n in 1..1_000 {
        let to = dir.join(numbered(name, n, false));
        // Also a link that leads nowhere is something that is there.
        if fs::symlink_metadata(&to).is_err() {
            return (to, false);
        }
        let may_be = fs::metadata(&to).is_ok_and(|m| m.is_file() && size.is_none_or(|s| s == m.len()));
        if may_be && sha256_file(&to).is_ok_and(|(s, _)| s == sha) {
            return (to, true);
        }
    }
    (dir.join(format!("{}-{name}", uuid::Uuid::new_v4().simple())), false)
}

/// Moves a file into `dir`, next to what is there, and says where it is now. If the same file is
/// there already, `from` stays as it is; also if this fails, such as from one disk to another.
pub fn move_in(from: &Path, dir: &Path, name: &str, sha: &str) -> io::Result<PathBuf> {
    let size = fs::metadata(from)?.len();
    // From the look to the move: what is there now can be a bundle's that isn't saved after all.
    let _alone = placing();
    loop {
        let (to, there) = look_for(dir, name, sha, Some(size));
        if there {
            return Ok(to);
        }
        match move_new(from, &to) {
            Ok(()) => return Ok(to),
            // Another file of that name came first: the next name, then.
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
}

/// The same with a copy. Nobody sees half of it, and nothing is left of one that fails.
pub fn copy_in(from: &Path, dir: &Path, name: &str, sha: &str) -> io::Result<PathBuf> {
    if let (to, true) = find_saved(dir, name, sha, Some(fs::metadata(from)?.len())) {
        return Ok(to);
    }
    let part = part_in(dir);
    let done = fs::copy(from, &part).and_then(|_| move_in(&part, dir, name, sha));
    let _ = fs::remove_file(&part);
    done
}

/// A name in `dir` for something that isn't complete yet. What is left of it, `tidy` removes.
pub fn part_in(dir: &Path) -> PathBuf {
    dir.join(format!(".{}.part", uuid::Uuid::new_v4().simple()))
}

/// Whether a ZIP file was packed by TailClip, for one that comes without `Clip::items`: from a
/// hub. Its first header is always the same, down to the date.
pub fn is_ours(zip: &Path) -> bool {
    let mut head = [0u8; 14];
    File::open(zip).and_then(|mut f| f.read_exact(&mut head)).is_ok() && &head == b"PK\x03\x04\x14\0\0\x08\0\0\0\0\x21\0"
}

/// Removes what unpacking left in `dir` when the computer or the app ended in the middle of it.
pub fn tidy(dir: &Path) {
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = e.file_name();
        let ours = name.to_str().and_then(|n| n.strip_prefix('.')?.strip_suffix(".part")).is_some_and(|id| uuid::Uuid::parse_str(id).is_ok());
        // Another copy of the app may be at it right now.
        let old = e.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|age| age.as_secs() > 3600));
        if ours && old {
            let _ = fs::remove_dir_all(e.path()).or_else(|_| fs::remove_file(e.path()));
        }
    }
}

fn copy_out(zip: &mut (impl Read + Seek), at: u64, size: u64, crc: u32, to: &Path) -> Option<()> {
    zip.seek(SeekFrom::Start(at)).ok()?;
    let mut out = File::create_new(to).ok()?;
    let (mut left, mut sum, mut buf) = (size, Crc::new(), vec![0u8; size.min(PIECE as u64) as usize]);
    while left > 0 {
        let n = left.min(buf.len() as u64) as usize;
        zip.read_exact(&mut buf[..n]).ok()?;
        sum.update(&buf[..n]);
        out.write_all(&buf[..n]).ok()?;
        left -= n as u64;
    }
    (sum.sum() == crc).then_some(())
}

/// Whether a file or folder is just what the bundle holds under this name.
fn holds(path: &Path, top: &[Stored]) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else { return false };
    if meta.is_dir() != top[0].0.folder || (!meta.is_dir() && (!meta.is_file() || meta.len() != top[0].0.size)) {
        return false;
    }
    let mut there = Collected::default();
    if !matches!(there.add(top[0].0.name.clone(), path, &meta), Ok(true)) || there.entries.len() != top.len() {
        return false;
    }
    let want: HashMap<&str, _> = top.iter().map(|(e, _, crc)| (e.name.as_str(), (e, crc))).collect();
    there.entries.iter().all(|(e, path)| want.get(e.name.as_str()).is_some_and(|(w, crc)| *w == e && (e.folder || crc_of(path).is_ok_and(|c| c == **crc))))
}

fn crc_of(path: &Path) -> io::Result<u32> {
    let (mut from, mut crc, mut buf) = (File::open(path)?, Crc::new(), vec![0u8; 1 << 16]);
    loop {
        match from.read(&mut buf)? {
            0 => return Ok(crc.sum()),
            n => crc.update(&buf[..n]),
        }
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
    fn long_and_short_files_together_are_packed_right() {
        let (from, to, out) = (Dir::new(), Dir::new(), Dir::new());
        let bytes = |n: usize| (0..n).map(|i| (i % 251) as u8).collect::<Vec<_>>();
        let files = [("a", 10), ("b", PIECE - 1), ("c", PIECE), ("d", PIECE + 1), ("e", 3 * PIECE + 5), ("f", 0)];
        for part in [&files[..2], &files[..]] {
            let paths: Vec<_> = part.iter().map(|(name, n)| from.put(name, &bytes(*n))).collect();
            let p = pack(&paths, &to.0).unwrap().unwrap();
            assert_eq!((p.sha256.clone(), p.size), sha256_file(&p.path).unwrap());
            unpack(&p.path, &out.0, true).unwrap();
            for (name, n) in part {
                assert!(fs::read(out.0.join(name)).unwrap() == bytes(*n), "{name}");
            }
        }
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
        // What is around the files counts too: whoever gets it goes by the size of the ZIP.
        let around = p.size - 1 + 76 + 2 * "v1.2/big".len() as u64;
        let big = File::create(from.0.join("v1.2/big")).unwrap();
        big.set_len(MAX_BYTES - around).unwrap();
        assert!(pack(&[from.0.join("v1.2")], &to.0).unwrap().is_none());
        assert!(is_too_much(&[from.0.join("v1.2")]));
        big.set_len(MAX_BYTES - around - 1).unwrap();
        assert!(!is_too_much(&[from.0.join("v1.2")]) && !is_too_much(&[from.0.join("nothing here")]));
        assert_eq!(pack(&[from.0.join("v1.2")], &to.0).unwrap().unwrap().size, MAX_BYTES);
        fs::remove_file(from.0.join("v1.2/big")).unwrap();
        for i in 0..MAX_ENTRIES {
            from.put(&format!("v1.2/{i}"), b"");
        }
        assert!(pack(&[from.0.join("v1.2")], &to.0).unwrap().is_none());
    }

    #[cfg(unix)]
    #[test]
    fn what_cannot_be_read_is_left_out_and_counted() {
        use std::os::unix::fs::PermissionsExt;
        let (from, to, out) = (Dir::new(), Dir::new(), Dir::new());
        let files = [from.put("a", b"x"), from.put("b", b"y"), from.put("d/c", b"z")];
        from.put("d/locked/e", b"e");
        for p in [&files[0], &files[2], &from.0.join("d/locked")] {
            fs::set_permissions(p, fs::Permissions::from_mode(0o0)).unwrap();
        }
        if File::open(&files[0]).is_ok() {
            return; // Root reads everything.
        }
        let p = pack(&[files[0].clone(), files[1].clone(), from.0.join("d")], &to.0).unwrap().unwrap();
        assert_eq!((p.name.as_str(), p.items, p.unreadable), ("b and 1 more.zip", 2, 3));
        assert_eq!(unpack(&p.path, &out.0, true).unwrap().len(), 2);
        assert!(pack(&files[..1], &to.0).unwrap().is_none());
        fs::set_permissions(from.0.join("d/locked"), fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn names_only_linux_tells_apart_all_arrive() {
        use std::os::unix::ffi::OsStrExt;
        let (from, to, out) = (Dir::new(), Dir::new(), Dir::new());
        from.put("d/A.txt", b"1");
        from.put("d/a.txt", b"2");
        for name in [&b"x\xff"[..], b"x\xfe"] {
            fs::write(from.0.join("d").join(std::ffi::OsStr::from_bytes(name)), name).unwrap();
        }
        let p = pack(&[from.0.join("d")], &to.0).unwrap().unwrap();
        unpack(&p.path, &out.0, true).unwrap();
        assert_eq!(Dir(out.0.join("d")).names(), ["A.txt", "a (2).txt", "x\u{fffd}", "x\u{fffd} (2)"]);
    }

    #[test]
    fn a_file_that_turned_up_meanwhile_is_not_replaced() {
        let d = Dir::new();
        let (from, to) = (d.put("from", b"new"), d.put("to", b"old"));
        assert!(move_new(&from, &to).is_err());
        assert_eq!((fs::read(&from).unwrap(), fs::read(&to).unwrap()), (b"new".to_vec(), b"old".to_vec()));
        fs::remove_file(&to).unwrap();
        move_new(&from, &to).unwrap();
        assert_eq!((d.names(), fs::read(&to).unwrap()), (vec!["to".to_string()], b"new".to_vec()));
    }

    #[test]
    fn files_of_one_name_are_kept_side_by_side() {
        let (d, from) = (Dir::new(), Dir::new());
        let sha = |b: &[u8]| hex::encode(Sha256::digest(b));
        // Many at once, each of them twice.
        let saved: Vec<PathBuf> = std::thread::scope(|s| {
            let all: Vec<_> = (0..24u8)
                .map(|i| {
                    let (dir, from) = (&d.0, from.put(&i.to_string(), &[i / 2; 9]));
                    s.spawn(move || if i % 3 == 0 { move_in(&from, dir, "../screenshot.png", &sha(&[i / 2; 9])) } else { copy_in(&from, dir, "screenshot.png", &sha(&[i / 2; 9])) }.unwrap())
                })
                .collect();
            all.into_iter().map(|t| t.join().unwrap()).collect()
        });
        for (i, p) in saved.iter().enumerate() {
            assert_eq!(fs::read(p).unwrap(), [i as u8 / 2; 9]);
        }
        assert!(d.names().iter().all(|n| n.starts_with("screenshot")), "{:?}", d.names());
        assert!((12..=24).contains(&d.names().len()));

        // Without links, too, only one gets the name.
        let without = d.0.join("without");
        let got: usize = std::thread::scope(|s| {
            let all: Vec<_> = (0..12u8)
                .map(|i| {
                    let (from, to) = (from.put(&format!("w{i}"), &[i]), &without);
                    s.spawn(move || match claim(&from, to) {
                        Ok(()) => 1,
                        Err(e) => {
                            assert_eq!((e.kind(), from.exists()), (io::ErrorKind::AlreadyExists, true));
                            0
                        }
                    })
                })
                .collect();
            all.into_iter().map(|t| t.join().unwrap()).sum()
        });
        assert_eq!((got, fs::read(&without).unwrap().len()), (1, 1));
        assert!(claim(&from.0.join("gone"), &d.0.join("b")).is_err() && !d.0.join("b").exists());
        fs::remove_file(without).unwrap();

        // Once more, it is the same file.
        let (n, again) = (d.names().len(), from.put("again", &[3; 9]));
        assert_eq!(fs::read(copy_in(&again, &d.0, "screenshot.png", &sha(&[3; 9])).unwrap()).unwrap(), [3; 9]);
        assert_eq!(d.names().len(), n);
        assert!(copy_in(&from.0.join("gone"), &d.0, "a", "").is_err());
        assert_eq!(d.names().len(), n);
        assert_eq!(copy_in(&again, &d.0, "README", "?").and(copy_in(&again, &d.0, "README", "?")).unwrap(), d.0.join("README (2)"));
    }

    #[cfg(unix)]
    #[test]
    fn nothing_is_written_through_a_link() {
        let (d, from) = (Dir::new(), Dir::new());
        std::os::unix::fs::symlink(from.0.join("elsewhere"), d.0.join("a")).unwrap();
        assert_eq!(copy_in(&from.put("f", b"new"), &d.0, "a", "?").unwrap(), d.0.join("a (2)"));
        assert!(!from.0.join("elsewhere").exists());
    }

    #[test]
    fn a_change_shows() {
        let d = Dir::new();
        d.put("d/a", b"1");
        let paths = [d.0.join("d")];
        let was = state_of(&paths).unwrap();
        d.put("d/.DS_Store", b"looked at");
        assert_eq!(state_of(&paths).unwrap(), was);
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
        File::options().write(true).open(d.0.join("d/a")).unwrap().set_modified(later).unwrap();
        assert_ne!(state_of(&paths).unwrap(), was);
        let was = state_of(&paths).unwrap();
        d.put("d/b", b"");
        assert_ne!(state_of(&paths).unwrap(), was);
        assert_eq!(state_of(&[d.0.join("gone")]), None);
    }

    #[test]
    fn a_bundle_is_known_by_its_first_bytes() {
        let d = Dir::new();
        assert!(is_ours(Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../docs/design/bundle.zip"))));
        assert!(!is_ours(&d.put("other.zip", b"PK\x03\x04\x14\0\0\0\x08\0\0\0\x21\0 and so on")));
        assert!(!is_ours(&d.put("empty", b"")));
    }

    #[test]
    fn only_old_leftovers_are_removed() {
        let d = Dir::new();
        // As the computers' apps and the Mac's write it.
        let left = [format!(".{}.part", uuid::Uuid::new_v4().simple()), format!(".{}.part", uuid::Uuid::new_v4().to_string().to_uppercase())];
        for name in left.iter().map(String::as_str).chain([".mine.part", "a"]) {
            d.put(&format!("{name}/x"), b"");
        }
        tidy(&d.0);
        assert_eq!(d.names().len(), 4, "they may be in use");
        #[cfg(unix)]
        {
            for name in d.names() {
                File::open(d.0.join(name)).unwrap().set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(7200)).unwrap();
            }
            tidy(&d.0);
            assert_eq!(d.names(), [".mine.part", "a"]);
        }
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

    #[test]
    fn bundles_that_arrive_at_once_are_all_unpacked() {
        let (from, blobs, to) = (Dir::new(), Dir::new(), Dir::new());
        // Different files and folders of the same names, each bundle twice.
        let zips: Vec<_> = (0..8)
            .map(|i| {
                let text = i.to_string();
                let both = [from.put(&format!("{i}/a.txt"), text.as_bytes()), from.put(&format!("{i}/d/x"), text.as_bytes()).parent().unwrap().to_path_buf()];
                (text, pack(&both, &blobs.0).unwrap().unwrap().path)
            })
            .collect();
        for round in 0..20 {
            let out = to.0.join(round.to_string());
            fs::create_dir(&out).unwrap();
            let start = std::sync::Barrier::new(16);
            std::thread::scope(|s| {
                for (text, zip) in zips.iter().chain(&zips) {
                    s.spawn(|| {
                        start.wait();
                        let got = unpack(zip, &out, true).expect("unpacked");
                        assert_eq!(fs::read_to_string(&got[0]).unwrap(), *text);
                        assert_eq!(fs::read_to_string(got[1].join("x")).unwrap(), *text);
                    });
                }
            });
            assert!(fs::read_dir(&out).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().starts_with('.')), "nothing else is left behind");
            assert_eq!(fs::read_dir(&out).unwrap().count(), 16, "the same files are there once");
        }
    }

    #[test]
    fn an_empty_folder_is_not_taken_for_one_that_arrives_at_once() {
        let (from, blobs, to) = (Dir::new(), Dir::new(), Dir::new());
        fs::create_dir_all(from.0.join("1/d")).unwrap();
        from.put("2/d/x", b"x");
        let zips = ["1/d", "2/d"].map(|d| pack(&[from.0.join(d)], &blobs.0).unwrap().unwrap().path);
        for round in 0..300 {
            let out = to.0.join(round.to_string());
            fs::create_dir(&out).unwrap();
            let start = std::sync::Barrier::new(2);
            let holds = std::thread::scope(|s| {
                let both = [0, 1].map(|i| {
                    let (zip, out, start) = (&zips[i], &out, &start);
                    s.spawn(move || {
                        start.wait();
                        unpack(zip, out, true).expect("unpacked")
                    })
                });
                both.map(|t| fs::read_dir(&t.join().unwrap()[0]).unwrap().count())
            });
            assert_eq!(holds, [0, 1]);
        }
    }

    #[test]
    fn what_was_there_stays_when_the_rest_cannot_be_saved() {
        let (from, blobs, to) = (Dir::new(), Dir::new(), Dir::new());
        let zip = pack(&[from.put("a", b"same"), from.put("b", b"1"), from.put("c", b"2")], &blobs.0).unwrap().unwrap().path;
        let tops: Vec<_> = read_zip(&mut File::open(zip).unwrap()).unwrap().into_iter().map(|e| vec![e]).collect();
        // Since the names were chosen, the same "a" has come with another clip, and "c" is lost.
        to.put("a", b"other");
        to.put("a (2)", b"same");
        let moves = [(from.0.join("a"), 0), (from.0.join("b"), 1), (from.0.join("gone"), 2)];
        assert!(!move_all(&moves, &tops, &to.0, &mut ["a", "b", "c"].map(|n| to.0.join(n))));
        assert_eq!(to.names(), ["a", "a (2)"]);
        assert_eq!(fs::read(from.0.join("b")).unwrap(), b"1");
        // And without that, the one that was there is the clip's.
        let mut found = ["a", "b"].map(|n| to.0.join(n));
        assert!(move_all(&moves[..2], &tops, &to.0, &mut found));
        assert_eq!(found, ["a (2)", "b"].map(|n| to.0.join(n)));
    }

    #[test]
    fn a_file_does_not_go_with_a_bundle_that_is_not_saved() {
        let (from, blobs) = (Dir::new(), Dir::new());
        let zip = pack(&[from.put("a", b"same"), from.put("b", b"1")], &blobs.0).unwrap().unwrap().path;
        let tops: Vec<_> = read_zip(&mut File::open(zip).unwrap()).unwrap().into_iter().map(|e| vec![e]).collect();
        for _ in 0..500 {
            let (parts, to, start) = (Dir::new(), Dir::new(), std::sync::Barrier::new(2));
            let moves = [(parts.put("a", b"same"), 0), (parts.0.join("gone"), 1)];
            let alone = parts.put("alone", b"same");
            let saved = std::thread::scope(|s| {
                s.spawn(|| {
                    start.wait();
                    assert!(!move_all(&moves, &tops, &to.0, &mut ["a", "b"].map(|n| to.0.join(n))));
                });
                start.wait();
                move_in(&alone, &to.0, "a", &crate::sha256_hex(b"same")).unwrap()
            });
            assert_eq!(fs::read(saved).unwrap(), b"same");
        }
    }

    #[test]
    fn names_that_differ_only_in_case_are_two_files() {
        let (from, blobs, to) = (Dir::new(), Dir::new(), Dir::new());
        let zip = pack(&[from.put("A (2).txt", b"same"), from.put("a.txt", b"same")], &blobs.0).unwrap().unwrap().path;
        to.put("a.txt", b"other");
        for _ in 0..2 {
            assert_eq!(unpack(&zip, &to.0, true).unwrap(), ["A (2).txt", "a (3).txt"].map(|n| to.0.join(n)));
            assert_eq!(to.names().len(), 3);
        }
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

    /// What is odd about a ZIP file made by `craft_zip`.
    #[derive(Default)]
    struct Odd {
        method: u16,
        uncomp: Option<u32>,
        extra_len: u16,
        comment_len: u16,
        count: Option<u16>,
        trailing: &'static [u8],
    }

    /// A ZIP file with one entry, and whatever is `odd` about it.
    fn craft_zip(name: &[u8], payload: &[u8], odd: Odd) -> Vec<u8> {
        let Odd { method, extra_len, comment_len, trailing, .. } = odd;
        let comp = payload.len() as u32;
        let uncomp = odd.uncomp.unwrap_or(comp);
        let mut out = Vec::new();
        out.extend_from_slice(b"PK\x03\x04");
        for v in [20u16, 0x0800, method, 0, 0x0021] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        let mut crc = Crc::new();
        crc.update(payload);
        for v in [crc.sum(), comp, uncomp] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name);
        out.extend_from_slice(payload);

        let cd_start = out.len() as u32;
        let mut cd = Vec::new();
        cd.extend_from_slice(b"PK\x01\x02");
        cd.extend_from_slice(&0x0314u16.to_le_bytes());
        for v in [20u16, 0x0800, method, 0, 0x0021] {
            cd.extend_from_slice(&v.to_le_bytes());
        }
        for v in [crc.sum(), comp, uncomp] {
            cd.extend_from_slice(&v.to_le_bytes());
        }
        cd.extend_from_slice(&(name.len() as u16).to_le_bytes());
        cd.extend_from_slice(&extra_len.to_le_bytes());
        cd.extend_from_slice(&comment_len.to_le_bytes());
        cd.extend_from_slice(&[0u8; 8]); // disk, internal/external attrs
        cd.extend_from_slice(&0u32.to_le_bytes()); // local header offset
        cd.extend_from_slice(name);
        cd.extend(std::iter::repeat_n(0u8, extra_len as usize + comment_len as usize));

        let cd_len = cd.len() as u32;
        out.extend_from_slice(&cd);
        out.extend_from_slice(b"PK\x05\x06\0\0\0\0");
        let count = odd.count.unwrap_or(1);
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&cd_len.to_le_bytes());
        out.extend_from_slice(&cd_start.to_le_bytes());
        out.extend_from_slice(&(trailing.len() as u16).to_le_bytes());
        out.extend_from_slice(trailing);
        out
    }

    #[test]
    fn adversarial_zip_entries_are_rejected_explicitly() {
        let valid = craft_zip(b"ok.txt", b"hi", Odd::default());
        assert!(read_zip(&mut io::Cursor::new(&valid)).is_some());

        let cases: [(&str, &[u8], Odd); 9] = [
            ("deflate method", b"a.txt", Odd { method: 8, ..Odd::default() }),
            ("uncomp != comp", b"a.txt", Odd { uncomp: Some(999), ..Odd::default() }),
            ("extra_len != 0", b"a.txt", Odd { extra_len: 4, ..Odd::default() }),
            ("comment_len != 0", b"a.txt", Odd { comment_len: 4, ..Odd::default() }),
            ("count == 0", b"a.txt", Odd { count: Some(0), ..Odd::default() }),
            ("count > MAX_ENTRIES", b"a.txt", Odd { count: Some(MAX_ENTRIES as u16 + 1), ..Odd::default() }),
            ("folder with nonzero size", b"dir/", Odd::default()),
            ("invalid utf8 name", b"\xff\xfe.txt", Odd::default()),
            ("eocd trailing bytes", b"a.txt", Odd { trailing: b"tail", ..Odd::default() }),
        ];
        for (label, name, odd) in cases {
            assert!(read_zip(&mut io::Cursor::new(craft_zip(name, b"hi", odd))).is_none(), "expected rejection for {label}");
        }

        // Duplicate-after-sanitization: "clip" and ".." both sanitize to "clip".
        let from = Dir::new();
        let dup = made_up(&from, &["clip", ".."]);
        assert!(read_zip(&mut File::open(&dup).unwrap()).is_none());
    }

    #[test]
    fn write_zip_enforces_cumulative_max_bytes_and_state_of_follows_top_symlinks() {
        let dir = Dir::new();
        let a = dir.0.join("a.bin");
        let b = dir.0.join("b.bin");
        File::create(&a).unwrap().set_len(80_000_000).unwrap();
        File::create(&b).unwrap().set_len(80_000_000).unwrap();
        let entries = vec![
            (Entry { name: "a.bin".into(), folder: false, size: 70_000_000 }, a),
            (Entry { name: "b.bin".into(), folder: false, size: 70_000_000 }, b),
        ];
        let out = dir.0.join("too-big.zip");
        assert!(write_zip(&out, &entries).is_err(), "cumulative size > MAX_BYTES must fail");

        #[cfg(unix)]
        {
            let target = dir.put("target.txt", b"v1");
            let link = dir.0.join("link.txt");
            std::os::unix::fs::symlink(&target, &link).unwrap();
            let before = state_of(std::slice::from_ref(&link)).unwrap();
            assert_eq!(before[0].1, 2);
            fs::write(&target, b"version-two").unwrap();
            let after = state_of(&[link]).unwrap();
            assert_eq!(after[0].1, 11);
            assert_ne!(before, after, "top-level symlink must reflect target file changes");
        }
    }
}
