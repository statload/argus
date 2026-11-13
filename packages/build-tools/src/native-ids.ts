/**
 * The exact identities native symbol files carry, read the way the server reads them
 * (crates/symbolication/src/native.rs `inspect`): Mach-O `LC_UUID` per architecture, ELF GNU
 * build id (`NT_GNU_BUILD_ID`, as hex of the raw bytes). Both are lower-case hex without dashes
 * (`argus_domain::normalize_debug_id`). Only headers are read, never the whole file.
 *
 * These ids are what a crash report names (KSCrash binary images, tombstone `BuildId:`), so
 * printing them at upload time is how a build log proves which crash a file can symbolicate.
 */
import { closeSync, openSync, readSync, statSync } from 'node:fs';

export interface NativeId {
  debugId: string;
  arch: string;
}

export interface ElfInfo {
  buildId: string | undefined;
  arch: string;
  /** Has `.debug_info` (DWARF) or `.symtab`: more than the dynamic symbols of a stripped library. */
  hasDebugInfo: boolean;
  hasSymtab: boolean;
}

function readAt(fd: number, offset: number, length: number): Buffer {
  const buf = Buffer.alloc(length);
  const n = readSync(fd, buf, 0, length, offset);
  return buf.subarray(0, n);
}

const MACHO_CPU: Record<number, string> = {
  7: 'x86',
  0x01000007: 'x86_64',
  12: 'arm',
  0x0100000c: 'arm64',
  0x0200000c: 'arm64_32',
};

function machoArch(cputype: number, cpusubtype: number): string {
  if (cputype === 0x0100000c && (cpusubtype & 0xff) === 2) return 'arm64e';
  return MACHO_CPU[cputype] ?? `cpu${cputype}`;
}

const hex = (b: Buffer): string => b.toString('hex').toLowerCase();

function thinMachoUuid(fd: number, base: number, size: number): NativeId | undefined {
  const head = readAt(fd, base, 32);
  if (head.length < 28) return undefined;
  const magicLe = head.readUInt32LE(0);
  let le: boolean;
  let is64: boolean;
  if (magicLe === 0xfeedfacf) [le, is64] = [true, true];
  else if (magicLe === 0xfeedface) [le, is64] = [true, false];
  else if (head.readUInt32BE(0) === 0xfeedfacf) [le, is64] = [false, true];
  else if (head.readUInt32BE(0) === 0xfeedface) [le, is64] = [false, false];
  else return undefined;
  const u32 = (b: Buffer, o: number): number => (le ? b.readUInt32LE(o) : b.readUInt32BE(o));
  const cputype = u32(head, 4) | 0;
  const cpusubtype = u32(head, 8);
  const ncmds = u32(head, 16);
  const sizeofcmds = u32(head, 20);
  const headerSize = is64 ? 32 : 28;
  if (sizeofcmds > Math.min(size, 64 * 1024 * 1024)) return undefined;
  const cmds = readAt(fd, base + headerSize, sizeofcmds);
  let off = 0;
  for (let i = 0; i < ncmds && off + 8 <= cmds.length; i++) {
    const cmd = u32(cmds, off);
    const cmdsize = u32(cmds, off + 4);
    if (cmdsize < 8) return undefined;
    if (cmd === 0x1b && off + 24 <= cmds.length) {
      const uuid = cmds.subarray(off + 8, off + 24);
      return { debugId: hex(uuid), arch: machoArch(cputype >>> 0, cpusubtype) };
    }
    off += cmdsize;
  }
  return undefined;
}

/** `LC_UUID` of every architecture in a (thin or universal) Mach-O file. Empty when not Mach-O. */
export function machoUuids(path: string): NativeId[] {
  const size = statSync(path).size;
  const fd = openSync(path, 'r');
  try {
    const head = readAt(fd, 0, 8);
    if (head.length < 8) return [];
    const magic = head.readUInt32BE(0);
    if (magic === 0xcafebabe || magic === 0xcafebabf) {
      const is64 = magic === 0xcafebabf;
      const n = head.readUInt32BE(4);
      if (n === 0 || n > 64) return [];
      const entry = is64 ? 32 : 20;
      const table = readAt(fd, 8, n * entry);
      const out: NativeId[] = [];
      for (let i = 0; i < n; i++) {
        const o = i * entry;
        const offset = is64 ? Number(table.readBigUInt64BE(o + 8)) : table.readUInt32BE(o + 8);
        const len = is64 ? Number(table.readBigUInt64BE(o + 16)) : table.readUInt32BE(o + 12);
        const id = thinMachoUuid(fd, offset, len);
        if (id) out.push(id);
      }
      return out;
    }
    const id = thinMachoUuid(fd, 0, size);
    return id ? [id] : [];
  } finally {
    closeSync(fd);
  }
}

const ELF_MACHINE: Record<number, string> = { 3: 'x86', 40: 'arm', 62: 'x86_64', 183: 'arm64' };

/** GNU build id and stripping state of an ELF file; `undefined` when it is not ELF. */
export function elfInfo(path: string): ElfInfo | undefined {
  const fd = openSync(path, 'r');
  try {
    const h = readAt(fd, 0, 64);
    if (h.length < 52 || h.readUInt32BE(0) !== 0x7f454c46) return undefined;
    const is64 = h[4] === 2;
    const le = h[5] === 1;
    const u16 = (b: Buffer, o: number): number => (le ? b.readUInt16LE(o) : b.readUInt16BE(o));
    const u32 = (b: Buffer, o: number): number => (le ? b.readUInt32LE(o) : b.readUInt32BE(o));
    const uN = (b: Buffer, o: number): number => (is64 ? Number(le ? b.readBigUInt64LE(o) : b.readBigUInt64BE(o)) : u32(b, o));
    const machine = u16(h, 18);
    const shoff = uN(h, is64 ? 40 : 32);
    const shentsize = u16(h, is64 ? 58 : 46);
    const shnum = u16(h, is64 ? 60 : 48);
    const shstrndx = u16(h, is64 ? 62 : 50);
    const info: ElfInfo = { buildId: undefined, arch: ELF_MACHINE[machine] ?? `machine${machine}`, hasDebugInfo: false, hasSymtab: false };
    if (!shoff || !shnum || shnum > 4096 || shentsize < (is64 ? 64 : 40)) return info;
    const table = readAt(fd, shoff, shnum * shentsize);
    const section = (i: number): { name: number; type: number; offset: number; size: number } => {
      const o = i * shentsize;
      return { name: u32(table, o), type: u32(table, o + 4), offset: uN(table, is64 ? o + 24 : o + 16), size: uN(table, is64 ? o + 32 : o + 20) };
    };
    const strtab = shstrndx < shnum ? section(shstrndx) : undefined;
    const names = strtab && strtab.size < 1024 * 1024 ? readAt(fd, strtab.offset, strtab.size) : Buffer.alloc(0);
    const nameOf = (off: number): string => {
      const end = names.indexOf(0, off);
      return off < names.length ? names.subarray(off, end === -1 ? undefined : end).toString('latin1') : '';
    };
    for (let i = 0; i < shnum && (i + 1) * shentsize <= table.length; i++) {
      const s = section(i);
      const name = nameOf(s.name);
      if (name === '.debug_info' || name === '.zdebug_info') info.hasDebugInfo = true;
      if (s.type === 2 /* SHT_SYMTAB */) info.hasSymtab = true;
      if (s.type === 7 /* SHT_NOTE */ && !info.buildId && s.size < 64 * 1024) {
        const notes = readAt(fd, s.offset, s.size);
        let o = 0;
        while (o + 12 <= notes.length) {
          const namesz = u32(notes, o);
          const descsz = u32(notes, o + 4);
          const type = u32(notes, o + 8);
          const nameStart = o + 12;
          const descStart = nameStart + ((namesz + 3) & ~3);
          const owner = notes.subarray(nameStart, nameStart + namesz).toString('latin1').replace(/\0+$/, '');
          if (type === 3 && owner === 'GNU' && descStart + descsz <= notes.length) {
            const id = notes.subarray(descStart, descStart + descsz);
            if (id.some((b) => b !== 0)) info.buildId = hex(id);
            break;
          }
          o = descStart + ((descsz + 3) & ~3);
        }
      }
    }
    return info;
  } finally {
    closeSync(fd);
  }
}
