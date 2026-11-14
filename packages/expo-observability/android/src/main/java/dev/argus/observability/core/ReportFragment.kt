package dev.argus.observability.core

/** The crashed run's own descriptor + sidecar. Never the live run's. */
class CrashedRun(val meta: RunMeta?, val recovery: ContextSnapshotCodec.Recovery?)

/**
 * Builds the wire-v1 crash event fragment handed to JS (`DrainedReport` in src/types.ts).
 * Pure: mirrors ios/Core/ReportFragment.swift.
 */
object ReportFragment {
  const val DISPOSITION_CRASH = "crash"
  const val DISPOSITION_DUPLICATE = "duplicate"
  const val DISPOSITION_OBSERVATION = "observation"

  class Input(
    val installationId: String,
    val processRunId: String?,
    val collectorReportId: String,
    val occurredAtMs: Long,
    val platform: String,
    val report: Map<String, Any?>,
    val run: CrashedRun,
    /** Revision that was current in memory when the handler ran; null when unknown (exit-info). */
    val revisionAtCrash: Long? = null,
    val disposition: String = DISPOSITION_CRASH,
    val duplicateOfEventId: String? = null,
    val extraUncertainReasons: List<String> = emptyList(),
    /**
     * Build identity recorded by the collector itself; used only when the crashed run left neither
     * a sidecar nor a descriptor (crash within the first milliseconds of the process).
     */
    val fallbackArtifactSetId: String? = null,
    val fallbackRelease: String? = null
  )

  fun uncertainReasons(input: Input): List<String> {
    val reasons = ArrayList(input.extraUncertainReasons)
    if (input.processRunId == null) reasons.add("run_unknown")
    val recovery = input.run.recovery
    if (recovery != null) {
      if (recovery.otherSlotInvalid) reasons.add("torn_context_slot")
      if (input.revisionAtCrash != null && input.revisionAtCrash > recovery.snapshot.contextRevision) {
        reasons.add("context_newer_than_persisted")
      }
    } else if (input.processRunId != null && input.revisionAtCrash != 0L) {
      // No sidecar. A loss only if the run had context to lose: an uncaught record that saw
      // revision 0 died before native start wrote revision 1, i.e. before JavaScript could set
      // anything; its build identity comes from the record itself. (Exit records carry no
      // revision: null stays uncertain.)
      reasons.add("context_missing")
    }
    return reasons
  }

  fun build(input: Input): Map<String, Any?> {
    val eventId = EventId.crashEventId(input.installationId, input.processRunId, input.collectorReportId)
    val snapshot = input.run.recovery?.snapshot
    val meta = input.run.meta
    val reasons = uncertainReasons(input)

    val out = LinkedHashMap<String, Any?>()
    out["event_id"] = eventId
    out["occurred_at"] = ArgusTime.iso8601(input.occurredAtMs)
    if (input.processRunId != null) out["process_run_id"] = input.processRunId
    putIfPresent(out, "session_id", snapshot?.sessionId)
    putIfPresent(out, "operation_id", snapshot?.operationId)
    putIfPresent(out, "subject_id", snapshot?.subjectId)
    putIfPresent(out, "artifact_set_id", firstNonEmpty(snapshot?.artifactSetId, meta?.artifactSetId, input.fallbackArtifactSetId))
    putIfPresent(out, "release", firstNonEmpty(snapshot?.release, meta?.release, input.fallbackRelease))
    out["platform"] = input.platform
    if (meta != null) {
      out["device"] = meta.deviceWire()
      out["app"] = meta.appWire()
    }
    out["report"] = input.report

    val crashContext = LinkedHashMap<String, Any?>()
    crashContext["context_revision"] = snapshot?.contextRevision ?: 0L
    if (snapshot != null) crashContext["context_persisted_at"] = ArgusTime.iso8601(snapshot.updatedAtMs)
    crashContext["identity_epoch"] = snapshot?.identityEpoch ?: 0L
    crashContext["collector_report_id"] = input.collectorReportId
    crashContext["installation_id"] = input.installationId
    crashContext["uncertain"] = reasons.isNotEmpty()
    out["crash_context"] = crashContext

    out["disposition"] = input.disposition
    if (input.duplicateOfEventId != null) out["duplicate_of_event_id"] = input.duplicateOfEventId
    if (reasons.isNotEmpty()) out["uncertain_reasons"] = reasons
    return out
  }

  private fun firstNonEmpty(vararg values: String?): String? = values.firstOrNull { !it.isNullOrEmpty() }

  private fun putIfPresent(out: MutableMap<String, Any?>, key: String, value: String?) {
    if (!value.isNullOrEmpty()) out[key] = value
  }
}
