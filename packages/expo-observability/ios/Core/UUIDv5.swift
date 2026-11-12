// Deterministic crash event ids (wire-v1 §5).

import CryptoKit
import Foundation

public enum ArgusEventId {
  /// RFC 4122 URL namespace, fixed by wire-v1.
  public static let namespace = "6ba7b811-9dad-11d1-80b4-00c04fd430c8"
  /// Placeholder used in the name when the crashed run could not be identified.
  public static let unknownRun = "unknown"

  /// UUIDv5(namespace, "<installation_id>/<process_run_id>/<collector_report_id>"), lowercase.
  public static func crashEventId(installationId: String, processRunId: String?, collectorReportId: String) -> String {
    let run = (processRunId?.isEmpty ?? true) ? unknownRun : processRunId!
    return uuidV5(namespace: namespace, name: "\(installationId)/\(run)/\(collectorReportId)")
  }

  public static func uuidV5(namespace: String, name: String) -> String {
    var input = uuidBytes(namespace) ?? [UInt8](repeating: 0, count: 16)
    input.append(contentsOf: Array(name.utf8))
    var hash = Array(Insecure.SHA1.hash(data: Data(input)).prefix(16))
    hash[6] = (hash[6] & 0x0F) | 0x50
    hash[8] = (hash[8] & 0x3F) | 0x80
    let hex = hash.map { byte -> String in
      let s = String(byte, radix: 16)
      return s.count == 1 ? "0" + s : s
    }
    return [hex[0..<4], hex[4..<6], hex[6..<8], hex[8..<10], hex[10..<16]]
      .map { $0.joined() }
      .joined(separator: "-")
  }

  static func uuidBytes(_ uuid: String) -> [UInt8]? {
    let hex = Array(uuid.replacingOccurrences(of: "-", with: ""))
    guard hex.count == 32 else { return nil }
    var out = [UInt8]()
    out.reserveCapacity(16)
    var i = 0
    while i < 32 {
      guard let byte = UInt8(String(hex[i...(i + 1)]), radix: 16) else { return nil }
      out.append(byte)
      i += 2
    }
    return out
  }
}

public enum ArgusTime {
  /// RFC 3339 UTC with millisecond precision, e.g. 2026-11-12T09:59:58.120Z. Pure arithmetic
  /// (no DateFormatter) so it is identical on every platform/locale.
  public static func iso8601(ms: Int64) -> String {
    var seconds = ms / 1000
    var millis = ms % 1000
    if millis < 0 { millis += 1000; seconds -= 1 }
    var days = seconds / 86_400
    var rem = seconds % 86_400
    if rem < 0 { rem += 86_400; days -= 1 }
    // Civil-from-days (Howard Hinnant).
    let z = days + 719_468
    let era = (z >= 0 ? z : z - 146_096) / 146_097
    let doe = z - era * 146_097
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100)
    let mp = (5 * doy + 2) / 153
    let day = doy - (153 * mp + 2) / 5 + 1
    let month = mp < 10 ? mp + 3 : mp - 9
    let year = yoe + era * 400 + (month <= 2 ? 1 : 0)
    return String(
      format: "%04lld-%02lld-%02lldT%02lld:%02lld:%02lld.%03lldZ",
      year, month, day, rem / 3600, (rem % 3600) / 60, rem % 60, millis)
  }

  /// Parses the RFC 3339 forms KSCrash writes ("…T12:00:00Z", "…T12:00:00.123456Z"). Returns unix ms.
  public static func parseRFC3339(_ s: String) -> Int64? {
    let chars = Array(s.utf8)
    guard chars.count >= 20, chars[4] == 0x2D, chars[7] == 0x2D, chars[10] == 0x54 || chars[10] == 0x74,
      chars[13] == 0x3A, chars[16] == 0x3A
    else { return nil }
    func num(_ from: Int, _ to: Int) -> Int64? {
      var v: Int64 = 0
      for i in from..<to {
        guard chars[i] >= 0x30, chars[i] <= 0x39 else { return nil }
        v = v * 10 + Int64(chars[i] - 0x30)
      }
      return v
    }
    guard let year = num(0, 4), let month = num(5, 7), let day = num(8, 10),
      let hour = num(11, 13), let minute = num(14, 16), let second = num(17, 19),
      (1...12).contains(month), (1...31).contains(day)
    else { return nil }
    var index = 19
    var millis: Int64 = 0
    if index < chars.count, chars[index] == 0x2E {
      index += 1
      var digits = 0
      while index < chars.count, chars[index] >= 0x30, chars[index] <= 0x39 {
        if digits < 3 { millis = millis * 10 + Int64(chars[index] - 0x30) }
        digits += 1
        index += 1
      }
      guard digits > 0 else { return nil }
      var pad = digits
      while pad < 3 { millis *= 10; pad += 1 }
    }
    guard index < chars.count else { return nil }
    var offsetSeconds: Int64 = 0
    if chars[index] == 0x5A || chars[index] == 0x7A {
      guard index + 1 == chars.count else { return nil }
    } else if chars[index] == 0x2B || chars[index] == 0x2D {
      guard index + 6 == chars.count, chars[index + 3] == 0x3A,
        let oh = num(index + 1, index + 3), let om = num(index + 4, index + 6)
      else { return nil }
      offsetSeconds = (oh * 3600 + om * 60) * (chars[index] == 0x2D ? -1 : 1)
    } else {
      return nil
    }
    // Days-from-civil (Howard Hinnant).
    let y = month <= 2 ? year - 1 : year
    let era = (y >= 0 ? y : y - 399) / 400
    let yoe = y - era * 400
    let doy = (153 * (month > 2 ? month - 3 : month + 9) + 2) / 5 + day - 1
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy
    let days = era * 146_097 + doe - 719_468
    let seconds = days * 86_400 + hour * 3600 + minute * 60 + second - offsetSeconds
    return seconds * 1000 + millis
  }
}
