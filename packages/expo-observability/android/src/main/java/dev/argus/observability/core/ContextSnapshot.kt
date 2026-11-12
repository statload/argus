package dev.argus.observability.core

import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.zip.CRC32

/**
 * Argus pre-crash context snapshot ("ACTX" v1). Byte-for-byte the same format as
 * ios/Core/ContextSnapshot.swift; see the README for the layout.
 *
 * Empty string = "not known". Pure JVM code (no Android imports) so it runs in plain JUnit.
 */
data class ContextSnapshot(
  val processRunId: String,
  val sessionId: String = "",
  val operationId: String = "",
  val subjectId: String = "",
  val artifactSetId: String = "",
  val release: String = "",
  val identityEpoch: Long = 0,
  val contextRevision: Long = 0,
  val updatedAtMs: Long = 0
)

object ContextSnapshotCodec {
  const val SLOT_SIZE = 1024
  const val HEADER_SIZE = 16
  const val FORMAT_VERSION = 1
  const val MAX_ID_BYTES = 128
  const val MAX_RELEASE_BYTES = 200
  private val MAGIC = byteArrayOf(0x41, 0x43, 0x54, 0x58) // "ACTX"
  private const val MIN_PAYLOAD = 24 + 12

  enum class DecodeError { TOO_SHORT, BAD_MAGIC, UNSUPPORTED_VERSION, BAD_LENGTH, CHECKSUM_MISMATCH, MALFORMED_PAYLOAD }

  class DecodeResult private constructor(val snapshot: ContextSnapshot?, val error: DecodeError?) {
    companion object {
      fun ok(snapshot: ContextSnapshot) = DecodeResult(snapshot, null)
      fun fail(error: DecodeError) = DecodeResult(null, error)
    }
  }

  data class Recovery(
    val snapshot: ContextSnapshot,
    /** Index (0/1) of the slot the snapshot came from. */
    val slot: Int,
    /** True when the other slot was present but failed validation (torn / corrupt write). */
    val otherSlotInvalid: Boolean
  )

  /** Encodes one slot; always exactly [SLOT_SIZE] bytes, zero padded. */
  fun encode(s: ContextSnapshot): ByteArray {
    val payload = ByteBuffer.allocate(SLOT_SIZE - HEADER_SIZE).order(ByteOrder.LITTLE_ENDIAN)
    payload.putLong(s.contextRevision)
    payload.putLong(s.identityEpoch)
    payload.putLong(s.updatedAtMs)
    putString(payload, s.processRunId, MAX_ID_BYTES)
    putString(payload, s.sessionId, MAX_ID_BYTES)
    putString(payload, s.operationId, MAX_ID_BYTES)
    putString(payload, s.subjectId, MAX_ID_BYTES)
    putString(payload, s.artifactSetId, MAX_ID_BYTES)
    putString(payload, s.release, MAX_RELEASE_BYTES)
    val payloadLength = payload.position()

    val slot = ByteArray(SLOT_SIZE)
    val out = ByteBuffer.wrap(slot).order(ByteOrder.LITTLE_ENDIAN)
    out.put(MAGIC)
    out.putShort(FORMAT_VERSION.toShort())
    out.putShort(0)
    out.putInt(payloadLength)
    val crc = CRC32()
    crc.update(slot, 4, 8)
    crc.update(payload.array(), 0, payloadLength)
    out.putInt(crc.value.toInt())
    out.put(payload.array(), 0, payloadLength)
    return slot
  }

  fun decode(bytes: ByteArray, offset: Int = 0, length: Int = bytes.size - offset): DecodeResult {
    if (length < HEADER_SIZE) return DecodeResult.fail(DecodeError.TOO_SHORT)
    for (i in 0 until 4) {
      if (bytes[offset + i] != MAGIC[i]) return DecodeResult.fail(DecodeError.BAD_MAGIC)
    }
    val buf = ByteBuffer.wrap(bytes, offset, length).order(ByteOrder.LITTLE_ENDIAN)
    buf.position(offset + 4)
    val version = buf.short.toInt() and 0xFFFF
    if (version != FORMAT_VERSION) return DecodeResult.fail(DecodeError.UNSUPPORTED_VERSION)
    buf.short // reserved
    val payloadLength = buf.int
    if (payloadLength < MIN_PAYLOAD || payloadLength > SLOT_SIZE - HEADER_SIZE) {
      return DecodeResult.fail(DecodeError.BAD_LENGTH)
    }
    if (length < HEADER_SIZE + payloadLength) return DecodeResult.fail(DecodeError.TOO_SHORT)
    val stored = buf.int.toLong() and 0xFFFFFFFFL
    val crc = CRC32()
    crc.update(bytes, offset + 4, 8)
    crc.update(bytes, offset + HEADER_SIZE, payloadLength)
    if (crc.value != stored) return DecodeResult.fail(DecodeError.CHECKSUM_MISMATCH)

    val end = offset + HEADER_SIZE + payloadLength
    val revision = buf.long
    val epoch = buf.long
    val updated = buf.long
    val strings = ArrayList<String>(6)
    for (i in 0 until 6) {
      if (buf.position() + 2 > end) return DecodeResult.fail(DecodeError.MALFORMED_PAYLOAD)
      val n = buf.short.toInt() and 0xFFFF
      if (buf.position() + n > end) return DecodeResult.fail(DecodeError.MALFORMED_PAYLOAD)
      strings.add(String(bytes, buf.position(), n, Charsets.UTF_8))
      buf.position(buf.position() + n)
    }
    return DecodeResult.ok(
      ContextSnapshot(
        processRunId = strings[0], sessionId = strings[1], operationId = strings[2],
        subjectId = strings[3], artifactSetId = strings[4], release = strings[5],
        identityEpoch = epoch, contextRevision = revision, updatedAtMs = updated
      )
    )
  }

  /**
   * Picks the valid slot with the highest context_revision. [expectedRunId] rejects slots that
   * belong to a different run (a copied / misplaced sidecar is never trusted).
   */
  fun recover(file: ByteArray, expectedRunId: String? = null): Recovery? {
    var best: ContextSnapshot? = null
    var bestSlot = -1
    var invalid = 0
    for (index in 0 until 2) {
      val start = index * SLOT_SIZE
      if (file.size <= start) continue
      val length = minOf(SLOT_SIZE, file.size - start)
      var allZero = true
      for (i in start until start + length) {
        if (file[i].toInt() != 0) { allZero = false; break }
      }
      if (allZero) continue // never written
      val snapshot = decode(file, start, length).snapshot
      if (snapshot == null || (expectedRunId != null && snapshot.processRunId != expectedRunId)) {
        invalid++
        continue
      }
      if (best == null || snapshot.contextRevision > best.contextRevision) {
        best = snapshot
        bestSlot = index
      }
    }
    val found = best ?: return null
    return Recovery(found, bestSlot, invalid > 0)
  }

  private fun putString(buf: ByteBuffer, value: String, maxBytes: Int) {
    val bytes = truncatedUtf8(value, maxBytes)
    buf.putShort(bytes.size.toShort())
    buf.put(bytes)
  }

  /** UTF-8 bytes of [value], cut to at most [maxBytes] without splitting a code point. */
  fun truncatedUtf8(value: String, maxBytes: Int): ByteArray {
    val all = value.toByteArray(Charsets.UTF_8)
    if (all.size <= maxBytes) return all
    var end = maxBytes
    while (end > 0 && (all[end].toInt() and 0xC0) == 0x80) end--
    return all.copyOfRange(0, end)
  }

  /** In-memory clip that matches what [encode] would store. */
  fun clip(value: String, maxBytes: Int): String {
    val bytes = truncatedUtf8(value, maxBytes)
    return if (bytes.size == value.toByteArray(Charsets.UTF_8).size) value else String(bytes, Charsets.UTF_8)
  }
}
