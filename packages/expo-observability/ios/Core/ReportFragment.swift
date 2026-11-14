// Builds the wire-v1 crash event fragment handed to JS (`DrainedReport` in src/types.ts).
// Pure: every input is passed in; the only context ever used is the crashed run's own sidecar.

import Foundation

public struct CrashedRun {
  public let meta: RunMeta?
  public let recovery: ContextSnapshotCodec.Recovery?

  public init(meta: RunMeta?, recovery: ContextSnapshotCodec.Recovery?) {
    self.meta = meta
    self.recovery = recovery
  }

  public static func load(runId: String?, paths: ArgusPaths) -> CrashedRun {
    guard let runId = runId, ArgusPaths.isSafeRunId(runId) else { return CrashedRun(meta: nil, recovery: nil) }
    return CrashedRun(
      meta: RunStore.readMeta(runId: runId, paths: paths),
      recovery: ContextStore.read(path: paths.contextFile(runId).path, expectedRunId: runId))
  }
}

public enum ReportDisposition: String {
  case crash
  case duplicate
  case observation
}

public enum ReportFragment {
  public struct Input {
    public var installationId: String
    public var processRunId: String?
    public var collectorReportId: String
    public var occurredAtMs: Int64
    public var platform: String
    public var report: [String: Any]
    public var run: CrashedRun
    /// Revision that was current in memory when the process died, if the collector recorded it.
    public var revisionAtCrash: UInt64?
    /// False when the run was found through a fallback join or not at all.
    public var runResolutionCertain: Bool
    public var disposition: ReportDisposition
    public var duplicateOfEventId: String?
    public var extraUncertainReasons: [String]
    public var reportTrimmed: Bool
    /// Build identity recorded by the collector itself; used only when the crashed run left neither
    /// a sidecar nor a descriptor (crash within the first milliseconds of the process).
    public var fallbackArtifactSetId: String?
    public var fallbackRelease: String?

    public init(
      installationId: String, processRunId: String?, collectorReportId: String, occurredAtMs: Int64,
      platform: String, report: [String: Any], run: CrashedRun, revisionAtCrash: UInt64? = nil,
      runResolutionCertain: Bool = true, disposition: ReportDisposition = .crash,
      duplicateOfEventId: String? = nil, extraUncertainReasons: [String] = [], reportTrimmed: Bool = false,
      fallbackArtifactSetId: String? = nil, fallbackRelease: String? = nil
    ) {
      self.installationId = installationId
      self.processRunId = processRunId
      self.collectorReportId = collectorReportId
      self.occurredAtMs = occurredAtMs
      self.platform = platform
      self.report = report
      self.run = run
      self.revisionAtCrash = revisionAtCrash
      self.runResolutionCertain = runResolutionCertain
      self.disposition = disposition
      self.duplicateOfEventId = duplicateOfEventId
      self.extraUncertainReasons = extraUncertainReasons
      self.reportTrimmed = reportTrimmed
      self.fallbackArtifactSetId = fallbackArtifactSetId
      self.fallbackRelease = fallbackRelease
    }
  }

  public static func uncertainReasons(_ input: Input) -> [String] {
    var reasons = input.extraUncertainReasons
    if input.processRunId == nil {
      reasons.append("run_unknown")
    } else if !input.runResolutionCertain {
      reasons.append("run_resolved_by_fallback")
    }
    if let recovery = input.run.recovery {
      if recovery.otherSlotInvalid { reasons.append("torn_context_slot") }
      if let atCrash = input.revisionAtCrash, atCrash > recovery.snapshot.contextRevision {
        reasons.append("context_newer_than_persisted")
      }
    } else if input.processRunId != nil, !(input.runResolutionCertain && (input.revisionAtCrash ?? 0) == 0) {
      // No sidecar. That is a loss only if the run had context to lose: a report that names its
      // own run and saw no context revision at all died before native start wrote revision 1,
      // i.e. before JavaScript could set anything — its context (build identity, from the
      // report itself) is complete. Typical for a crash during application start.
      reasons.append("context_missing")
    }
    return reasons
  }

  public static func build(_ input: Input) -> [String: Any] {
    let eventId = ArgusEventId.crashEventId(
      installationId: input.installationId, processRunId: input.processRunId,
      collectorReportId: input.collectorReportId)
    let snapshot = input.run.recovery?.snapshot
    let meta = input.run.meta
    let reasons = uncertainReasons(input)

    var out: [String: Any] = [
      "event_id": eventId,
      "occurred_at": ArgusTime.iso8601(ms: input.occurredAtMs),
      "platform": input.platform,
      "report": input.report,
      "disposition": input.disposition.rawValue,
    ]
    if let runId = input.processRunId { out["process_run_id"] = runId }
    func put(_ key: String, _ value: String?) {
      if let value = value, !value.isEmpty { out[key] = value }
    }
    put("session_id", snapshot?.sessionId)
    put("operation_id", snapshot?.operationId)
    put("subject_id", snapshot?.subjectId)
    func firstNonEmpty(_ values: String?...) -> String? { values.first { !($0?.isEmpty ?? true) } ?? nil }
    put("artifact_set_id", firstNonEmpty(snapshot?.artifactSetId, meta?.artifactSetId, input.fallbackArtifactSetId))
    put("release", firstNonEmpty(snapshot?.release, meta?.release, input.fallbackRelease))
    if let meta = meta {
      out["device"] = meta.device.wire
      out["app"] = meta.app.wire
    }

    var crashContext: [String: Any] = [
      "context_revision": Int64(clamping: snapshot?.contextRevision ?? 0),
      "identity_epoch": Int64(clamping: snapshot?.identityEpoch ?? 0),
      "collector_report_id": input.collectorReportId,
      "installation_id": input.installationId,
      "uncertain": !reasons.isEmpty,
    ]
    if let snapshot = snapshot {
      crashContext["context_persisted_at"] = ArgusTime.iso8601(ms: snapshot.updatedAtMs)
    }
    out["crash_context"] = crashContext
    if !reasons.isEmpty { out["uncertain_reasons"] = reasons }
    if let duplicate = input.duplicateOfEventId { out["duplicate_of_event_id"] = duplicate }
    if input.reportTrimmed { out["report_trimmed"] = true }
    return out
  }
}
