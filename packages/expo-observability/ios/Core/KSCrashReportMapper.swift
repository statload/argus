// Maps a decoded KSCrash report dictionary to what the fragment builder needs.
// Pure (Foundation only): no KSCrash import, so it is unit-testable with fixture JSON.
//
// The payload stays raw KSCrash JSON — the server owns parsing — with two local privacy
// reductions applied before the report ever reaches JS:
//   * crash.threads[].stack.contents   (raw hex dump of stack memory; KSCrash writes it unconditionally)
//   * crash.threads[].notable_addresses (only present if memory introspection were enabled)

import Foundation

public enum KSCrashReportMapper {
  public static let format = "kscrash_json"
  public static let userKeyRunId = "argus_process_run_id"
  public static let userKeyRevision = "argus_context_revision"
  public static let userKeyArtifactSetId = "argus_artifact_set_id"
  public static let userKeyRelease = "argus_release"
  /// Crash events may be 512 KiB serialized (wire-v1 §1); leave room for the envelope fields.
  public static let defaultMaxPayloadBytes = 448 * 1024

  public struct Extracted {
    public let collectorReportId: String
    public let reportVersion: String
    public let occurredAtMs: Int64?
    public let collectorRunId: String?
    public let argusRunId: String?
    public let revisionAtCrash: UInt64?
    /// Build identity captured at collector install; fallback when the run's sidecar is missing.
    public let argusArtifactSetId: String?
    public let argusRelease: String?
    public let payload: [String: Any]
    public let trimmed: Bool
    public let payloadBytes: Int
  }

  public static func extract(
    report: [String: Any], storeId: Int64, maxPayloadBytes: Int = defaultMaxPayloadBytes
  ) -> Extracted {
    let info = report["report"] as? [String: Any] ?? [:]
    let user = report["user"] as? [String: Any] ?? [:]

    let reportId = (info["id"] as? String).flatMap { $0.isEmpty ? nil : $0 } ?? "kscrash-store-\(storeId)"
    let version = versionString(info["version"])

    var occurred: Int64?
    if let text = info["timestamp"] as? String {
      occurred = ArgusTime.parseRFC3339(text)
    } else if let number = info["timestamp"] as? NSNumber {
      occurred = normalizeEpoch(number.int64Value)
    }

    var runId = user[userKeyRunId] as? String
    if let candidate = runId, !ArgusPaths.isSafeRunId(candidate) { runId = nil }
    let revision = (user[userKeyRevision] as? NSNumber)?.uint64Value

    var payload = (jsonSafe(stripMemory(report), depth: 0) as? [String: Any]) ?? [:]
    var bytes = serializedSize(payload)
    var trimmed = false
    if bytes > maxPayloadBytes {
      payload = dropNonCrashedThreads(payload)
      bytes = serializedSize(payload)
      trimmed = true
    }

    return Extracted(
      collectorReportId: reportId, reportVersion: version, occurredAtMs: occurred,
      collectorRunId: info["run_id"] as? String, argusRunId: runId?.lowercased(),
      revisionAtCrash: revision, argusArtifactSetId: user[userKeyArtifactSetId] as? String,
      argusRelease: user[userKeyRelease] as? String, payload: payload, trimmed: trimmed, payloadBytes: bytes)
  }

  static func versionString(_ value: Any?) -> String {
    if let s = value as? String, !s.isEmpty { return s }
    if let d = value as? [String: Any], let major = d["major"] as? NSNumber {
      let minor = (d["minor"] as? NSNumber)?.intValue ?? 0
      return "\(major.intValue).\(minor)"
    }
    return "unknown"
  }

  /// Raw numeric timestamps: seconds (legacy), milliseconds or microseconds (3.3.0+).
  static func normalizeEpoch(_ value: Int64) -> Int64 {
    if value > 100_000_000_000_000 { return value / 1000 }  // µs
    if value > 100_000_000_000 { return value }  // ms
    return value * 1000  // s
  }

  static func serializedSize(_ payload: [String: Any]) -> Int {
    guard JSONSerialization.isValidJSONObject(payload),
      let data = try? JSONSerialization.data(withJSONObject: payload, options: [])
    else { return Int.max }
    return data.count
  }

  static func mapThreads(_ report: [String: Any], _ transform: ([[String: Any]]) -> [[String: Any]]) -> [String: Any] {
    var out = report
    if var crash = out["crash"] as? [String: Any], let threads = crash["threads"] as? [[String: Any]] {
      crash["threads"] = transform(threads)
      out["crash"] = crash
    }
    if let recrash = out["recrash_report"] as? [String: Any] {
      out["recrash_report"] = mapThreads(recrash, transform)
    }
    return out
  }

  public static func stripMemory(_ report: [String: Any]) -> [String: Any] {
    mapThreads(report) { threads in
      threads.map { thread in
        var t = thread
        t.removeValue(forKey: "notable_addresses")
        if var stack = t["stack"] as? [String: Any] {
          stack.removeValue(forKey: "contents")
          t["stack"] = stack
        }
        return t
      }
    }
  }

  static func dropNonCrashedThreads(_ report: [String: Any]) -> [String: Any] {
    mapThreads(report) { threads in
      threads.filter { ($0["crashed"] as? NSNumber)?.boolValue == true }
    }
  }

  /// Makes a decoded report safe for JSON / the JS bridge (dates, data, non-finite numbers).
  static func jsonSafe(_ value: Any, depth: Int) -> Any? {
    if depth > 48 { return nil }
    if let s = value as? String { return s }
    if let dict = value as? [String: Any] {
      var out = [String: Any](minimumCapacity: dict.count)
      for (key, item) in dict {
        if let safe = jsonSafe(item, depth: depth + 1) { out[key] = safe }
      }
      return out
    }
    if let list = value as? [Any] {
      return list.compactMap { jsonSafe($0, depth: depth + 1) }
    }
    if let number = value as? NSNumber {
      if CFGetTypeID(number) == CFBooleanGetTypeID() { return number.boolValue }
      if CFNumberIsFloatType(number), !number.doubleValue.isFinite { return nil }
      return number
    }
    if value is NSNull { return NSNull() }
    if let date = value as? Date { return ArgusTime.iso8601(ms: Int64(date.timeIntervalSince1970 * 1000)) }
    if let data = value as? Data { return data.base64EncodedString() }
    return String(describing: value)
  }
}
