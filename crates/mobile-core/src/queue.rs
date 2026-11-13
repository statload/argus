//! The durable event queue: oldest-first, upsert by event id, TTL, size cap with drop priority.
//!
//! Semantics are those of the SDK's spools (`Spool` in sdk-core `adapters.ts`; `MemorySpool`,
//! `planPrune`). Storage is one append-only log file (ADR 0009):
//!
//! ```text
//! file   = "ARGUSQ1\n" frame*
//! frame  = len:u32le crc32:u32le payload[len]          crc32 covers the payload
//! PUT    = 0x01 seq:u64 priority:u8 bytes:u64 created_at:f64 expires_at:f64
//!               kind_len:u8 kind id_len:u16 id event_json...
//! DELETE = 0x02 seq:u64*
//! ```
//!
//! A record keeps the `seq` of its first PUT, so putting the same id again replaces the content in
//! place in the queue order. Recovery reads frames until the first one that is short or fails its
//! checksum and truncates the file there: a process kill in the middle of an append loses that
//! append only. Dead frames are reclaimed by rewriting the live ones into a new file that replaces
//! the log with an atomic rename.
#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashMap};
use std::fs::{File, OpenOptions};
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use crate::fit::PRIORITY_ERROR;

const MAGIC: &[u8; 8] = b"ARGUSQ1\n";
const FRAME_HEADER: u64 = 8;
const TYPE_PUT: u8 = 1;
const TYPE_DELETE: u8 = 2;
/// A crash event is at most 512 KiB; anything larger than this is not a frame this code wrote.
const MAX_PAYLOAD: u32 = 1024 * 1024;
/// Compaction is not worth an fsync + rename below this much reclaimable space.
const MIN_COMPACT_BYTES: u64 = 64 * 1024;

const fn crc_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 { 0xedb8_8320 ^ (c >> 1) } else { c >> 1 };
            k += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
}

static CRC_TABLE: [u32; 256] = crc_table();

/// CRC-32 (IEEE 802.3), as in zlib.
pub fn crc32(data: &[u8]) -> u32 {
    let mut c = 0xffff_ffffu32;
    for b in data {
        c = CRC_TABLE[((c ^ u32::from(*b)) & 0xff) as usize] ^ (c >> 8);
    }
    c ^ 0xffff_ffff
}

/// One spooled event (`SpoolRecord`). `event_json` is already scrubbed and size-limited.
#[derive(Clone, Debug, PartialEq)]
pub struct Record {
    /// = `event.event_id`. Putting the same id twice overwrites.
    pub id: String,
    pub kind: String,
    pub priority: u8,
    /// Serialized size of the event in UTF-8 bytes, as accounted by the SDK.
    pub bytes: u64,
    /// Wall-clock ms when the record was spooled.
    pub created_at: f64,
    /// Wall-clock ms after which the record must be pruned.
    pub expires_at: f64,
    pub event_json: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PruneResult {
    pub expired: u64,
    /// Evicted for capacity, per priority class.
    pub evicted: [u64; 4],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncPolicy {
    /// fsync after appending an error or a crash (the default): those are rare and must survive.
    Errors,
    /// fsync after every append.
    Always,
    /// Never fsync an append. Data still survives a process kill (it is in the page cache).
    Never,
}

enum Body {
    Memory(String),
    /// Frame payload position in the log; the event JSON starts `event_at` bytes into the payload.
    File {
        payload_at: u64,
        payload_len: u32,
        event_at: u32,
    },
}

struct Entry {
    id: String,
    kind: String,
    priority: u8,
    bytes: u64,
    created_at: f64,
    expires_at: f64,
    body: Body,
}

impl Entry {
    fn frame_bytes(&self) -> u64 {
        match self.body {
            Body::Memory(_) => 0,
            Body::File { payload_len, .. } => FRAME_HEADER + u64::from(payload_len),
        }
    }
}

struct Log {
    path: PathBuf,
    /// Append handle; holds the advisory lock for as long as the queue is open.
    writer: File,
    reader: File,
    len: u64,
    sync: SyncPolicy,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StoreStats {
    /// Records dropped because their stored frame was unreadable.
    pub corrupt_dropped: u64,
    /// Bytes cut from the end of the log at open (a torn append).
    pub recovered_tail_bytes: u64,
    pub compactions: u64,
    pub file_bytes: u64,
}

pub struct Queue {
    entries: BTreeMap<u64, Entry>,
    by_id: HashMap<String, u64>,
    next_seq: u64,
    bytes: u64,
    live_frame_bytes: u64,
    log: Option<Log>,
    stats: StoreStats,
}

fn busy() -> io::Error {
    io::Error::new(io::ErrorKind::WouldBlock, "queue file is locked by another handle")
}

fn encode_put(seq: u64, r: &Record) -> io::Result<(Vec<u8>, u32)> {
    let invalid = |m: &'static str| io::Error::new(io::ErrorKind::InvalidInput, m);
    let kind_len = u8::try_from(r.kind.len()).map_err(|_| invalid("kind too long"))?;
    let id_len = u16::try_from(r.id.len()).map_err(|_| invalid("id too long"))?;
    let head = 1 + 8 + 1 + 8 + 8 + 8 + 1 + r.kind.len() + 2 + r.id.len();
    let total = head + r.event_json.len();
    if total > MAX_PAYLOAD as usize {
        return Err(invalid("record too large"));
    }
    let mut frame = Vec::with_capacity(FRAME_HEADER as usize + total);
    frame.extend_from_slice(&(total as u32).to_le_bytes());
    frame.extend_from_slice(&[0; 4]);
    frame.push(TYPE_PUT);
    frame.extend_from_slice(&seq.to_le_bytes());
    frame.push(r.priority);
    frame.extend_from_slice(&r.bytes.to_le_bytes());
    frame.extend_from_slice(&r.created_at.to_le_bytes());
    frame.extend_from_slice(&r.expires_at.to_le_bytes());
    frame.push(kind_len);
    frame.extend_from_slice(r.kind.as_bytes());
    frame.extend_from_slice(&id_len.to_le_bytes());
    frame.extend_from_slice(r.id.as_bytes());
    frame.extend_from_slice(r.event_json.as_bytes());
    let crc = crc32(&frame[FRAME_HEADER as usize..]);
    frame[4..8].copy_from_slice(&crc.to_le_bytes());
    Ok((frame, head as u32))
}

fn encode_delete(seqs: &[u64]) -> Vec<u8> {
    let total = 1 + seqs.len() * 8;
    let mut frame = Vec::with_capacity(FRAME_HEADER as usize + total);
    frame.extend_from_slice(&(total as u32).to_le_bytes());
    frame.extend_from_slice(&[0; 4]);
    frame.push(TYPE_DELETE);
    for s in seqs {
        frame.extend_from_slice(&s.to_le_bytes());
    }
    let crc = crc32(&frame[FRAME_HEADER as usize..]);
    frame[4..8].copy_from_slice(&crc.to_le_bytes());
    frame
}

/// Little-endian field reader over a frame payload.
struct Fields<'a> {
    b: &'a [u8],
    pos: usize,
}

impl<'a> Fields<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let part = self.b.get(self.pos..self.pos.checked_add(n)?)?;
        self.pos += n;
        Some(part)
    }
    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }
    fn u16(&mut self) -> Option<u16> {
        self.take(2).and_then(|b| b.try_into().ok()).map(u16::from_le_bytes)
    }
    fn u64(&mut self) -> Option<u64> {
        self.take(8).and_then(|b| b.try_into().ok()).map(u64::from_le_bytes)
    }
    fn f64(&mut self) -> Option<f64> {
        self.take(8).and_then(|b| b.try_into().ok()).map(f64::from_le_bytes)
    }
    fn str(&mut self, n: usize) -> Option<&'a str> {
        self.take(n).and_then(|b| std::str::from_utf8(b).ok())
    }
}

struct PutHeader {
    seq: u64,
    priority: u8,
    bytes: u64,
    created_at: f64,
    expires_at: f64,
    kind: String,
    id: String,
    event_at: u32,
}

/// Decodes the fixed part of a PUT payload (after the type byte was checked).
fn decode_put(payload: &[u8]) -> Option<PutHeader> {
    let mut f = Fields { b: payload, pos: 1 };
    let seq = f.u64()?;
    let priority = f.u8()?;
    let bytes = f.u64()?;
    let created_at = f.f64()?;
    let expires_at = f.f64()?;
    let kind_len = f.u8()?;
    let kind = f.str(usize::from(kind_len))?.to_owned();
    let id_len = f.u16()?;
    let id = f.str(usize::from(id_len))?.to_owned();
    if priority > 3 || !created_at.is_finite() || !expires_at.is_finite() || std::str::from_utf8(&payload[f.pos..]).is_err() {
        return None;
    }
    Some(PutHeader { seq, priority, bytes, created_at, expires_at, kind, id, event_at: f.pos as u32 })
}

impl Queue {
    /// Non-durable queue: tests, and the fallback when the log cannot be opened.
    pub fn in_memory() -> Self {
        Queue { entries: BTreeMap::new(), by_id: HashMap::new(), next_seq: 1, bytes: 0, live_frame_bytes: 0, log: None, stats: StoreStats::default() }
    }

    /// Opens (creating if needed) the log at `path` and replays it. Fails with `WouldBlock` when
    /// another handle — in this or another process — has it open.
    pub fn open(path: &Path, sync: SyncPolicy) -> io::Result<Self> {
        // A compaction that died before its rename leaves this behind; the log itself is intact.
        let _ = std::fs::remove_file(compact_path(path));
        let writer = OpenOptions::new().read(true).append(true).create(true).open(path)?;
        writer.try_lock().map_err(|_| busy())?;
        let mut q = Queue::in_memory();
        let mut len = writer.metadata()?.len();
        let mut valid = 0u64;
        if len >= MAGIC.len() as u64 {
            let mut reader = BufReader::new(File::open(path)?);
            let mut magic = [0u8; 8];
            reader.read_exact(&mut magic)?;
            if &magic == MAGIC {
                valid = q.replay(&mut reader, len)?;
            }
        }
        if valid == 0 {
            // New file, or not a log this version wrote: start over.
            q = Queue::in_memory();
            writer.set_len(0)?;
            (&writer).write_all(MAGIC)?;
            writer.sync_all()?;
            if len > 0 {
                q.stats.recovered_tail_bytes = len;
            }
            len = MAGIC.len() as u64;
        } else if valid < len {
            writer.set_len(valid)?;
            q.stats.recovered_tail_bytes = len - valid;
            len = valid;
        }
        q.log = Some(Log { path: path.to_owned(), writer, reader: File::open(path)?, len, sync });
        q.stats.file_bytes = len;
        Ok(q)
    }

    /// Applies every intact frame; returns the offset just past the last one.
    fn replay(&mut self, reader: &mut impl Read, file_len: u64) -> io::Result<u64> {
        let mut offset = MAGIC.len() as u64;
        let mut payload = Vec::new();
        loop {
            let mut header = [0u8; 8];
            if file_len - offset < FRAME_HEADER || reader.read_exact(&mut header).is_err() {
                return Ok(offset);
            }
            let len = u32::from_le_bytes([header[0], header[1], header[2], header[3]]);
            let crc = u32::from_le_bytes([header[4], header[5], header[6], header[7]]);
            if len == 0 || len > MAX_PAYLOAD || u64::from(len) > file_len - offset - FRAME_HEADER {
                return Ok(offset);
            }
            payload.resize(len as usize, 0);
            if reader.read_exact(&mut payload).is_err() || crc32(&payload) != crc {
                return Ok(offset);
            }
            let payload_at = offset + FRAME_HEADER;
            match payload[0] {
                TYPE_PUT => {
                    let Some(h) = decode_put(&payload) else {
                        return Ok(offset);
                    };
                    let body = Body::File { payload_at, payload_len: len, event_at: h.event_at };
                    self.insert(
                        h.seq,
                        Entry { id: h.id, kind: h.kind, priority: h.priority, bytes: h.bytes, created_at: h.created_at, expires_at: h.expires_at, body },
                    );
                }
                TYPE_DELETE => {
                    if (len - 1) % 8 != 0 {
                        return Ok(offset);
                    }
                    for seq in payload[1..].as_chunks::<8>().0 {
                        self.forget(u64::from_le_bytes(*seq));
                    }
                }
                _ => return Ok(offset),
            }
            offset = payload_at + u64::from(len);
        }
    }

    fn insert(&mut self, seq: u64, entry: Entry) {
        self.forget(seq);
        // One record per id, whatever the log says.
        if let Some(other) = self.by_id.get(&entry.id).copied() {
            self.forget(other);
        }
        self.bytes += entry.bytes;
        self.live_frame_bytes += entry.frame_bytes();
        self.by_id.insert(entry.id.clone(), seq);
        self.entries.insert(seq, entry);
        self.next_seq = self.next_seq.max(seq.saturating_add(1));
    }

    fn forget(&mut self, seq: u64) -> bool {
        match self.entries.remove(&seq) {
            None => false,
            Some(old) => {
                self.bytes -= old.bytes;
                self.live_frame_bytes -= old.frame_bytes();
                self.by_id.remove(&old.id);
                true
            }
        }
    }

    fn append(&mut self, frames: &[u8], sync: bool) -> io::Result<u64> {
        let Some(log) = self.log.as_mut() else {
            return Ok(0);
        };
        let at = log.len;
        if let Err(e) = log.writer.write_all(frames) {
            // A short write would poison every later append; cut it off again.
            let _ = log.writer.set_len(at);
            return Err(e);
        }
        log.len += frames.len() as u64;
        self.stats.file_bytes = log.len;
        if sync {
            let _ = log.writer.sync_data();
        }
        Ok(at)
    }

    /// Inserts or overwrites. A record whose id is already queued keeps its position.
    pub fn put(&mut self, records: Vec<Record>) -> io::Result<()> {
        if records.is_empty() {
            return Ok(());
        }
        let durable = self.log.is_some();
        let mut frames = Vec::new();
        let mut planned: Vec<(u64, Record, u64, u32, u32)> = Vec::with_capacity(records.len());
        let mut assigned: HashMap<String, u64> = HashMap::new();
        let mut next = self.next_seq;
        let mut sync_errors = false;
        for r in records {
            if r.priority > 3 || !r.created_at.is_finite() || !r.expires_at.is_finite() {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid record"));
            }
            let seq = match self.by_id.get(&r.id).or_else(|| assigned.get(&r.id)) {
                Some(seq) => *seq,
                None => {
                    next += 1;
                    next - 1
                }
            };
            assigned.insert(r.id.clone(), seq);
            sync_errors |= r.priority >= PRIORITY_ERROR;
            let (at, payload_len, event_at) = if durable {
                let (frame, event_at) = encode_put(seq, &r)?;
                let at = frames.len() as u64;
                let payload_len = (frame.len() as u64 - FRAME_HEADER) as u32;
                frames.extend_from_slice(&frame);
                (at, payload_len, event_at)
            } else {
                (0, 0, 0)
            };
            planned.push((seq, r, at, payload_len, event_at));
        }
        let sync = match self.log.as_ref().map(|l| l.sync) {
            Some(SyncPolicy::Always) => true,
            Some(SyncPolicy::Errors) => sync_errors,
            _ => false,
        };
        // The index changes only after the bytes were handed to the OS.
        let base = self.append(&frames, sync)?;
        for (seq, r, at, payload_len, event_at) in planned {
            let body = if durable { Body::File { payload_at: base + at + FRAME_HEADER, payload_len, event_at } } else { Body::Memory(r.event_json) };
            self.insert(seq, Entry { id: r.id, kind: r.kind, priority: r.priority, bytes: r.bytes, created_at: r.created_at, expires_at: r.expires_at, body });
        }
        self.maybe_compact();
        Ok(())
    }

    fn read_body(&mut self, seq: u64) -> io::Result<Option<String>> {
        let Some(entry) = self.entries.get(&seq) else {
            return Ok(None);
        };
        match &entry.body {
            Body::Memory(json) => Ok(Some(json.clone())),
            Body::File { payload_at, payload_len, event_at } => {
                let Some(log) = self.log.as_mut() else {
                    return Ok(None);
                };
                let mut frame = vec![0u8; (FRAME_HEADER + u64::from(*payload_len)) as usize];
                log.reader.seek(SeekFrom::Start(payload_at - FRAME_HEADER))?;
                log.reader.read_exact(&mut frame)?;
                let crc = u32::from_le_bytes([frame[4], frame[5], frame[6], frame[7]]);
                let payload = &frame[FRAME_HEADER as usize..];
                if crc32(payload) != crc {
                    return Ok(None);
                }
                Ok(std::str::from_utf8(&payload[*event_at as usize..]).ok().map(str::to_owned))
            }
        }
    }

    /// Oldest-first, without removing. Stops before exceeding either bound, but always returns at
    /// least one record when the queue is not empty.
    pub fn peek_batch(&mut self, max_events: usize, max_bytes: f64) -> io::Result<Vec<Record>> {
        let limit = max_events.max(1);
        let mut picked: Vec<u64> = Vec::new();
        let mut bytes = 0f64;
        for (seq, e) in &self.entries {
            if picked.len() >= limit || (!picked.is_empty() && bytes + e.bytes as f64 > max_bytes) {
                break;
            }
            picked.push(*seq);
            bytes += e.bytes as f64;
        }
        let mut out = Vec::with_capacity(picked.len());
        let mut corrupt = Vec::new();
        for seq in picked {
            match self.read_body(seq)? {
                Some(event_json) => {
                    let e = &self.entries[&seq];
                    out.push(Record {
                        id: e.id.clone(),
                        kind: e.kind.clone(),
                        priority: e.priority,
                        bytes: e.bytes,
                        created_at: e.created_at,
                        expires_at: e.expires_at,
                        event_json,
                    });
                }
                // An unreadable record can never be delivered; keeping it would block the head.
                None => corrupt.push(seq),
            }
        }
        if !corrupt.is_empty() {
            self.stats.corrupt_dropped += corrupt.len() as u64;
            self.remove_seqs(&corrupt)?;
        }
        Ok(out)
    }

    fn remove_seqs(&mut self, seqs: &[u64]) -> io::Result<()> {
        if seqs.is_empty() {
            return Ok(());
        }
        if self.log.is_some() {
            self.append(&encode_delete(seqs), false)?;
        }
        for seq in seqs {
            self.forget(*seq);
        }
        self.maybe_compact();
        Ok(())
    }

    /// Removes records by event id (`ack` and `delete` of the SDK's spool). Unknown ids are ignored.
    pub fn remove<S: AsRef<str>>(&mut self, ids: &[S]) -> io::Result<()> {
        let seqs: Vec<u64> = ids.iter().filter_map(|id| self.by_id.get(id.as_ref()).copied()).collect();
        self.remove_seqs(&seqs)
    }

    /// `(count, bytes)`.
    pub fn size(&self) -> (u64, u64) {
        (self.entries.len() as u64, self.bytes)
    }

    pub fn contains(&self, id: &str) -> bool {
        self.by_id.contains_key(id)
    }

    /// Event ids, oldest first.
    pub fn ids(&self) -> Vec<&str> {
        self.entries.values().map(|e| e.id.as_str()).collect()
    }

    pub fn is_durable(&self) -> bool {
        self.log.is_some()
    }

    pub fn stats(&self) -> StoreStats {
        self.stats
    }

    /// Removes expired records, then evicts lowest priority / oldest first until both bounds hold
    /// (`planPrune` in sdk-core `memory-spool.ts`).
    pub fn prune(&mut self, now: f64, max_bytes: f64, max_events: f64) -> io::Result<PruneResult> {
        let mut result = PruneResult::default();
        let mut gone: Vec<u64> = Vec::new();
        let mut live: Vec<(u8, u64, u64)> = Vec::new();
        let mut bytes = 0f64;
        for (seq, e) in &self.entries {
            if e.expires_at <= now {
                gone.push(*seq);
                result.expired += 1;
            } else {
                live.push((e.priority, *seq, e.bytes));
                bytes += e.bytes as f64;
            }
        }
        let mut count = live.len() as f64;
        if bytes > max_bytes || count > max_events {
            // Seq order is queue order, so this keeps oldest-first inside a priority class.
            live.sort();
            for (priority, seq, record_bytes) in live {
                if bytes <= max_bytes && count <= max_events {
                    break;
                }
                gone.push(seq);
                result.evicted[usize::from(priority.min(3))] += 1;
                bytes -= record_bytes as f64;
                count -= 1.0;
            }
        }
        self.remove_seqs(&gone)?;
        Ok(result)
    }

    fn maybe_compact(&mut self) {
        let Some(log) = self.log.as_ref() else {
            return;
        };
        let dead = log.len - MAGIC.len() as u64 - self.live_frame_bytes;
        if dead >= MIN_COMPACT_BYTES && dead >= self.live_frame_bytes {
            // Failing to compact costs disk space, never data: the old log stays in use.
            let _ = self.compact();
        }
    }

    /// Rewrites the live records into a new file and renames it over the log.
    pub fn compact(&mut self) -> io::Result<()> {
        let Some(log) = self.log.as_mut() else {
            return Ok(());
        };
        let tmp = compact_path(&log.path);
        let file = OpenOptions::new().read(true).append(true).create(true).truncate(false).open(&tmp)?;
        file.set_len(0)?;
        file.try_lock().map_err(|_| busy())?;
        let mut moved: Vec<(u64, u64)> = Vec::with_capacity(self.entries.len());
        let mut offset = MAGIC.len() as u64;
        {
            let mut out = BufWriter::new(&file);
            out.write_all(MAGIC)?;
            let mut frame = Vec::new();
            for (seq, e) in &self.entries {
                let Body::File { payload_at, payload_len, .. } = e.body else {
                    continue;
                };
                frame.resize((FRAME_HEADER + u64::from(payload_len)) as usize, 0);
                log.reader.seek(SeekFrom::Start(payload_at - FRAME_HEADER))?;
                log.reader.read_exact(&mut frame)?;
                out.write_all(&frame)?;
                moved.push((*seq, offset + FRAME_HEADER));
                offset += frame.len() as u64;
            }
            out.flush()?;
        }
        // The rename must not expose a file whose content is still only in the page cache.
        file.sync_all()?;
        std::fs::rename(&tmp, &log.path)?;
        if let Some(dir) = log.path.parent()
            && let Ok(d) = File::open(dir)
        {
            let _ = d.sync_all();
        }
        log.reader = File::open(&log.path)?;
        log.writer = file; // the old handle (and its lock) is released here
        log.len = offset;
        for (seq, at) in moved {
            if let Some(Entry { body: Body::File { payload_at, .. }, .. }) = self.entries.get_mut(&seq) {
                *payload_at = at;
            }
        }
        self.stats.compactions += 1;
        self.stats.file_bytes = offset;
        Ok(())
    }
}

fn compact_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".compact");
    PathBuf::from(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn rec(id: &str, priority: u8, bytes: u64, expires_at: f64) -> Record {
        Record {
            id: id.into(),
            kind: "domain".into(),
            priority,
            bytes,
            created_at: 1.0,
            expires_at,
            event_json: format!("{{\"event_id\":\"{id}\",\"pad\":\"{}\"}}", "x".repeat(bytes as usize)),
        }
    }

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("argus-core-queue-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("queue.log")
    }

    #[test]
    fn crc_matches_zlib() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
        assert_eq!(crc32(b""), 0);
    }

    fn exercise(mut q: Queue) -> Queue {
        q.put(vec![rec("a", 1, 10, 100.0), rec("b", 0, 20, 100.0), rec("c", 2, 30, 100.0)]).unwrap();
        assert_eq!(q.size(), (3, 60));
        // Upsert keeps the position.
        q.put(vec![rec("a", 1, 15, 100.0)]).unwrap();
        assert_eq!(q.ids(), ["a", "b", "c"]);
        assert_eq!(q.size(), (3, 65));
        let batch = q.peek_batch(10, 40.0).unwrap();
        assert_eq!(batch.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ["a", "b"]);
        assert_eq!(batch[0].bytes, 15);
        assert!(batch[0].event_json.contains(&"x".repeat(15)));
        // Always at least one, even when it alone exceeds the byte bound.
        assert_eq!(q.peek_batch(10, 1.0).unwrap().len(), 1);
        assert_eq!(q.peek_batch(1, 1e9).unwrap().len(), 1);
        q.remove(&["a", "zzz"]).unwrap();
        assert_eq!(q.ids(), ["b", "c"]);
        q
    }

    #[test]
    fn memory_queue_semantics() {
        exercise(Queue::in_memory());
    }

    #[test]
    fn durable_queue_survives_reopen() {
        let path = tmp("reopen");
        let q = exercise(Queue::open(&path, SyncPolicy::Errors).unwrap());
        assert!(q.is_durable());
        // One handle per file.
        assert_eq!(Queue::open(&path, SyncPolicy::Errors).err().map(|e| e.kind()), Some(io::ErrorKind::WouldBlock));
        drop(q);
        let mut q = Queue::open(&path, SyncPolicy::Errors).unwrap();
        assert_eq!(q.ids(), ["b", "c"]);
        assert_eq!(q.size(), (2, 50));
        let batch = q.peek_batch(10, 1e9).unwrap();
        assert_eq!(batch[1], rec("c", 2, 30, 100.0));
        // New records go after the replayed ones.
        q.put(vec![rec("d", 1, 1, 100.0)]).unwrap();
        assert_eq!(q.ids(), ["b", "c", "d"]);
    }

    #[test]
    fn prune_expires_then_evicts_by_priority_then_age() {
        let mut q = Queue::in_memory();
        q.put(vec![
            rec("old", 3, 10, 5.0),
            rec("n1", 1, 10, 100.0),
            rec("l1", 0, 10, 100.0),
            rec("e1", 2, 10, 100.0),
            rec("l2", 0, 10, 100.0),
            rec("n2", 1, 10, 100.0),
        ])
        .unwrap();
        let r = q.prune(5.0, 25.0, 100.0).unwrap();
        assert_eq!(r, PruneResult { expired: 1, evicted: [2, 1, 0, 0] });
        assert_eq!(q.ids(), ["e1", "n2"]);
        let r = q.prune(5.0, 1e9, 1.0).unwrap();
        assert_eq!(r.evicted, [0, 1, 0, 0]);
        assert_eq!(q.ids(), ["e1"]);
        assert_eq!(q.prune(5.0, 1e9, 10.0).unwrap(), PruneResult::default());
    }

    #[test]
    fn torn_tail_is_cut_and_the_rest_survives() {
        let path = tmp("torn");
        let mut q = Queue::open(&path, SyncPolicy::Never).unwrap();
        q.put(vec![rec("a", 1, 10, 100.0), rec("b", 1, 10, 100.0)]).unwrap();
        drop(q);
        let full = std::fs::read(&path).unwrap();
        // Every possible kill point inside the second frame keeps the first record and nothing else.
        let first_end = MAGIC.len() + (full.len() - MAGIC.len()) / 2;
        for cut in [first_end + 1, first_end + 7, first_end + 9, full.len() - 1] {
            std::fs::write(&path, &full[..cut]).unwrap();
            let q = Queue::open(&path, SyncPolicy::Never).unwrap();
            assert_eq!(q.ids(), ["a"], "cut at {cut}");
            assert_eq!(q.stats().recovered_tail_bytes, (cut - first_end) as u64);
            drop(q);
            assert_eq!(std::fs::metadata(&path).unwrap().len(), first_end as u64);
        }
        // A flipped bit fails the checksum: that frame and everything after it is dropped.
        let mut bad = full.clone();
        bad[first_end + 20] ^= 0x40;
        std::fs::write(&path, &bad).unwrap();
        assert_eq!(Queue::open(&path, SyncPolicy::Never).unwrap().ids(), ["a"]);
        // Not a log at all: start empty instead of failing.
        std::fs::write(&path, b"something else entirely").unwrap();
        let q = Queue::open(&path, SyncPolicy::Never).unwrap();
        assert_eq!(q.size(), (0, 0));
        assert_eq!(q.stats().recovered_tail_bytes, 23);
    }

    #[test]
    fn compaction_reclaims_space_and_keeps_order() {
        let path = tmp("compact");
        let mut q = Queue::open(&path, SyncPolicy::Never).unwrap();
        for round in 0..40 {
            let ids: Vec<String> = (0..10).map(|i| format!("r{round}-{i}")).collect();
            q.put(ids.iter().map(|id| rec(id, 1, 2000, 100.0)).collect()).unwrap();
            if round % 4 != 0 {
                q.remove(&ids).unwrap();
            }
        }
        assert!(q.stats().compactions > 0);
        let ids: Vec<String> = q.ids().into_iter().map(str::to_owned).collect();
        assert_eq!(ids.len(), 100);
        assert!(q.stats().file_bytes < 2 * 100 * 2100 + 2 * MIN_COMPACT_BYTES);
        let before = q.peek_batch(1000, 1e12).unwrap();
        drop(q);
        let mut q = Queue::open(&path, SyncPolicy::Never).unwrap();
        assert_eq!(q.peek_batch(1000, 1e12).unwrap(), before);
        assert!(!compact_path(&path).exists());
        // Still appendable after the rename.
        q.put(vec![rec("tail", 1, 5, 100.0)]).unwrap();
        drop(q);
        assert_eq!(Queue::open(&path, SyncPolicy::Never).unwrap().ids().last().copied(), Some("tail"));
    }

    #[test]
    fn a_corrupt_record_is_dropped_at_read_time() {
        let path = tmp("corrupt");
        let mut q = Queue::open(&path, SyncPolicy::Never).unwrap();
        q.put(vec![rec("a", 1, 10, 100.0), rec("b", 1, 10, 100.0)]).unwrap();
        // Damage the first record behind the open queue's back.
        let mut bytes = std::fs::read(&path).unwrap();
        bytes[MAGIC.len() + 60] ^= 0xff;
        let mut f = OpenOptions::new().write(true).open(&path).unwrap();
        f.write_all(&bytes).unwrap();
        drop(f);
        let batch = q.peek_batch(10, 1e9).unwrap();
        assert_eq!(batch.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ["b"]);
        assert_eq!(q.stats().corrupt_dropped, 1);
        assert_eq!(q.ids(), ["b"]);
    }
}
