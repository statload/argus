//! Android native tombstone (protobuf) → canonical exception.
//!
//! Source: `ApplicationExitInfo.getTraceInputStream()` for `REASON_CRASH_NATIVE` on API 31+.
//! Schema: AOSP `system/core/debuggerd/proto/tombstone.proto` (field numbers below are from
//! that file). Only the fields needed for a stack are read; unknown fields are skipped, so
//! newer OS versions that add fields keep parsing.
//!
//! This is the whole of Argus' Android C/C++ coverage in v1: tombstones the OS already wrote.
//! There is no NDK signal handler of our own.

use argus_domain::derived::CrashInfo;
use argus_domain::wire::{DebugImage, ExceptionValue, Frame, Stack, StackFormat};

use crate::Normalized;

const MAX_FRAMES: usize = 256;

#[derive(Debug)]
struct Malformed;

enum Field<'a> {
    Varint(u64),
    Bytes(&'a [u8]),
    Other,
}

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Reader { buf, pos: 0 }
    }

    fn varint(&mut self) -> Result<u64, Malformed> {
        let mut out = 0u64;
        for shift in (0..64).step_by(7) {
            let b = *self.buf.get(self.pos).ok_or(Malformed)?;
            self.pos += 1;
            out |= u64::from(b & 0x7f) << shift;
            if b & 0x80 == 0 {
                return Ok(out);
            }
        }
        Err(Malformed)
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], Malformed> {
        let end = self.pos.checked_add(n).ok_or(Malformed)?;
        let s = self.buf.get(self.pos..end).ok_or(Malformed)?;
        self.pos = end;
        Ok(s)
    }

    /// Next (field number, value), or `None` at the end of the message.
    fn next(&mut self) -> Result<Option<(u32, Field<'a>)>, Malformed> {
        if self.pos >= self.buf.len() {
            return Ok(None);
        }
        let key = self.varint()?;
        let number = u32::try_from(key >> 3).map_err(|_| Malformed)?;
        let field = match key & 7 {
            0 => Field::Varint(self.varint()?),
            1 => {
                self.take(8)?;
                Field::Other
            }
            2 => {
                let len = usize::try_from(self.varint()?).map_err(|_| Malformed)?;
                Field::Bytes(self.take(len)?)
            }
            5 => {
                self.take(4)?;
                Field::Other
            }
            _ => return Err(Malformed), // groups are not used by this schema
        };
        Ok(Some((number, field)))
    }
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).chars().take(512).collect()
}

#[derive(Default)]
struct RawFrame {
    rel_pc: u64,
    function: String,
    file: String,
    build_id: String,
}

fn parse_frame(buf: &[u8]) -> Result<RawFrame, Malformed> {
    let mut f = RawFrame::default();
    let mut r = Reader::new(buf);
    while let Some((n, v)) = r.next()? {
        match (n, v) {
            (1, Field::Varint(x)) => f.rel_pc = x,
            (4, Field::Bytes(b)) => f.function = text(b),
            (6, Field::Bytes(b)) => f.file = text(b),
            (8, Field::Bytes(b)) => f.build_id = text(b),
            _ => {}
        }
    }
    Ok(f)
}

#[derive(Default)]
struct RawThread {
    id: i64,
    name: String,
    frames: Vec<RawFrame>,
}

fn parse_thread(buf: &[u8]) -> Result<RawThread, Malformed> {
    let mut t = RawThread::default();
    let mut r = Reader::new(buf);
    while let Some((n, v)) = r.next()? {
        match (n, v) {
            (1, Field::Varint(x)) => t.id = x as i64,
            (2, Field::Bytes(b)) => t.name = text(b),
            (4, Field::Bytes(b)) if t.frames.len() < MAX_FRAMES => t.frames.push(parse_frame(b)?),
            _ => {}
        }
    }
    Ok(t)
}

#[derive(Default)]
struct RawSignal {
    name: String,
    code_name: String,
    has_fault_address: bool,
    fault_address: u64,
}

fn parse_signal(buf: &[u8]) -> Result<RawSignal, Malformed> {
    let mut s = RawSignal::default();
    let mut r = Reader::new(buf);
    while let Some((n, v)) = r.next()? {
        match (n, v) {
            (2, Field::Bytes(b)) => s.name = text(b),
            (4, Field::Bytes(b)) => s.code_name = text(b),
            (8, Field::Varint(x)) => s.has_fault_address = x != 0,
            (9, Field::Varint(x)) => s.fault_address = x,
            _ => {}
        }
    }
    Ok(s)
}

fn arch_name(v: u64) -> Option<&'static str> {
    Some(match v {
        0 => "arm",
        1 => "arm64",
        2 => "x86",
        3 => "x86_64",
        4 => "riscv64",
        _ => return None,
    })
}

fn parse(buf: &[u8]) -> Result<Normalized, Malformed> {
    let mut arch = None;
    let mut tid = 0u64;
    let mut signal = RawSignal::default();
    let mut abort_message = String::new();
    let mut cause = String::new();
    let mut crashed: Option<RawThread> = None;
    let mut first_thread: Option<RawThread> = None;

    let mut r = Reader::new(buf);
    // `tid` (field 6) precedes `threads` (16) in canonical encoding, but nothing guarantees
    // order: keep the first thread as a fallback and pick the crashing one at the end.
    let mut pending: Vec<&[u8]> = Vec::new();
    while let Some((n, v)) = r.next()? {
        match (n, v) {
            (1, Field::Varint(x)) => arch = arch_name(x),
            (6, Field::Varint(x)) => tid = x,
            (10, Field::Bytes(b)) => signal = parse_signal(b)?,
            (14, Field::Bytes(b)) => abort_message = text(b),
            (15, Field::Bytes(b)) if cause.is_empty() => {
                let mut c = Reader::new(b);
                while let Some((n, v)) = c.next()? {
                    if let (1, Field::Bytes(h)) = (n, v) {
                        cause = text(h);
                    }
                }
            }
            (16, Field::Bytes(b)) if pending.len() < 4096 => pending.push(b),
            _ => {}
        }
    }
    for entry in pending {
        // map<uint32, Thread> entry: key = 1, value = 2
        let mut e = Reader::new(entry);
        let (mut key, mut value) = (None, None);
        while let Some((n, v)) = e.next()? {
            match (n, v) {
                (1, Field::Varint(x)) => key = Some(x),
                (2, Field::Bytes(b)) => value = Some(b),
                _ => {}
            }
        }
        let Some(value) = value else { continue };
        if key == Some(tid) {
            crashed = Some(parse_thread(value)?);
            break;
        }
        if first_thread.is_none() {
            first_thread = Some(parse_thread(value)?);
        }
    }
    let thread_known = crashed.is_some();
    let thread = crashed.or(first_thread).ok_or(Malformed)?;

    let mut debug_images: Vec<DebugImage> = Vec::new();
    let frames: Vec<Frame> = thread
        .frames
        .iter()
        .map(|f| {
            if !f.build_id.is_empty() && !debug_images.iter().any(|i| i.build_id.as_deref() == Some(f.build_id.as_str())) {
                debug_images.push(DebugImage {
                    ty: Some("elf".into()),
                    uuid: None,
                    build_id: Some(f.build_id.clone()),
                    arch: arch.map(str::to_string),
                    // rel_pc is already relative to the module's load bias.
                    image_addr: Some("0x0".into()),
                    image_size: None,
                    name: (!f.file.is_empty()).then(|| f.file.clone()),
                });
            }
            Frame {
                function: (!f.function.is_empty()).then(|| f.function.clone()),
                instruction_addr: Some(format!("0x{:x}", f.rel_pc)),
                image_addr: Some("0x0".into()),
                image_uuid: (!f.build_id.is_empty()).then(|| f.build_id.clone()),
                package: (!f.file.is_empty()).then(|| f.file.clone()),
                ..Default::default()
            }
        })
        .collect();

    let ty = if signal.name.is_empty() { "NativeCrash".to_string() } else { signal.name.clone() };
    let mut message = String::new();
    if !abort_message.is_empty() {
        message.push_str(&abort_message);
    } else {
        message.push_str(&signal.code_name);
        if signal.has_fault_address {
            message.push_str(&format!(" at 0x{:x}", signal.fault_address));
        }
    }
    if !cause.is_empty() {
        if !message.is_empty() {
            message.push_str(" — ");
        }
        message.push_str(&cause);
    }

    Ok(Normalized {
        exceptions: vec![ExceptionValue {
            ty: Some(ty),
            message: (!message.trim().is_empty()).then(|| message.trim().to_string()),
            stack: Some(Stack { format: StackFormat::Native, premapped: false, frames, raw: None }),
        }],
        debug_images,
        crash: Some(CrashInfo {
            signal: (!signal.name.is_empty()).then_some(signal.name),
            code: (!signal.code_name.is_empty()).then_some(signal.code_name),
            address: signal.has_fault_address.then(|| format!("0x{:x}", signal.fault_address)),
            thread: Some(if thread_known { thread.name.clone() } else { format!("{} (crashing thread not identified; first thread shown)", thread.name) }),
            classification: "crash".into(),
            exit_reason: Some("CRASH_NATIVE".into()),
            exit_kind: Some("crash".into()),
            evidence: Some("os_tombstone".into()),
            stack_unavailable: None,
        }),
        unsupported: None,
        main_image: None,
        caller_addresses_adjusted: true,
    })
}

pub(crate) fn parse_b64(payload_b64: &str) -> Normalized {
    use base64::Engine;
    let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(payload_b64.trim()) else {
        return Normalized { unsupported: Some("android_tombstone_pb payload is not valid base64".into()), ..Default::default() };
    };
    parse(&bytes).unwrap_or_else(|_| Normalized {
        unsupported: Some("android_tombstone_pb payload is not a readable tombstone (truncated or unknown encoding)".into()),
        ..Default::default()
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use base64::Engine;

    // Minimal protobuf writer for building fixtures.
    fn varint(mut v: u64, out: &mut Vec<u8>) {
        while v >= 0x80 {
            out.push((v as u8) | 0x80);
            v >>= 7;
        }
        out.push(v as u8);
    }
    fn vfield(n: u32, v: u64, out: &mut Vec<u8>) {
        varint(u64::from(n) << 3, out);
        varint(v, out);
    }
    fn bfield(n: u32, b: &[u8], out: &mut Vec<u8>) {
        varint(u64::from(n) << 3 | 2, out);
        varint(b.len() as u64, out);
        out.extend_from_slice(b);
    }
    fn frame(rel_pc: u64, function: &str, file: &str, build_id: &str) -> Vec<u8> {
        let mut f = Vec::new();
        vfield(1, rel_pc, &mut f);
        vfield(2, 0x7000_0000 + rel_pc, &mut f);
        bfield(4, function.as_bytes(), &mut f);
        bfield(6, file.as_bytes(), &mut f);
        bfield(8, build_id.as_bytes(), &mut f);
        f
    }
    fn thread(id: u64, name: &str, frames: &[Vec<u8>]) -> Vec<u8> {
        let mut t = Vec::new();
        vfield(1, id, &mut t);
        bfield(2, name.as_bytes(), &mut t);
        // registers (3) with a fixed64-free message, to prove unknown/unused fields are skipped
        bfield(3, &[0x0a, 0x02, b'p', b'c', 0x10, 0x2a], &mut t);
        for f in frames {
            bfield(4, f, &mut t);
        }
        t
    }
    fn entry(key: u64, thread: &[u8]) -> Vec<u8> {
        let mut e = Vec::new();
        vfield(1, key, &mut e);
        bfield(2, thread, &mut e);
        e
    }

    pub(crate) fn sample() -> Vec<u8> {
        let mut signal = Vec::new();
        vfield(1, 11, &mut signal);
        bfield(2, b"SIGSEGV", &mut signal);
        bfield(4, b"SEGV_MAPERR", &mut signal);
        vfield(8, 1, &mut signal);
        vfield(9, 0x10, &mut signal);

        let mut t = Vec::new();
        vfield(1, 1, &mut t); // ARM64
        bfield(2, b"google/pixel/pixel:14/AP1A/1:user/release-keys", &mut t);
        vfield(5, 4242, &mut t);
        vfield(6, 4250, &mut t);
        bfield(10, &signal, &mut t);
        let other = thread(4242, "main", &[frame(0x100, "epoll_wait", "/apex/com.android.runtime/lib64/bionic/libc.so", "aa11")]);
        let crashing = thread(
            4250,
            "mqt_native",
            &[
                frame(0x1a2b4, "", "/data/app/~~x/com.example-1/lib/arm64/libexample.so", "0f1e2d3c4b5a69788796a5b4c3d2e1f0aabbccdd"),
                frame(
                    0x1a300,
                    "Java_com_example_Native_run",
                    "/data/app/~~x/com.example-1/lib/arm64/libexample.so",
                    "0f1e2d3c4b5a69788796a5b4c3d2e1f0aabbccdd",
                ),
                frame(0x5f000, "art_quick_generic_jni_trampoline", "/apex/com.android.art/lib64/libart.so", "bb22"),
            ],
        );
        bfield(16, &entry(4242, &other), &mut t);
        bfield(16, &entry(4250, &crashing), &mut t);
        vfield(22, 16384, &mut t); // page_size: a field this parser does not read
        t
    }

    #[test]
    fn parses_crashing_thread_and_modules() {
        let n = parse_b64(&base64::engine::general_purpose::STANDARD.encode(sample()));
        assert!(n.unsupported.is_none());
        let e = &n.exceptions[0];
        assert_eq!(e.ty.as_deref(), Some("SIGSEGV"));
        assert_eq!(e.message.as_deref(), Some("SEGV_MAPERR at 0x10"));
        let frames = &e.stack.as_ref().unwrap().frames;
        assert_eq!(frames.len(), 3);
        assert_eq!(frames[0].instruction_addr.as_deref(), Some("0x1a2b4"));
        assert_eq!(frames[0].function, None);
        assert_eq!(frames[1].function.as_deref(), Some("Java_com_example_Native_run"));
        assert_eq!(frames[0].image_uuid.as_deref(), Some("0f1e2d3c4b5a69788796a5b4c3d2e1f0aabbccdd"));
        // libunwindstack already moved caller pcs into the call instruction: no second "- 1".
        assert!(n.caller_addresses_adjusted);
        assert_eq!(n.debug_images.len(), 2);
        assert_eq!(n.debug_images[0].arch.as_deref(), Some("arm64"));
        let c = n.crash.unwrap();
        assert_eq!((c.signal.as_deref(), c.thread.as_deref(), c.classification.as_str()), (Some("SIGSEGV"), Some("mqt_native"), "crash"));
    }

    #[test]
    fn truncated_or_garbage_is_unsupported_not_a_panic() {
        let full = sample();
        for cut in [1, 7, full.len() / 2, full.len() - 1] {
            let n = parse_b64(&base64::engine::general_purpose::STANDARD.encode(&full[..cut]));
            // A prefix can still be a valid shorter message; it must never panic or loop.
            assert!(n.unsupported.is_some() || !n.exceptions.is_empty());
        }
        assert!(parse_b64("!!!not base64!!!").unsupported.is_some());
        assert!(parse_b64(&base64::engine::general_purpose::STANDARD.encode([0xffu8; 64])).unsupported.is_some());
        assert!(parse_b64("").unsupported.is_some());
    }
}
