// On-disk layout shared by every run of one installation:
//
//   <root>/installation_id          lowercase UUID, created once
//   <root>/identity_epoch           decimal counter, bumped on logout / subject change
//   <root>/runs/<process_run_id>/run.json     immutable run descriptor (written once)
//   <root>/runs/<process_run_id>/context.bin  two-slot ACTX sidecar (ContextStore)
//   <root>/kscrash/                 KSCrash install path (iOS only)
//
// There is deliberately no global "last context" file: a report is only ever joined with the
// sidecar inside the directory of the run that produced it.

import Foundation

public struct RunDevice: Codable, Equatable {
  public var os: String
  public var osVersion: String
  public var model: String
  public var arch: String
  public var apiLevel: Int?

  public init(os: String, osVersion: String, model: String, arch: String, apiLevel: Int? = nil) {
    self.os = os
    self.osVersion = osVersion
    self.model = model
    self.arch = arch
    self.apiLevel = apiLevel
  }

  public var wire: [String: Any] {
    var out: [String: Any] = ["os": os, "os_version": osVersion, "model": model, "arch": arch]
    if let apiLevel = apiLevel { out["api_level"] = apiLevel }
    return out
  }
}

public struct RunApp: Codable, Equatable {
  public var version: String
  public var build: String

  public init(version: String, build: String) {
    self.version = version
    self.build = build
  }

  public var wire: [String: Any] { ["version": version, "build": build] }
}

public struct RunMeta: Codable, Equatable {
  public var v: Int = 1
  public var processRunId: String
  public var startedAtMs: Int64
  public var pid: Int32
  public var processName: String
  public var platform: String
  /// Build identity known natively at process start (Info.plist / manifest meta-data).
  public var artifactSetId: String
  public var release: String
  /// The collector's own run id (KSCrash `report.run_id`), used as a fallback join key.
  public var collectorRunId: String?
  public var device: RunDevice
  public var app: RunApp

  public init(
    processRunId: String, startedAtMs: Int64, pid: Int32, processName: String, platform: String,
    artifactSetId: String, release: String, collectorRunId: String?, device: RunDevice, app: RunApp
  ) {
    self.processRunId = processRunId
    self.startedAtMs = startedAtMs
    self.pid = pid
    self.processName = processName
    self.platform = platform
    self.artifactSetId = artifactSetId
    self.release = release
    self.collectorRunId = collectorRunId
    self.device = device
    self.app = app
  }
}

public struct ArgusPaths {
  public let root: URL

  public init(root: URL) { self.root = root }

  public var installationIdFile: URL { root.appendingPathComponent("installation_id") }
  public var identityEpochFile: URL { root.appendingPathComponent("identity_epoch") }
  public var runsDir: URL { root.appendingPathComponent("runs", isDirectory: true) }
  public var collectorDir: URL { root.appendingPathComponent("kscrash", isDirectory: true) }
  /// The Rust core's queue (opt-in, docs/adr/0009-mobile-rust-core.md).
  public var coreDir: URL { root.appendingPathComponent("core", isDirectory: true) }
  public var coreQueueFile: URL { coreDir.appendingPathComponent("queue.log") }
  /// Written when a JS SDK of this installation claims the native queue; says whether crash
  /// reports may be moved into it before JavaScript starts (`ArgusCapture.claimMovesReports`).
  public var coreClaimedFile: URL { coreDir.appendingPathComponent("claimed") }
  /// The user's telemetry consent as the JS SDK last set it (`granted` / `withheld`); absent when
  /// the app never used consent. Read before JavaScript starts.
  public var consentFile: URL { root.appendingPathComponent("consent") }

  public func runDir(_ runId: String) -> URL { runsDir.appendingPathComponent(runId, isDirectory: true) }
  public func runMetaFile(_ runId: String) -> URL { runDir(runId).appendingPathComponent("run.json") }
  public func contextFile(_ runId: String) -> URL { runDir(runId).appendingPathComponent("context.bin") }
  /// Consent of one run: inherited from `consentFile` at start, updated when it changes.
  public func runConsentFile(_ runId: String) -> URL { runDir(runId).appendingPathComponent("consent") }

  /// Run ids are used as directory names; only canonical UUID characters are accepted.
  public static func isSafeRunId(_ id: String) -> Bool {
    guard id.count == 36 else { return false }
    return id.utf8.allSatisfy { c in
      (c >= 0x30 && c <= 0x39) || (c >= 0x61 && c <= 0x66) || (c >= 0x41 && c <= 0x46) || c == 0x2D
    }
  }
}

/// Consent rules for native crash reports, shared by the drain and the core's before-JS path.
public enum ConsentPolicy {
  public static let granted = "granted"
  public static let withheld = "withheld"

  public static func encode(granted: Bool) -> Data {
    Data(((granted ? ConsentPolicy.granted : ConsentPolicy.withheld) + "\n").utf8)
  }

  /// `granted`, `withheld`, or nil when the file is absent / unreadable / not one of the two.
  public static func read(_ url: URL) -> String? {
    guard let data = try? Data(contentsOf: url) else { return nil }
    let text = String(decoding: data, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines)
    return text == granted || text == withheld ? text : nil
  }

  /// A report is deleted unsent when consent is withheld now, or was withheld when its run ended.
  /// Nothing recorded means the app does not use consent: the report is sent as before.
  public static func mustDelete(current: String?, run: String?) -> Bool {
    current == withheld || run == withheld
  }
}

public enum AtomicFile {
  /// write tmp → fsync → rename. The destination is either the old or the new content, never torn.
  public static func write(_ data: Data, to url: URL) throws {
    let tmp = url.deletingLastPathComponent()
      .appendingPathComponent(".\(url.lastPathComponent).\(getpid()).tmp")
    let fd = open(tmp.path, O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, 0o600)
    guard fd >= 0 else { throw ContextStoreError.open(errno) }
    var failure: Error?
    data.withUnsafeBytes { raw in
      var written = 0
      while written < raw.count {
        let n = Darwin.write(fd, raw.baseAddress!.advanced(by: written), raw.count - written)
        if n < 0 {
          if errno == EINTR { continue }
          failure = ContextStoreError.write(errno)
          return
        }
        written += n
      }
    }
    if failure == nil, fsync(fd) != 0 { failure = ContextStoreError.sync(errno) }
    _ = close(fd)
    if let failure = failure {
      unlink(tmp.path)
      throw failure
    }
    if rename(tmp.path, url.path) != 0 {
      let code = errno
      unlink(tmp.path)
      throw ContextStoreError.write(code)
    }
  }
}

public enum RunStore {
  static func encoder() -> JSONEncoder {
    let e = JSONEncoder()
    e.keyEncodingStrategy = .convertToSnakeCase
    e.outputFormatting = [.sortedKeys]
    return e
  }

  static func decoder() -> JSONDecoder {
    let d = JSONDecoder()
    d.keyDecodingStrategy = .convertFromSnakeCase
    return d
  }

  public static func writeMeta(_ meta: RunMeta, paths: ArgusPaths) throws {
    try FileManager.default.createDirectory(at: paths.runDir(meta.processRunId), withIntermediateDirectories: true)
    try AtomicFile.write(try encoder().encode(meta), to: paths.runMetaFile(meta.processRunId))
  }

  public static func readMeta(runId: String, paths: ArgusPaths) -> RunMeta? {
    guard ArgusPaths.isSafeRunId(runId),
      let data = try? Data(contentsOf: paths.runMetaFile(runId)),
      let meta = try? decoder().decode(RunMeta.self, from: data),
      meta.processRunId == runId
    else { return nil }
    return meta
  }

  public static func listRunIds(paths: ArgusPaths) -> [String] {
    let names = (try? FileManager.default.contentsOfDirectory(atPath: paths.runsDir.path)) ?? []
    return names.filter(ArgusPaths.isSafeRunId)
  }

  /// Fallback join: find the run whose collector run id equals `collectorRunId`.
  public static func findRun(collectorRunId: String, paths: ArgusPaths) -> RunMeta? {
    for id in listRunIds(paths: paths) {
      if let meta = readMeta(runId: id, paths: paths), meta.collectorRunId == collectorRunId { return meta }
    }
    return nil
  }

  public static func loadOrCreateInstallationId(paths: ArgusPaths) throws -> String {
    if let text = try? String(contentsOf: paths.installationIdFile, encoding: .utf8) {
      let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
      if ArgusPaths.isSafeRunId(trimmed) { return trimmed }
    }
    let id = UUID().uuidString.lowercased()
    try FileManager.default.createDirectory(at: paths.root, withIntermediateDirectories: true)
    try AtomicFile.write(Data(id.utf8), to: paths.installationIdFile)
    return id
  }

  public static func readIdentityEpoch(paths: ArgusPaths) -> UInt64 {
    guard let text = try? String(contentsOf: paths.identityEpochFile, encoding: .utf8) else { return 0 }
    return UInt64(text.trimmingCharacters(in: .whitespacesAndNewlines)) ?? 0
  }

  public static func writeIdentityEpoch(_ epoch: UInt64, paths: ArgusPaths) throws {
    try AtomicFile.write(Data(String(epoch).utf8), to: paths.identityEpochFile)
  }

  public static func directorySize(_ url: URL) -> Int64 {
    guard
      let walker = FileManager.default.enumerator(
        at: url, includingPropertiesForKeys: [.fileSizeKey, .isRegularFileKey], options: [])
    else { return 0 }
    var total: Int64 = 0
    for case let file as URL in walker {
      if let values = try? file.resourceValues(forKeys: [.fileSizeKey, .isRegularFileKey]),
        values.isRegularFile == true
      {
        total += Int64(values.fileSize ?? 0)
      }
    }
    return total
  }
}

/// Bounded retention of old run directories. Pure decision logic.
public enum RunRetention {
  public struct Entry: Equatable {
    public let runId: String
    public let startedAtMs: Int64
    /// A pending (un-ACKed) report still needs this run's sidecar.
    public let pinned: Bool

    public init(runId: String, startedAtMs: Int64, pinned: Bool) {
      self.runId = runId
      self.startedAtMs = startedAtMs
      self.pinned = pinned
    }
  }

  public static let defaultMaxRuns = 24
  /// The server rejects crashes older than 8 days (`too_old`); 14 days leaves margin for clock skew.
  public static let defaultMaxAgeMs: Int64 = 14 * 24 * 3600 * 1000

  public static func runsToDelete(
    entries: [Entry], currentRunId: String, nowMs: Int64,
    maxRuns: Int = defaultMaxRuns, maxAgeMs: Int64 = defaultMaxAgeMs
  ) -> [String] {
    var delete = [String]()
    var keptUnpinned = 0
    let sorted = entries.filter { $0.runId != currentRunId }.sorted {
      $0.startedAtMs != $1.startedAtMs ? $0.startedAtMs > $1.startedAtMs : $0.runId < $1.runId
    }
    for entry in sorted {
      if nowMs - entry.startedAtMs > maxAgeMs {
        delete.append(entry.runId)  // even when pinned: the report can no longer be accepted
      } else if entry.pinned {
        continue
      } else if keptUnpinned >= maxRuns {
        delete.append(entry.runId)
      } else {
        keptUnpinned += 1
      }
    }
    return delete
  }
}
