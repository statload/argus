// Argus pre-crash context snapshot codec ("ACTX" v1).
//
// Pure value logic: no file IO, no UIKit, no KSCrash. The same byte layout is implemented in
// android/src/main/java/dev/argus/observability/core/ContextSnapshot.kt and documented in the README.
//
// Slot layout (little-endian, fixed 1024 bytes, zero padded):
//   0   4  magic "ACTX"
//   4   2  format_version (u16) = 1
//   6   2  reserved (u16) = 0
//   8   4  payload_len (u32), <= 1008
//   12  4  crc32 (IEEE, zlib polynomial) over bytes[4..<12] ++ payload
//   16  …  payload
// Payload:
//   u64 context_revision, u64 identity_epoch, i64 updated_at_ms,
//   then six strings as (u16 byte_len, utf8): process_run_id, session_id, operation_id,
//   subject_id, artifact_set_id, release. Empty string = "not known".

import Foundation

public struct ContextSnapshot: Equatable {
  public var processRunId: String
  public var sessionId: String
  public var operationId: String
  public var subjectId: String
  public var artifactSetId: String
  public var release: String
  public var identityEpoch: UInt64
  public var contextRevision: UInt64
  public var updatedAtMs: Int64

  public init(
    processRunId: String,
    sessionId: String = "",
    operationId: String = "",
    subjectId: String = "",
    artifactSetId: String = "",
    release: String = "",
    identityEpoch: UInt64 = 0,
    contextRevision: UInt64 = 0,
    updatedAtMs: Int64 = 0
  ) {
    self.processRunId = processRunId
    self.sessionId = sessionId
    self.operationId = operationId
    self.subjectId = subjectId
    self.artifactSetId = artifactSetId
    self.release = release
    self.identityEpoch = identityEpoch
    self.contextRevision = contextRevision
    self.updatedAtMs = updatedAtMs
  }
}

public enum ContextSnapshotDecodeError: Error, Equatable {
  case tooShort
  case badMagic
  case unsupportedVersion(UInt16)
  case badLength
  case checksumMismatch
  case malformedPayload
}

public enum ContextSnapshotCodec {
  public static let slotSize = 1024
  public static let headerSize = 16
  public static let formatVersion: UInt16 = 1
  public static let maxIdBytes = 128
  public static let maxReleaseBytes = 200
  static let magic: [UInt8] = [0x41, 0x43, 0x54, 0x58]  // "ACTX"

  /// Encodes one slot. Always returns exactly `slotSize` bytes. Over-long strings are truncated on
  /// a UTF-8 boundary so the worst case (876 payload bytes) always fits.
  public static func encode(_ s: ContextSnapshot) -> [UInt8] {
    var payload = [UInt8]()
    payload.reserveCapacity(256)
    appendLE(&payload, s.contextRevision)
    appendLE(&payload, s.identityEpoch)
    appendLE(&payload, UInt64(bitPattern: s.updatedAtMs))
    appendString(&payload, s.processRunId, maxIdBytes)
    appendString(&payload, s.sessionId, maxIdBytes)
    appendString(&payload, s.operationId, maxIdBytes)
    appendString(&payload, s.subjectId, maxIdBytes)
    appendString(&payload, s.artifactSetId, maxIdBytes)
    appendString(&payload, s.release, maxReleaseBytes)

    var slot = [UInt8]()
    slot.reserveCapacity(slotSize)
    slot.append(contentsOf: magic)
    appendLE(&slot, formatVersion)
    appendLE(&slot, UInt16(0))
    appendLE(&slot, UInt32(payload.count))
    var crc = CRC32()
    crc.update(slot[4..<12])
    crc.update(payload[...])
    appendLE(&slot, crc.value)
    slot.append(contentsOf: payload)
    slot.append(contentsOf: [UInt8](repeating: 0, count: slotSize - slot.count))
    return slot
  }

  public static func decode(_ slot: ArraySlice<UInt8>) -> Result<ContextSnapshot, ContextSnapshotDecodeError> {
    let b = [UInt8](slot)
    guard b.count >= headerSize else { return .failure(.tooShort) }
    guard Array(b[0..<4]) == magic else { return .failure(.badMagic) }
    let version = UInt16(readLE(b, 4, 2))
    guard version == formatVersion else { return .failure(.unsupportedVersion(version)) }
    let length = Int(readLE(b, 8, 4))
    guard length >= 24 + 12, length <= slotSize - headerSize else { return .failure(.badLength) }
    guard b.count >= headerSize + length else { return .failure(.tooShort) }
    let stored = UInt32(readLE(b, 12, 4))
    var crc = CRC32()
    crc.update(b[4..<12])
    crc.update(b[headerSize..<(headerSize + length)])
    guard crc.value == stored else { return .failure(.checksumMismatch) }

    var off = headerSize
    let end = headerSize + length
    let revision = readLE(b, off, 8); off += 8
    let epoch = readLE(b, off, 8); off += 8
    let updated = Int64(bitPattern: readLE(b, off, 8)); off += 8
    var strings = [String]()
    for _ in 0..<6 {
      guard off + 2 <= end else { return .failure(.malformedPayload) }
      let n = Int(readLE(b, off, 2)); off += 2
      guard off + n <= end else { return .failure(.malformedPayload) }
      guard let str = String(bytes: b[off..<(off + n)], encoding: .utf8) else {
        return .failure(.malformedPayload)
      }
      strings.append(str)
      off += n
    }
    return .success(
      ContextSnapshot(
        processRunId: strings[0], sessionId: strings[1], operationId: strings[2],
        subjectId: strings[3], artifactSetId: strings[4], release: strings[5],
        identityEpoch: epoch, contextRevision: revision, updatedAtMs: updated))
  }

  /// Result of reading a two-slot file.
  public struct Recovery: Equatable {
    public let snapshot: ContextSnapshot
    /// Index (0/1) of the slot the snapshot came from.
    public let slot: Int
    /// True when the other slot was present but failed validation (torn / corrupt write).
    public let otherSlotInvalid: Bool
  }

  /// Picks the valid slot with the highest `context_revision`. `expectedRunId`, when given, rejects
  /// slots that belong to a different run (defence against a copied/misplaced sidecar).
  public static func recover(fileBytes: [UInt8], expectedRunId: String? = nil) -> Recovery? {
    var best: (ContextSnapshot, Int)?
    var invalid = 0
    for index in 0..<2 {
      let start = index * slotSize
      guard fileBytes.count > start else { continue }
      let endIndex = min(fileBytes.count, start + slotSize)
      let slice = fileBytes[start..<endIndex]
      if slice.allSatisfy({ $0 == 0 }) { continue }  // never written
      switch decode(slice) {
      case .success(let snap):
        if let expected = expectedRunId, snap.processRunId != expected {
          invalid += 1
          continue
        }
        if best == nil || snap.contextRevision > best!.0.contextRevision { best = (snap, index) }
      case .failure:
        invalid += 1
      }
    }
    guard let found = best else { return nil }
    return Recovery(snapshot: found.0, slot: found.1, otherSlotInvalid: invalid > 0)
  }

  // MARK: - byte helpers

  static func appendLE<T: FixedWidthInteger>(_ out: inout [UInt8], _ value: T) {
    var v = value.littleEndian
    withUnsafeBytes(of: &v) { out.append(contentsOf: $0) }
  }

  static func readLE(_ b: [UInt8], _ offset: Int, _ count: Int) -> UInt64 {
    var v: UInt64 = 0
    for i in 0..<count { v |= UInt64(b[offset + i]) << UInt64(8 * i) }
    return v
  }

  static func appendString(_ out: inout [UInt8], _ s: String, _ maxBytes: Int) {
    let bytes = truncatedUTF8(s, maxBytes: maxBytes)
    appendLE(&out, UInt16(bytes.count))
    out.append(contentsOf: bytes)
  }

  /// UTF-8 bytes of `s`, cut to at most `maxBytes` without splitting a code point.
  public static func truncatedUTF8(_ s: String, maxBytes: Int) -> [UInt8] {
    let all = Array(s.utf8)
    if all.count <= maxBytes { return all }
    var end = maxBytes
    while end > 0 && (all[end] & 0xC0) == 0x80 { end -= 1 }
    return Array(all[0..<end])
  }
}

/// CRC-32 (IEEE 802.3, reflected, polynomial 0xEDB88320) — identical to zlib `crc32` and
/// `java.util.zip.CRC32`.
public struct CRC32 {
  private static let table: [UInt32] = (0..<256).map { i -> UInt32 in
    var c = UInt32(i)
    for _ in 0..<8 { c = (c & 1) != 0 ? (0xEDB8_8320 ^ (c >> 1)) : (c >> 1) }
    return c
  }
  private var state: UInt32 = 0xFFFF_FFFF

  public init() {}

  public mutating func update<S: Sequence>(_ bytes: S) where S.Element == UInt8 {
    var c = state
    for byte in bytes { c = CRC32.table[Int((c ^ UInt32(byte)) & 0xFF)] ^ (c >> 8) }
    state = c
  }

  public var value: UInt32 { state ^ 0xFFFF_FFFF }

  public static func checksum<S: Sequence>(_ bytes: S) -> UInt32 where S.Element == UInt8 {
    var crc = CRC32()
    crc.update(bytes)
    return crc.value
  }
}
