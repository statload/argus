package dev.argus.observability.core

import java.util.zip.CRC32
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** Plain-JVM JUnit 4 tests for the fatal-path record codec and exit-info dedup. */
class UncaughtAndExitInfoTest {
  private fun encode(throwable: Throwable, buffer: ByteArray = ByteArray(UncaughtRecordCodec.BUFFER_SIZE)): ByteArray {
    val length = UncaughtRecordCodec.encode(
      buffer, CRC32(), 1_794_477_600_000L, 4321, 7, 2, "main", "com.example.app", "android-1.2.0-34", "app@1.2.0+34", throwable
    )
    return buffer.copyOf(length)
  }

  @Test fun recordRoundTripWithCauseChain() {
    val root = IllegalStateException("root cause ğ 😀")
    val thrown = RuntimeException("outer", root)
    val record = UncaughtRecordCodec.decode(encode(thrown))!!
    assertEquals(1_794_477_600_000L, record.timestampMs)
    assertEquals(4321, record.pid)
    assertEquals(7L, record.contextRevisionAtCrash)
    assertEquals("main", record.threadName)
    assertEquals("com.example.app", record.processName)
    assertEquals("android-1.2.0-34", record.artifactSetId)
    assertEquals("app@1.2.0+34", record.release)
    assertFalse(record.truncated)
    assertEquals(2, record.exceptions.size)
    assertEquals("java.lang.RuntimeException", record.exceptions[0].className)
    assertEquals("outer", record.exceptions[0].message)
    assertEquals("root cause ğ 😀", record.exceptions[1].message)
    val top = record.exceptions[1].frames[0]
    assertEquals(UncaughtAndExitInfoTest::class.java.name, top.className)
    assertEquals("recordRoundTripWithCauseChain", top.method)
    assertEquals("UncaughtAndExitInfoTest.kt", top.file)
    assertTrue(top.line > 0)

    val payload = UncaughtRecordCodec.toPayload(record)
    assertEquals(mapOf("name" to "main", "id" to 2L), payload["thread"])
    assertEquals(4321, payload["pid"])
    val first = (payload["exceptions"] as List<*>)[0] as Map<*, *>
    assertEquals("java.lang.RuntimeException", first["class"])
    assertEquals(setOf("class", "method", "file", "line"), ((first["frames"] as List<*>)[0] as Map<*, *>).keys)
  }

  @Test fun chainAndBufferAreBounded() {
    var chain: Throwable = Exception("e0")
    for (i in 1..40) chain = Exception("e$i", chain)
    val record = UncaughtRecordCodec.decode(encode(chain))!!
    assertEquals(UncaughtRecordCodec.MAX_EXCEPTIONS, record.exceptions.size)
    assertTrue(record.truncated)
    assertEquals("e40", record.exceptions[0].message)

    // A buffer far too small for the stack still yields a valid, checksummed, truncated record.
    val small = UncaughtRecordCodec.decode(encode(RuntimeException("x".repeat(10_000)), ByteArray(4096)))!!
    assertTrue(small.truncated)
    assertTrue(small.exceptions.isNotEmpty())
    assertEquals(UncaughtRecordCodec.MAX_MESSAGE_BYTES, small.exceptions[0].message!!.length)
  }

  @Test fun selfReferentialCauseTerminates() {
    val a = Exception("a")
    val b = Exception("b", a)
    a.initCause(b)
    val record = UncaughtRecordCodec.decode(encode(b))!!
    assertEquals(listOf("b", "a"), record.exceptions.map { it.message })
  }

  @Test fun tornOrCorruptRecordIsRejected() {
    val bytes = encode(RuntimeException("boom"))
    assertNull(UncaughtRecordCodec.decode(bytes.copyOf(bytes.size - 10)))
    assertNull(UncaughtRecordCodec.decode(ByteArray(0)))
    val flipped = bytes.copyOf()
    flipped[bytes.size / 2] = (flipped[bytes.size / 2].toInt() xor 0x40).toByte()
    assertNull(UncaughtRecordCodec.decode(flipped))
    val version = bytes.copyOf()
    version[4] = 9
    assertNull(UncaughtRecordCodec.decode(version))
    assertNotNull(UncaughtRecordCodec.decode(bytes))
  }

  // ---- exit-info dedup -------------------------------------------------------------------------

  private val t0 = 1_794_477_600_000L
  private fun exit(reason: Int, at: Long = t0 + 400, pid: Int = 4321, process: String = "com.example.app") =
    ExitRecord(reasonCode = reason, timestampMs = at, pid = pid, processName = process)
  private fun candidate(id: String = "event-1", at: Long = t0, pid: Int = 4321, process: String = "com.example.app", runStart: Long? = t0 - 60_000) =
    UncaughtCandidate(id, pid, process, at, runStart)

  @Test fun sameCrashIsMatchedExactlyOnce() {
    val match = ExitInfoDedup.match(exit(ExitInfoPolicy.REASON_CRASH), listOf(candidate()))
    assertEquals(ExitInfoDedup.Match.Same("event-1"), match)
    // The same candidate cannot absorb a second exit record.
    val again = ExitInfoDedup.match(exit(ExitInfoPolicy.REASON_CRASH), listOf(candidate()), setOf("event-1"))
    assertTrue(again is ExitInfoDedup.Match.Ambiguous)
  }

  @Test fun pidAloneIsNotEnough() {
    val crash = exit(ExitInfoPolicy.REASON_CRASH)
    // Same pid, other process name → unrelated.
    assertEquals(ExitInfoDedup.Match.None, ExitInfoDedup.match(crash, listOf(candidate(process = "com.example.app:remote"))))
    // Same pid + process, but hours apart (pid reuse) → unrelated.
    assertEquals(ExitInfoDedup.Match.None, ExitInfoDedup.match(crash, listOf(candidate(at = t0 - 3_600_000))))
    // Same pid + process + time, but the candidate's run started AFTER the process died → unrelated.
    assertEquals(ExitInfoDedup.Match.None, ExitInfoDedup.match(crash, listOf(candidate(runStart = t0 + 30_000))))
    // Different pid → unrelated.
    assertEquals(ExitInfoDedup.Match.None, ExitInfoDedup.match(crash, listOf(candidate(pid = 99))))
  }

  @Test fun ambiguousMatchesAreNeverPromotedToSame() {
    val crash = exit(ExitInfoPolicy.REASON_CRASH, at = t0 + 30_000) // 30 s after the handler ran
    val loose = ExitInfoDedup.match(crash, listOf(candidate()))
    assertEquals(ExitInfoDedup.Match.Ambiguous("outside_strict_time_window"), loose)
    val two = ExitInfoDedup.match(exit(ExitInfoPolicy.REASON_CRASH), listOf(candidate("a"), candidate("b", at = t0 + 100)))
    assertEquals(ExitInfoDedup.Match.Ambiguous("multiple_candidates"), two)
  }

  @Test fun onlyJavaCrashReasonCanMatchAndOsKillsAreNeverCrashes() {
    for (reason in listOf(ExitInfoPolicy.REASON_CRASH_NATIVE, ExitInfoPolicy.REASON_ANR, ExitInfoPolicy.REASON_LOW_MEMORY)) {
      assertEquals(ExitInfoDedup.Match.None, ExitInfoDedup.match(exit(reason), listOf(candidate())))
    }
    assertEquals(ExitInfoPolicy.Kind.CRASH, ExitInfoPolicy.kind(ExitInfoPolicy.REASON_CRASH))
    assertEquals(ExitInfoPolicy.Kind.CRASH, ExitInfoPolicy.kind(ExitInfoPolicy.REASON_CRASH_NATIVE))
    for (reason in listOf(
      ExitInfoPolicy.REASON_ANR, ExitInfoPolicy.REASON_LOW_MEMORY, ExitInfoPolicy.REASON_SIGNALED,
      ExitInfoPolicy.REASON_EXCESSIVE_RESOURCE_USAGE, ExitInfoPolicy.REASON_INITIALIZATION_FAILURE
    )) {
      assertEquals(ExitInfoPolicy.Kind.OBSERVATION, ExitInfoPolicy.kind(reason))
    }
    for (reason in listOf(
      ExitInfoPolicy.REASON_USER_REQUESTED, ExitInfoPolicy.REASON_USER_STOPPED, ExitInfoPolicy.REASON_EXIT_SELF,
      ExitInfoPolicy.REASON_PACKAGE_UPDATED, ExitInfoPolicy.REASON_PERMISSION_CHANGE, ExitInfoPolicy.REASON_UNKNOWN,
      ExitInfoPolicy.REASON_DEPENDENCY_DIED, ExitInfoPolicy.REASON_FREEZER, ExitInfoPolicy.REASON_OTHER, 99
    )) {
      assertEquals(ExitInfoPolicy.Kind.IGNORE, ExitInfoPolicy.kind(reason))
    }
    assertEquals("CRASH_NATIVE", ExitInfoPolicy.name(5))
    assertEquals("exit:4321:${t0 + 400}:5", exit(5).collectorReportId)
  }

  @Test fun exitRecordIsJoinedToTheRunThatOwnedThePid() {
    val runs = listOf(
      RunWindow("run-old", 4321, "com.example.app", t0 - 86_400_000), // same pid, a day earlier (pid reuse)
      RunWindow("run-crashed", 4321, "com.example.app", t0 - 60_000),
      RunWindow("run-other-process", 4321, "com.example.app:remote", t0 - 50_000),
      RunWindow("run-after", 4321, "com.example.app", t0 + 60_000),
      RunWindow("run-current", 4321, "com.example.app", t0 - 10)
    )
    val crash = exit(ExitInfoPolicy.REASON_CRASH_NATIVE)
    assertEquals("run-crashed", ExitInfoDedup.resolveRun(crash, runs, "run-current")?.processRunId)
    assertNull(ExitInfoDedup.resolveRun(exit(ExitInfoPolicy.REASON_CRASH_NATIVE, pid = 1), runs, "run-current"))
  }

  @Test fun crashOfARunThatNeverHadContextIsCertainWithoutSidecar() {
    val fragment = ReportFragment.build(
      ReportFragment.Input(
        installationId = "11111111-2222-4333-8444-555555555555",
        processRunId = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee", collectorReportId = "uncaught:4321:$t0",
        occurredAtMs = t0, platform = "android", report = mapOf("format" to "argus_android_uncaught"),
        run = CrashedRun(null, null), revisionAtCrash = 0L
      )
    )
    assertNull(fragment["uncertain_reasons"])
    assertEquals(false, (fragment["crash_context"] as Map<*, *>)["uncertain"])
  }

  @Test fun crashBeforeRunDescriptorExistsStillCarriesBuildIdentity() {
    val record = UncaughtRecordCodec.decode(encode(RuntimeException("early")))!!
    val fragment = ReportFragment.build(
      ReportFragment.Input(
        installationId = "11111111-2222-4333-8444-555555555555",
        processRunId = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee", collectorReportId = "uncaught:4321:$t0",
        occurredAtMs = record.timestampMs, platform = "android", report = mapOf("format" to "argus_android_uncaught"),
        run = CrashedRun(null, null), revisionAtCrash = record.contextRevisionAtCrash,
        fallbackArtifactSetId = record.artifactSetId, fallbackRelease = record.release
      )
    )
    assertEquals("android-1.2.0-34", fragment["artifact_set_id"])
    assertEquals("app@1.2.0+34", fragment["release"])
    assertEquals(listOf("context_missing"), fragment["uncertain_reasons"])
  }

  @Test fun duplicateFragmentNeverLooksLikeASecondCrash() {
    val fragment = ReportFragment.build(
      ReportFragment.Input(
        installationId = "11111111-2222-4333-8444-555555555555", processRunId = null,
        collectorReportId = "exit:4321:1794477600400:4", occurredAtMs = t0 + 400, platform = "android",
        report = mapOf("format" to "android_exit_info"), run = CrashedRun(null, null),
        disposition = ReportFragment.DISPOSITION_DUPLICATE, duplicateOfEventId = "event-1"
      )
    )
    assertEquals("duplicate", fragment["disposition"])
    assertEquals("event-1", fragment["duplicate_of_event_id"])
    assertNull(fragment["process_run_id"])
    assertEquals(listOf("run_unknown"), fragment["uncertain_reasons"])
  }
}
