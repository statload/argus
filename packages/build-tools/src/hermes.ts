/**
 * The string table of a Hermes bytecode file (an `index.android.bundle` / `main.jsbundle` built with
 * Hermes is HBC, not JS text).
 *
 * Hermes keeps its strings back to back in one storage block, with no separator, and packs them:
 * a string that starts with the end of another shares those bytes (`…@argus-in.example.com` and
 * `com.android.voicemail.permission.WRITE` become `…@argus-in.example.com.android.voicemail…`).
 * Reading the raw bytes therefore cannot tell where a string ends; only the string table can.
 *
 * Layout (hermes/include/hermes/BCGen/HBC/BytecodeFileFormat.h, stable in the fields read here
 * across the bytecode versions React Native ships): a 128-byte header (magic, version, source hash,
 * file length, global code index, then the counts below), followed by 4-byte aligned sections in
 * this order: function headers, string kinds, identifier hashes, the small string table
 * (`isUTF16:1, offset:23, length:8` per string; length 255 = an index into the overflow table),
 * the overflow string table (`offset, length` per entry) and the string storage. The size of one
 * function header changed between versions (16 bytes up to version 96, 12 bytes in 98), so it is
 * not assumed: the string kinds section is found where its run lengths add up to exactly the
 * string and identifier counts of the header, and every table entry must lie inside the storage.
 * A file that does not satisfy all of that is not read (`undefined`), never guessed at.
 */

const MAGIC = 0x1f1903c103bc1fc6n;
const HEADER = 128;

/** A Hermes bytecode file (by its magic number). */
export function isHermesBytecode(bytes: Uint8Array): boolean {
  if (bytes.length < 8) return false;
  return Buffer.from(bytes.buffer, bytes.byteOffset, 8).readBigUInt64LE(0) === MAGIC;
}

const align = (n: number): number => (n + 3) & ~3;

/** Every string of a Hermes bytecode file's string table, or `undefined` when it cannot be read exactly. */
export function hermesStrings(input: Uint8Array): string[] | undefined {
  if (!isHermesBytecode(input) || input.length < HEADER) return undefined;
  const b = Buffer.from(input.buffer, input.byteOffset, input.byteLength);
  const u32 = (o: number): number => b.readUInt32LE(o);
  const fileLength = u32(32);
  const functionCount = u32(40);
  const kindCount = u32(44);
  const identifierCount = u32(48);
  const stringCount = u32(52);
  const overflowCount = u32(56);
  const storageSize = u32(60);
  if (fileLength > b.length || fileLength < HEADER) return undefined;
  for (let functionHeader = 8; functionHeader <= 64; functionHeader += 4) {
    const kinds = align(HEADER + functionCount * functionHeader);
    const small = align(align(kinds + kindCount * 4) + identifierCount * 4);
    const overflow = align(small + stringCount * 4);
    const storage = align(overflow + overflowCount * 8);
    if (storage + storageSize > fileLength) return undefined; // a larger header only moves it further out
    let strings = 0;
    let identifiers = 0;
    for (let i = 0; i < kindCount; i++) {
      const k = u32(kinds + i * 4);
      const n = k & 0x7fffffff;
      strings += n;
      if (k >>> 31) identifiers += n;
    }
    if (strings !== stringCount || identifiers !== identifierCount) continue;
    const out: string[] = [];
    for (let i = 0; i < stringCount; i++) {
      const e = u32(small + i * 4);
      const utf16 = (e & 1) === 1;
      let offset = (e >>> 1) & 0x7fffff;
      let length = e >>> 24;
      if (length === 255) {
        if (offset >= overflowCount) break;
        length = u32(overflow + offset * 8 + 4);
        offset = u32(overflow + offset * 8);
      }
      const end = offset + (utf16 ? length * 2 : length);
      if (end > storageSize) break;
      out.push(b.toString(utf16 ? 'utf16le' : 'latin1', storage + offset, storage + end));
    }
    if (out.length === stringCount) return out;
  }
  return undefined;
}
