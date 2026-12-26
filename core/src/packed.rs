//! What goes to another device, in the form it can take (docs/design/protocol.md, "Packed
//! bodies" and "A small file with its clip"): a text packed with DEFLATE takes a third of the
//! bytes, and a small file that comes along needn't be asked for.

use flate2::{read::DeflateDecoder, write::DeflateEncoder, Compress, Compression, FlushCompress, Status};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// What a device can take, said with every request and answer.
pub(crate) const ACCEPT: &str = "x-tailclip-accept";
/// Says that this body is packed.
pub(crate) const ENCODING: &str = "x-tailclip-encoding";
pub(crate) const DEFLATE: &str = "deflate";
/// How many bytes of a file follow the JSON in this body.
pub(crate) const FILE: &str = "x-tailclip-file";
/// The largest file that goes along with its clip.
pub const MAX_ALONG: u64 = 1_000_000;
/// Below this, there is nothing to gain: it all fits into one or two packets.
const WORTH_IT: usize = 2_000;
/// Keeps up with a good Wi-Fi. The default takes three times as long to save another tenth.
const EFFORT: Compression = Compression::new(2);

/// What a device said in `ACCEPT`.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct Accepts {
    pub deflate: bool,
    /// The largest file it takes along with a clip.
    pub file: u64,
}

impl Accepts {
    pub fn read(value: Option<&str>) -> Self {
        let mut all = Self::default();
        for word in value.unwrap_or_default().split(',').map(str::trim) {
            all.deflate |= word.eq_ignore_ascii_case(DEFLATE);
            if let Some(most) = word.strip_prefix("file=").and_then(|n| n.parse().ok()) {
                all.file = most;
            }
        }
        all
    }
}

/// `json` packed, if that is worth it.
pub(crate) fn pack(json: &[u8]) -> Option<Vec<u8>> {
    if json.len() < WORTH_IT {
        return None;
    }
    let mut out = packer(Vec::with_capacity(json.len() / 2));
    out.write_all(json).ok()?;
    out.finish().ok().filter(|p| p.len() < json.len())
}

/// What a packed body holds; None if that is more than `limit`. Never keeps more than that.
pub(crate) fn unpack(body: impl Read, limit: usize) -> io::Result<Option<Vec<u8>>> {
    let mut all = Vec::new();
    unpacker(body).take(limit as u64 + 1).read_to_end(&mut all)?;
    Ok(Some(all).filter(|a| a.len() <= limit))
}

pub(crate) fn packer<W: Write>(to: W) -> DeflateEncoder<W> {
    DeflateEncoder::new(to, EFFORT)
}

/// Packs a file on its way `to` another device, except where packing would only hold it up: then
/// it goes into blocks that DEFLATE leaves as they are. Whoever unpacks it needn't know.
pub(crate) fn pack_file(from: impl Read, to: impl Write) -> io::Result<()> {
    let mut choice = Choice::default();
    pack_by(|read, sent, busy, waited| choice.after(read, sent, busy, waited), from, to)
}

/// `stores` says after each piece whether the next one is stored, see `Choice::after`.
fn pack_by(mut stores: impl FnMut(u64, u64, Duration, Duration) -> bool, mut from: impl Read, to: impl Write) -> io::Result<()> {
    let mut out = Waiting { to, bytes: 0, waited: Duration::ZERO };
    let (mut flow, mut storing, mut piece) = (Compress::new(EFFORT, false), false, vec![0; AT_ONCE]);
    loop {
        let start = Instant::now();
        (out.bytes, out.waited) = (0, Duration::ZERO);
        let n = match from.read(&mut piece) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            n => n?,
        };
        match (n, storing) {
            (0, true) => return store(&[], &mut out),
            (0, false) => return squeeze(&mut flow, &[], FlushCompress::Finish, &mut out),
            (_, true) => store(&piece[..n], &mut out)?,
            (_, false) => squeeze(&mut flow, &piece[..n], FlushCompress::None, &mut out)?,
        }
        let was_storing = storing;
        storing = stores(n as u64, out.bytes, start.elapsed().saturating_sub(out.waited), out.waited);
        if storing && !was_storing {
            // Everything so far, up to a whole byte. What is stored passes by the packer, so
            // that has to start afresh after it.
            squeeze(&mut flow, &[], FlushCompress::Sync, &mut out)?;
            flow.reset();
        }
    }
}

/// How much of a file is read at a time.
const AT_ONCE: usize = 256 * 1024;

fn squeeze(flow: &mut Compress, mut from: &[u8], flush: FlushCompress, out: &mut impl Write) -> io::Result<()> {
    let mut room = [0; 32 * 1024];
    loop {
        let (read, made) = (flow.total_in(), flow.total_out());
        let status = flow.compress(from, &mut room, flush).map_err(io::Error::other)?;
        from = &from[(flow.total_in() - read) as usize..];
        let made = (flow.total_out() - made) as usize;
        if made > 0 {
            out.write_all(&room[..made])?;
        }
        let done = match flush {
            FlushCompress::Finish => status == Status::StreamEnd,
            // The packer can stop at the end of a block, with more still in it. Only once it has
            // nothing left to say does it make an empty one.
            FlushCompress::Sync => made == 0 || room[..made] == EMPTY,
            _ => from.is_empty() && made < room.len(),
        };
        if done {
            return Ok(());
        }
    }
}

/// A stored block without anything in it, and not the last.
const EMPTY: [u8; 5] = [0, 0, 0, 0xff, 0xff];

/// Stored blocks, to start at a whole byte: one without anything in it is the last.
fn store(data: &[u8], out: &mut impl Write) -> io::Result<()> {
    let block = |data: &[u8], last: bool| {
        let size = data.len() as u16;
        [&[last as u8][..], &size.to_le_bytes(), &(!size).to_le_bytes(), data].concat()
    };
    if data.is_empty() {
        return out.write_all(&block(data, true));
    }
    data.chunks(u16::MAX.into()).try_for_each(|d| out.write_all(&block(d, false)))
}

/// Notes how much is written, and how long that takes.
struct Waiting<W> {
    to: W,
    bytes: u64,
    waited: Duration,
}

impl<W: Write> Write for Waiting<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let start = Instant::now();
        let n = self.to.write(buf)?;
        self.waited += start.elapsed();
        self.bytes += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.to.flush()
    }
}

/// Whether the next piece of a file is packed or stored (docs/design/protocol.md, "Packed
/// bodies"). Goes by how long things took, so it does what is faster on this computer, to that
/// device, right now, and packs if it makes little difference.
struct Choice {
    storing: bool,
    /// Since it was decided last.
    read: u64,
    sent: u64,
    busy: Duration,
    waited: Duration,
    /// How many bytes were packed in a second when that didn't have to wait.
    rate: f64,
    /// How much must have been sent without a wait before storing is tried.
    trial: u64,
}

/// What buffers may take in on the way, however slow the connection behind them is.
const SWALLOWED: u64 = 8_000_000;
/// How long storing is watched before it is judged, again and again.
const WATCH: Duration = Duration::from_millis(100);

impl Default for Choice {
    fn default() -> Self {
        Self { storing: false, read: 0, sent: 0, busy: Duration::ZERO, waited: Duration::ZERO, rate: 0.0, trial: SWALLOWED }
    }
}

impl Choice {
    /// `read` bytes of the file became `sent`, which took `busy`, and the connection didn't take
    /// them for as long as `waited`. Returns whether to store the next piece.
    fn after(&mut self, read: u64, sent: u64, busy: Duration, waited: Duration) -> bool {
        self.read += read;
        self.sent += sent;
        self.busy += busy;
        self.waited += waited;
        if self.storing {
            let took = self.busy + self.waited;
            if took < WATCH {
                return true;
            }
            // Only worth its bytes if it is a good deal faster.
            self.storing = self.read as f64 / took.as_secs_f64() >= 1.25 * self.rate;
        } else if self.waited * 8 <= self.busy {
            if self.sent < self.trial {
                return false;
            }
            // The connection would take more. Whether it takes it all is only known by trying.
            self.rate = self.read as f64 / self.busy.as_secs_f64();
            self.storing = true;
            // Trying costs something on a connection that isn't that fast, so ever more rarely.
            self.trial *= 2;
        }
        (self.read, self.sent, self.busy, self.waited) = (0, 0, Duration::ZERO, Duration::ZERO);
        self.storing
    }
}

/// Reads what a file of `size` bytes can take up packed, and fails if there is more: empty blocks
/// unpack to nothing, and could go on for ever.
pub(crate) struct NoMore<R>(io::Take<R>);

impl<R: Read> NoMore<R> {
    pub fn than(size: u64, from: R) -> Self {
        Self(from.take(size.saturating_add(size / 8 + 64 * 1024)))
    }
}

impl<R: Read> Read for NoMore<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.0.limit() == 0 && !buf.is_empty() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "it goes on for too long"));
        }
        self.0.read(buf)
    }
}

pub(crate) fn unpacker<R: Read>(from: R) -> DeflateDecoder<R> {
    DeflateDecoder::new(from)
}

/// Whether what comes after the first `from` of a file's `size` bytes is worth packing, going by
/// four pieces of it: a photo or a film isn't.
pub(crate) fn shrinks(file: &mut File, from: u64, size: u64) -> io::Result<bool> {
    const PIECE: u64 = 16 * 1024;
    let rest = size.saturating_sub(from);
    if rest < WORTH_IT as u64 {
        return Ok(false);
    }
    let (mut read, mut packed) = (0, packer(Counted(0)));
    for i in 0..4 {
        let at = if rest <= 4 * PIECE { i * PIECE } else { i * (rest - PIECE) / 3 };
        file.seek(SeekFrom::Start(from + at))?;
        read += io::copy(&mut file.take(PIECE), &mut packed)?;
    }
    Ok(packed.finish()?.0 * 10 < read * 8)
}

/// Only counts what is written.
struct Counted(u64);

impl Write for Counted {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0 += buf.len() as u64;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A clip for one device or several. Each other form of it is made once, and only if one of them
/// can take it.
pub(crate) struct Outgoing {
    plain: Vec<u8>,
    packed: OnceLock<Option<Vec<u8>>>,
    /// The clip's image or file, if it may go along, and its size.
    file: Option<(PathBuf, u64)>,
    with_file: OnceLock<Option<Vec<u8>>>,
}

/// One form of a clip.
#[derive(Clone, Copy)]
pub(crate) struct Form<'a> {
    pub body: &'a [u8],
    pub packed: bool,
    /// How many bytes of a file are at the end.
    pub file: usize,
}

impl Outgoing {
    pub fn new(json: Vec<u8>, file: Option<(PathBuf, u64)>) -> Self {
        Self { plain: json, packed: OnceLock::new(), file, with_file: OnceLock::new() }
    }

    pub fn plain(&self) -> Form<'_> {
        Form { body: &self.plain, packed: false, file: 0 }
    }

    /// How much longer than a short text it may take to get there.
    pub fn time(&self) -> Duration {
        crate::on_its_way(self.plain.len())
    }

    /// Whether it may take long enough for a device to fall asleep over it.
    pub fn takes_long(&self) -> bool {
        self.file.is_some() || !self.time().is_zero()
    }

    /// The form that serves a device best.
    pub fn best(&self, can: Accepts) -> Form<'_> {
        if let Some((path, size)) = self.file.as_ref().filter(|f| f.1 <= can.file) {
            if let Some(body) = self.with_file.get_or_init(|| join(&self.plain, path, *size)) {
                return Form { body, packed: false, file: *size as usize };
            }
        }
        match if can.deflate { self.packed.get_or_init(|| pack(&self.plain)) } else { &None } {
            Some(body) => Form { body, packed: true, file: 0 },
            None => self.plain(),
        }
    }
}

/// The JSON and the file after it. None if the file isn't as long any more: it was changed.
fn join(json: &[u8], path: &Path, size: u64) -> Option<Vec<u8>> {
    let mut all = Vec::with_capacity(json.len() + size as usize);
    all.extend_from_slice(json);
    File::open(path).ok()?.take(size + 1).read_to_end(&mut all).ok().filter(|n| *n as u64 == size)?;
    Some(all)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_packed_comes_out_as_it_was() {
        let text = "the same words again and again, ".repeat(1_000).into_bytes();
        let packed = pack(&text).unwrap();
        assert!(packed.len() < text.len() / 20, "{}", packed.len());
        assert_eq!(unpack(&packed[..], text.len()).unwrap(), Some(text.clone()));
        assert_eq!(unpack(&packed[..], text.len() - 1).unwrap(), None, "one byte too many");
        assert!(unpack(&packed[..packed.len() / 2], text.len()).is_err(), "cut off");
        assert!(unpack(&b"\xffnot packed at all"[..], text.len()).is_err());
        // Raw, as other systems pack it: a stored block, without the wrapper of zlib or gzip.
        assert_eq!(unpack(&b"\x01\x02\x00\xfd\xffhi"[..], 10).unwrap(), Some(b"hi".to_vec()));

        assert_eq!(pack(&text[..WORTH_IT - 1]), None);
        assert_eq!(pack(&noise(5_000)), None, "it wouldn't get shorter");
    }

    /// The same bytes in the tests of all three engines: packed, nothing, stored, and packed again
    /// from scratch. The last block is empty.
    const MIXED: &str = "4a54c8c9cc4b55c84f534854c8c94fd70151c8025c00000000ffff001000efff73746f7265642061732069742069730a4a54c8c9cc4b55c84f534854c8c94fd70151c8025c00000000ffff010000ffff";

    #[test]
    fn packed_and_stored_blocks_take_turns() {
        let text = "a line of a log, a line of a log\n";
        assert_eq!(unpack(&hex::decode(MIXED).unwrap()[..], 1_000).unwrap().unwrap(), [text, "stored as it is\n", text].concat().as_bytes());

        let data = [&"line after line of a log\n".repeat(60_000).into_bytes()[..], &noise(1_500_000)].concat();
        // Changes at every piece, never, at once, and in between.
        for (way, turns) in [vec![true, false], vec![false], vec![true], vec![false, false, true, true, true]].iter().enumerate() {
            for size in [0, 1, AT_ONCE - 1, AT_ONCE, AT_ONCE + 1, data.len()] {
                let (mut out, mut turn) = (Vec::new(), turns.iter().cycle());
                pack_by(|_, _, _, _| *turn.next().unwrap(), &data[..size], &mut out).unwrap();
                assert!(out.len() <= size + size / 8 + 64 * 1024, "{way}, {size}: {}", out.len());
                assert!(unpack(&out[..], size).unwrap().as_deref() == Some(&data[..size]), "{way}, {size}");
                assert!(unpack(&out[..out.len() - 1], size).is_err(), "{way}, {size}: has an end");
            }
        }
    }

    #[test]
    fn nothing_is_left_in_the_packer_when_storing_begins() {
        let data: Vec<u8> = noise(70_000).iter().map(|b| b % 16).collect();
        // The packer is through with a block of its own after some 67 kB of this.
        for size in (66_000..69_000).step_by(50) {
            let (mut flow, mut out) = (Compress::new(EFFORT, false), Vec::new());
            squeeze(&mut flow, &data[..size], FlushCompress::None, &mut out).unwrap();
            squeeze(&mut flow, &[], FlushCompress::Sync, &mut out).unwrap();
            store(&[], &mut out).unwrap();
            assert!(unpack(&out[..], size).ok().flatten().as_deref() == Some(&data[..size]), "{size}");
        }
    }

    /// Sends a file over a connection that takes `link` MB/s, and `buffer` MB at once, with a packer
    /// that does `pack` MB/s and makes a third of it. Returns the seconds and MB that took, and how
    /// often it changed its mind.
    fn sent_over(link: f64, buffer: f64, pack: f64, size: f64) -> (f64, f64, u32) {
        let (mut choice, mut storing, mut turns) = (Choice::default(), false, 0);
        let (mut time, mut sent, mut waiting, mut left) = (0.0, 0.0, 0.0f64, size);
        while left > 0.0 {
            let read = 0.25;
            let (busy, out) = if storing { (read / 3_000.0, read) } else { (read / pack, read / 3.0) };
            waiting = (waiting - link * busy).max(0.0) + out;
            let waited = (waiting - buffer).max(0.0) / link;
            waiting -= waited * link;
            (time, sent, left) = (time + busy + waited, sent + out, left - read);
            let next = choice.after((read * 1e6) as u64, (out * 1e6) as u64, Duration::from_secs_f64(busy), Duration::from_secs_f64(waited));
            turns += (next != storing) as u32;
            storing = next;
        }
        (time + waiting / link, sent, turns)
    }

    #[test]
    fn a_file_is_packed_unless_that_holds_it_up() {
        for buffer in [0.2, 4.0] {
            for pack in [30.0, 90.0] {
                let packed = |link: f64, size: f64| size / 3.0 / link;
                for link in [0.5, 2.5, 0.8 * pack / 3.0] {
                    let (time, sent, _) = sent_over(link, buffer, pack, 400.0);
                    assert!(sent < 1.05 * 400.0 / 3.0 && time < 1.06 * packed(link, 400.0), "{buffer} {pack} {link}: {time} s, {sent} MB");
                }
                // Between the two, it makes little difference, but trying mustn't cost much, or go on.
                for part in [0.4, 0.6, 0.8, 1.0, 1.2] {
                    let (time, sent, turns) = sent_over(part * pack, buffer, pack, 400.0);
                    assert!(turns <= 10 && time < 1.07 * 400.0 / pack, "{buffer} {pack} {part}: {time} s, {sent} MB, {turns} turns");
                }
                let (time, _, turns) = sent_over(1_000.0, buffer, pack, 400.0);
                assert!(turns == 1 && time < 0.25 * 400.0 / pack, "{buffer} {pack}: {time} s, {turns} turns");
            }
        }
        // Nothing is tried with a file that soon is through.
        assert_eq!(sent_over(1_000.0, 4.0, 60.0, 20.0).2, 0);
    }

    #[test]
    fn little_that_unpacks_to_a_lot_is_stopped_at_the_limit() {
        // A gigabyte of nothing, in a megabyte.
        let mut out = packer(Vec::new());
        io::copy(&mut io::repeat(0).take(1 << 30), &mut out).unwrap();
        let bomb = out.finish().unwrap();
        // How much of it was read tells how much was unpacked.
        let mut left = &bomb[..];
        assert_eq!(unpack(&mut left, 1 << 20).unwrap(), None);
        assert!(bomb.len() - left.len() < bomb.len() / 10, "{} of {} read", bomb.len() - left.len(), bomb.len());
    }

    #[test]
    fn only_files_that_shrink_are_packed() {
        let path = std::env::temp_dir().join(format!("tailclip-test-{}", uuid::Uuid::new_v4()));
        let shrinks = |data: &[u8], from: u64| {
            std::fs::write(&path, data).unwrap();
            super::shrinks(&mut File::open(&path).unwrap(), from, data.len() as u64).unwrap()
        };
        let text = b"line after line of a log\n".repeat(20_000);
        assert!(shrinks(&text, 0) && shrinks(&text[..3_000], 0) && shrinks(&text, 450_000));
        assert!(!shrinks(&text[..1_000], 0) && !shrinks(&text, text.len() as u64 - 100));
        let film = noise(500_000);
        assert!(!shrinks(&film, 0) && !shrinks(&film[..3_000], 0));
        // A little text in front of a film, and what is left of the two.
        let both = [&text[..], &noise(1_500_000)].concat();
        assert!(!shrinks(&both, text.len() as u64));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn what_a_device_accepts() {
        let read = |v: &str| (Accepts::read(Some(v)).deflate, Accepts::read(Some(v)).file);
        assert_eq!(Accepts::read(None), Accepts::default());
        for (said, can) in [("", (false, 0)), ("deflate", (true, 0)), ("br, Deflate", (true, 0)), ("deflate64", (false, 0)), ("deflate, file=1000000", (true, 1_000_000)),
                            ("file=5,later=1", (false, 5)), ("file=", (false, 0)), ("file=-1, deflate", (true, 0)), ("file=99999999999999999999", (false, 0))] {
            assert_eq!(read(said), can, "{said}");
        }
    }

    fn noise(n: usize) -> Vec<u8> {
        let mut x = 1u64;
        (0..n)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x as u8
            })
            .collect()
    }
}
