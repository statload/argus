package dev.argus.observability.core

import java.io.File
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * Plain-JVM JUnit 4 tests (no Android classes, no Robolectric).
 * See README "Verification status" for what has actually been executed.
 */
class ContextSnapshotTest {
  private fun sample(revision: Long, run: String = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee") = ContextSnapshot(
    processRunId = run, sessionId = "session-$revision", operationId = "op-$revision",
    subjectId = "user-7", artifactSetId = "android-1.2.0-34-abcdef", release = "app@1.2.0+34",
    identityEpoch = 3, contextRevision = revision, updatedAtMs = 1_794_477_600_000L + revision
  )

  @Test fun roundTripAndFixedSlotSize() {
    val bytes = ContextSnapshotCodec.encode(sample(17))
    assertEquals(ContextSnapshotCodec.SLOT_SIZE, bytes.size)
    assertArrayEquals("ACTX".toByteArray(), bytes.copyOfRange(0, 4))
    assertEquals(sample(17), ContextSnapshotCodec.decode(bytes).snapshot)
  }

  /** The same snapshot encoded by ios/Core/ContextSnapshot.swift must produce these bytes. */
  @Test fun crossPlatformGoldenBytes() {
    val bytes = ContextSnapshotCodec.encode(
      ContextSnapshot(
        processRunId = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee", sessionId = "s", operationId = "", subjectId = "ğ",
        artifactSetId = "a-1", release = "app@1+2", identityEpoch = 2, contextRevision = 258, updatedAtMs = 1_794_477_600_120L
      )
    )
    assertEquals(GOLDEN_HEX, bytes.copyOfRange(0, GOLDEN_HEX.length / 2).joinToString("") { "%02x".format(it) })
    for (i in GOLDEN_HEX.length / 2 until bytes.size) assertEquals(0, bytes[i].toInt())
  }

  @Test fun checksumFailureIsRejected() {
    val bytes = ContextSnapshotCodec.encode(sample(5))
    bytes[40] = (bytes[40].toInt() xor 1).toByte()
    assertEquals(ContextSnapshotCodec.DecodeError.CHECKSUM_MISMATCH, ContextSnapshotCodec.decode(bytes).error)
    val header = ContextSnapshotCodec.encode(sample(5))
    header[8] = (header[8].toInt() xor 1).toByte()
    assertNull(ContextSnapshotCodec.decode(header).snapshot)
  }

  @Test fun unknownVersionAndMagicAreRejected() {
    val version = ContextSnapshotCodec.encode(sample(5))
    version[4] = 2
    assertEquals(ContextSnapshotCodec.DecodeError.UNSUPPORTED_VERSION, ContextSnapshotCodec.decode(version).error)
    val magic = ContextSnapshotCodec.encode(sample(5))
    magic[0] = 0
    assertEquals(ContextSnapshotCodec.DecodeError.BAD_MAGIC, ContextSnapshotCodec.decode(magic).error)
  }

  @Test fun overlongStringsAreTruncatedOnUtf8Boundary() {
    val decoded = ContextSnapshotCodec.decode(
      ContextSnapshotCodec.encode(sample(1).copy(subjectId = "ğ".repeat(200), release = "r".repeat(5000)))
    ).snapshot!!
    assertEquals("ğ".repeat(64), decoded.subjectId)
    assertEquals(ContextSnapshotCodec.MAX_RELEASE_BYTES, decoded.release.toByteArray().size)
    assertEquals("ğ".repeat(64), ContextSnapshotCodec.clip("ğ".repeat(200), ContextSnapshotCodec.MAX_ID_BYTES))
  }

  @Test fun tornWriteRecoversLastValidRevision() {
    // Slot 0 holds revision 8; slot 1 was being overwritten with revision 9 when the process died:
    // only the first 60 bytes of the new slot reached the disk over the old revision-7 slot.
    val slot0 = ContextSnapshotCodec.encode(sample(8))
    val old1 = ContextSnapshotCodec.encode(sample(7))
    val new1 = ContextSnapshotCodec.encode(sample(9))
    val torn1 = new1.copyOfRange(0, 60) + old1.copyOfRange(60, old1.size)
    val recovered = ContextSnapshotCodec.recover(slot0 + torn1)!!
    assertEquals(sample(8), recovered.snapshot)
    assertEquals(0, recovered.slot)
    assertTrue(recovered.otherSlotInvalid)
  }

  @Test fun truncatedFileAndUnwrittenSlot() {
    val truncated = ContextSnapshotCodec.encode(sample(2)) + ContextSnapshotCodec.encode(sample(3)).copyOfRange(0, 40)
    assertEquals(sample(2), ContextSnapshotCodec.recover(truncated)!!.snapshot)
    val both = ContextSnapshotCodec.encode(sample(4)) + ContextSnapshotCodec.encode(sample(5))
    assertEquals(sample(5), ContextSnapshotCodec.recover(both)!!.snapshot)
    val first = ContextSnapshotCodec.recover(ContextSnapshotCodec.encode(sample(1)))!!
    assertFalse(first.otherSlotInvalid)
    assertNull(ContextSnapshotCodec.recover(ByteArray(2048) { 0xFF.toByte() }))
    assertNull(ContextSnapshotCodec.recover(ByteArray(0)))
  }

  @Test fun slotOfAnotherRunIsNotAccepted() {
    val file = ContextSnapshotCodec.encode(sample(4, run = "11111111-1111-4111-8111-111111111111"))
    assertNull(ContextSnapshotCodec.recover(file, "22222222-2222-4222-8222-222222222222"))
  }

  @Test fun writerAlternatesSlotsEvenWhenRevisionsSkip() {
    val dir = java.nio.file.Files.createTempDirectory("argus-test").toFile()
    try {
      val run = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee"
      val file = File(dir, "context.bin")
      val store = ContextStore(file)
      // Debouncing coalesces revisions, so on-disk revisions are 1, 3, 5 (all odd).
      store.write(ContextSnapshot(run, subjectId = "a", contextRevision = 1), critical = false)
      store.write(ContextSnapshot(run, subjectId = "b", contextRevision = 3), critical = true)
      store.write(ContextSnapshot(run, subjectId = "c", contextRevision = 5), critical = false)
      store.close()
      assertEquals(2048L, file.length())
      assertEquals(5L, ContextStore.read(file, run)!!.snapshot.contextRevision)
      // Destroy the newest slot (revision 5 lives in slot 0): revision 3 must still be there.
      val bytes = file.readBytes()
      for (i in 20 until 60) bytes[i] = 0xEE.toByte()
      file.writeBytes(bytes)
      val recovered = ContextStore.read(file, run)!!
      assertEquals(3L, recovered.snapshot.contextRevision)
      assertEquals("b", recovered.snapshot.subjectId)
      assertTrue(recovered.otherSlotInvalid)
    } finally {
      dir.deleteRecursively()
    }
  }

  @Test fun runSidecarsAreIsolatedAndFragmentsNeverBorrowContext() {
    val dir = java.nio.file.Files.createTempDirectory("argus-test").toFile()
    try {
      val paths = ArgusPaths(dir)
      val runA = "aaaaaaaa-0000-4000-8000-000000000001"
      val runB = "bbbbbbbb-0000-4000-8000-000000000002"
      for ((run, subject) in listOf(runA to "alice", runB to "bob")) {
        paths.runDir(run).mkdirs()
        val store = ContextStore(paths.contextFile(run))
        store.write(ContextSnapshot(run, subjectId = subject, contextRevision = 2, updatedAtMs = 5), critical = false)
        store.close()
      }
      assertEquals("alice", RunStore.loadRun(runA, paths).recovery!!.snapshot.subjectId)
      assertEquals("bob", RunStore.loadRun(runB, paths).recovery!!.snapshot.subjectId)

      // A sidecar copied into the wrong run directory is rejected rather than trusted.
      paths.contextFile(runB).copyTo(paths.contextFile(runA), overwrite = true)
      assertNull(RunStore.loadRun(runA, paths).recovery)
      assertNull(RunStore.loadRun("../../etc", paths).recovery)

      val fragment = ReportFragment.build(
        ReportFragment.Input(
          installationId = "11111111-2222-4333-8444-555555555555", processRunId = runA,
          collectorReportId = "report-1", occurredAtMs = 1_794_477_600_000L, platform = "android",
          report = mapOf("format" to "argus_android_uncaught"), run = RunStore.loadRun(runA, paths)
        )
      )
      assertNull(fragment["subject_id"])
      assertEquals(listOf("context_missing"), fragment["uncertain_reasons"])
      assertEquals(true, (fragment["crash_context"] as Map<*, *>)["uncertain"])
    } finally {
      dir.deleteRecursively()
    }
  }

  @Test fun eventIdVectorsAndTime() {
    // Vectors produced with Python: uuid.uuid5(UUID("6ba7b811-9dad-11d1-80b4-00c04fd430c8"), name)
    assertEquals(
      "1fa492f3-7846-5ca3-8bdf-8e0f4a78c7e5",
      EventId.crashEventId("11111111-2222-4333-8444-555555555555", "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee", "report-1")
    )
    assertEquals(
      "9d5ac2b1-69cb-52d2-9b3d-cf8227a437d4",
      EventId.crashEventId("11111111-2222-4333-8444-555555555555", null, "exit:1234:1794477600000:5")
    )
    assertEquals("1970-01-01T00:00:00.000Z", ArgusTime.iso8601(0))
    assertEquals("2026-11-12T10:00:00.120Z", ArgusTime.iso8601(1_794_477_600_120L))
    assertTrue(EventId.isUuid("1fa492f3-7846-5ca3-8bdf-8e0f4a78c7e5"))
    assertFalse(EventId.isUuid("../../../etc/passwd-aaaaaaaaaaaaaaaaaaaa"))
  }

  @Test fun runMetaRoundTripAndRetention() {
    val meta = RunMeta(
      "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee", 1_794_477_600_000L, 4321, "com.example.app:remote", "android",
      "android-1.2.0-34", "app@1.2.0+34 \"beta\"\\", "Android", "16", "Pixel 9", "arm64-v8a", 36, "1.2.0", "34"
    )
    assertEquals(meta, RunMeta.fromJson(meta.toJson()))
    assertNull(RunMeta.fromJson("{\"process_run_id\":\"x\""))
    assertNotNull(FlatJson.decode("{}"))

    val day = 24L * 3600 * 1000
    val now = 100 * day
    val deleted = RunRetention.runsToDelete(
      listOf(
        RunRetention.Entry("current", now, false),
        RunRetention.Entry("new1", now - 1, false),
        RunRetention.Entry("new2", now - 2, false),
        RunRetention.Entry("old-unpinned", now - 3, false),
        RunRetention.Entry("old-pinned", now - 4, true),
        RunRetention.Entry("ancient-pinned", now - 15 * day, true)
      ),
      currentRunId = "current", nowMs = now, maxRuns = 2
    )
    assertEquals(setOf("old-unpinned", "ancient-pinned"), deleted.toSet())
  }

  companion object {
    /** Header + payload of the golden snapshot; produced by the Swift encoder (see ios/Tests). */
    const val GOLDEN_HEX = "4143545801000000550000000297a3a002010000000000000200000000000000782d33cfa1010000240061616161616161612d626262622d346363632d386464642d65656565656565656565656501007300000200c49f0300612d31070061707040312b32"
  }
}
