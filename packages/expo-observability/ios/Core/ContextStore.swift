// Two-slot on-disk context sidecar for ONE process run (runs/<process_run_id>/context.bin).
//
// The writer alternates slots, so the slot holding the previous valid revision is never touched
// by the write in progress. A torn write therefore costs at most the newest revision.

import Foundation

public enum ContextStoreError: Error {
  case open(Int32)
  case write(Int32)
  case sync(Int32)
  case closed
}

public final class ContextStore {
  public enum Durability {
    /// write + fsync on the capture queue (debounced path).
    case normal
    /// write + F_FULLFSYNC (falls back to fsync). The caller's promise resolves after this returns.
    case critical
  }

  private var fd: Int32 = -1
  private var nextSlot = 0
  public let path: String

  public init(path: String) throws {
    self.path = path
    let descriptor = open(path, O_RDWR | O_CREAT | O_CLOEXEC, 0o600)
    guard descriptor >= 0 else { throw ContextStoreError.open(errno) }
    fd = descriptor
  }

  deinit { close() }

  public func close() {
    if fd >= 0 {
      _ = Darwin.close(fd)
      fd = -1
    }
  }

  /// Writes `snapshot` into the next slot. The slot index only advances after a fully successful
  /// write, so a failed attempt is retried over the same (already garbage) slot.
  public func write(_ snapshot: ContextSnapshot, durability: Durability) throws {
    guard fd >= 0 else { throw ContextStoreError.closed }
    let bytes = ContextSnapshotCodec.encode(snapshot)
    let base = off_t(nextSlot * ContextSnapshotCodec.slotSize)
    var written = 0
    while written < bytes.count {
      let n = bytes.withUnsafeBytes { raw -> Int in
        pwrite(fd, raw.baseAddress!.advanced(by: written), bytes.count - written, base + off_t(written))
      }
      if n < 0 {
        if errno == EINTR { continue }
        throw ContextStoreError.write(errno)
      }
      written += n
    }
    switch durability {
    case .normal:
      if fsync(fd) != 0 { throw ContextStoreError.sync(errno) }
    case .critical:
      if fcntl(fd, F_FULLFSYNC) != 0, fsync(fd) != 0 { throw ContextStoreError.sync(errno) }
    }
    nextSlot = 1 - nextSlot
  }

  /// Reads a run's sidecar. Returns nil when the file is missing or no slot validates.
  public static func read(path: String, expectedRunId: String?) -> ContextSnapshotCodec.Recovery? {
    guard let handle = FileHandle(forReadingAtPath: path) else { return nil }
    defer { try? handle.close() }
    let data = handle.readData(ofLength: ContextSnapshotCodec.slotSize * 2)
    return ContextSnapshotCodec.recover(fileBytes: [UInt8](data), expectedRunId: expectedRunId)
  }
}
