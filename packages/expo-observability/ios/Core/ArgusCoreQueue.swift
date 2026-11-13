// The Rust mobile core (docs/adr/0009-mobile-rust-core.md) as seen from Swift.
//
// The core is linked only into apps that ask for it (`rustCore: true` in the config plugin makes
// the podspec vendor ArgusCore.xcframework). Everything below compiles either way:
// `canImport(ArgusCoreFFI)` is true exactly when the library is there. Without it `open` throws
// and the coordinator runs as it always has.
//
// Nothing here is called at crash time. Every call does file I/O under the core's lock: the
// coordinator only calls it on its private serial queue.

import Foundation

#if canImport(ArgusCoreFFI)
  import ArgusCoreFFI
#endif

public struct ArgusCoreError: Error, CustomStringConvertible {
  /// An `ARGUS_*` status of argus_core.h, or -1 when the core is not in this binary.
  public let status: Int32
  public let message: String
  public var description: String { "core status \(status): \(message)" }

  public static let invalidEvent: Int32 = 4
}

/// Operation numbers of argus_core.h (`ARGUS_OP_*`). Request and response shapes: `src/ops.rs`.
public enum ArgusCoreOp {
  public static let enqueueCrashReport: UInt32 = 17
  public static let queuePut: UInt32 = 20
  public static let queuePeek: UInt32 = 21
  public static let queueRemove: UInt32 = 22
  public static let queueSize: UInt32 = 23
  public static let queuePrune: UInt32 = 24
}

/// One open queue. JSON text in, JSON text out; a failed call throws `ArgusCoreError`.
/// The seam the coordinator is tested through (a fake in the unit tests, the core in the app).
public protocol ArgusEventQueue: AnyObject {
  func call(_ operation: UInt32, _ request: Data) throws -> Data
}

extension ArgusEventQueue {
  /// Convenience for requests and responses that are JSON objects.
  public func call(_ operation: UInt32, object request: [String: Any]) throws -> [String: Any] {
    let data = try JSONSerialization.data(withJSONObject: request, options: [])
    let out = try call(operation, data)
    guard let object = try JSONSerialization.jsonObject(with: out, options: []) as? [String: Any] else {
      throw ArgusCoreError(status: -1, message: "response is not a JSON object")
    }
    return object
  }
}

public final class ArgusCoreQueue: ArgusEventQueue {
  /// The version of the C ABI this file was written against (`ARGUS_CORE_ABI_VERSION`).
  public static let expectedAbiVersion: UInt32 = 1

  /// ABI version of the linked library, or nil when the core is not in this binary.
  public static var linkedAbiVersion: UInt32? {
    #if canImport(ArgusCoreFFI)
      return argus_core_abi_version()
    #else
      return nil
    #endif
  }

  #if canImport(ArgusCoreFFI)
    private let handle: UInt64

    private init(handle: UInt64) { self.handle = handle }

    deinit { _ = argus_core_close(handle) }

    private static func take(_ buffer: ArgusCoreBuffer) -> Data {
      defer { argus_core_buffer_free(buffer) }
      guard let pointer = buffer.ptr, buffer.len > 0 else { return Data() }
      return Data(bytes: pointer, count: buffer.len)
    }

    private static func failure(_ status: Int32, _ output: Data) -> ArgusCoreError {
      let parsed = (try? JSONSerialization.jsonObject(with: output, options: [])) as? [String: Any]
      return ArgusCoreError(status: status, message: (parsed?["error"] as? String) ?? "no message")
    }
  #endif

  /// Opens (creating if needed) the queue file. Throws when the core is not linked, its ABI is
  /// another version, or the file cannot be opened (`ARGUS_BUSY`: another handle has it).
  public static func open(path: String, sdkName: String, sdkVersion: String, environment: String) throws
    -> ArgusCoreQueue
  {
    #if canImport(ArgusCoreFFI)
      let abi = argus_core_abi_version()
      guard abi == expectedAbiVersion else {
        throw ArgusCoreError(status: -1, message: "ABI \(abi), expected \(expectedAbiVersion)")
      }
      var config: [String: Any] = ["path": path, "sdk": ["name": sdkName, "version": sdkVersion]]
      if !environment.isEmpty { config["environment"] = environment }
      let request = try JSONSerialization.data(withJSONObject: config, options: [])
      var handle: UInt64 = 0
      var out = ArgusCoreBuffer(ptr: nil, len: 0, cap: 0)
      let status = request.withUnsafeBytes { bytes in
        argus_core_open(bytes.bindMemory(to: UInt8.self).baseAddress, bytes.count, &handle, &out)
      }
      let output = take(out)
      guard status == ARGUS_OK, handle != 0 else { throw failure(status, output) }
      return ArgusCoreQueue(handle: handle)
    #else
      throw ArgusCoreError(status: -1, message: "the Rust core is not linked into this binary")
    #endif
  }

  public func call(_ operation: UInt32, _ request: Data) throws -> Data {
    #if canImport(ArgusCoreFFI)
      var out = ArgusCoreBuffer(ptr: nil, len: 0, cap: 0)
      let status = request.withUnsafeBytes { bytes in
        argus_core_call(handle, operation, bytes.bindMemory(to: UInt8.self).baseAddress, bytes.count, &out)
      }
      let output = ArgusCoreQueue.take(out)
      guard status == ARGUS_OK else { throw ArgusCoreQueue.failure(status, output) }
      return output
    #else
      throw ArgusCoreError(status: -1, message: "the Rust core is not linked into this binary")
    #endif
  }
}
