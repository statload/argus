package dev.argus.observability.core

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** Plain-JVM JUnit 4 tests of the pure performance logic (no Android classes, no Robolectric). */
class PerfCoreTest {
  // --- hang accounting -------------------------------------------------------------------------

  @Test fun onlyLagAtOrAboveTheThresholdIsAHang() {
    val acc = HangAccumulator(250, 2000)
    assertFalse(acc.record(16))
    assertFalse(acc.record(249))
    assertTrue(acc.record(250))
    assertTrue(acc.record(1012))
    assertTrue(acc.record(2000))
    assertEquals(HangStats(count = 3, severeCount = 1, totalMs = 3262, maxMs = 2000), acc.take())
  }

  @Test fun takeStartsANewWindow() {
    val acc = HangAccumulator(250, 2000)
    acc.record(400)
    assertEquals(1, acc.take().count)
    assertEquals(HangStats(), acc.take())
  }

  /** A process that was frozen for minutes did not hang for minutes. */
  @Test fun implausibleLagIsNotAHang() {
    val acc = HangAccumulator(250, 2000)
    assertFalse(acc.record(60_000))
    assertFalse(acc.record(3_600_000))
    assertEquals(HangStats(), acc.take())
  }

  // --- main-looper lag -------------------------------------------------------------------------

  @Test fun aPingThatRunsOnTimeHasNoLag() {
    val s = LooperLagSampler(100)
    s.scheduled(1_000)
    assertEquals(0, s.ran(1_100))
    s.scheduled(1_100)
    assertEquals(0, s.ran(1_190)) // early is not negative lag
  }

  /** Blocked for 1000 ms starting 40 ms after the post: reads 940, never more than the block. */
  @Test fun lagUnderReadsByAtMostOneInterval() {
    val s = LooperLagSampler(100)
    s.scheduled(0)
    assertEquals(940, s.ran(40 + 1000))
    s.scheduled(5_000)
    assertEquals(1000, s.ran(5_100 + 1000)) // block began exactly when the ping was due
  }

  @Test fun resetDropsThePendingPingAcrossBackgrounding() {
    val s = LooperLagSampler(100)
    s.scheduled(0)
    s.reset()
    assertEquals(0, s.ran(90_000))
    assertEquals(0, s.ran(90_100)) // and nothing without a new schedule
  }

  // --- launch timeline -------------------------------------------------------------------------

  private fun coldLaunch(t: LaunchTimeline) {
    t.applicationCreated(inBackground = false)
    t.activityCreated(120)
    t.activityStarted(130)
    assertTrue(t.activityResumed())
    t.frame(nowMs = 640, nowUnixMs = 1_000_640, processStartMs = 0)
  }

  @Test fun coldLaunchInTheForegroundRecordsTheFirstFrame() {
    val t = LaunchTimeline()
    coldLaunch(t)
    assertEquals(false, t.launchedInBackground)
    assertEquals(640L, t.firstFrameMs)
    assertEquals(true, t.foreground)
    assertEquals(0, t.backgroundCount)
    assertTrue(t.takeWarmStarts().isEmpty())
  }

  @Test fun pauseAndResumeWithoutLeavingTheScreenIsNotAStart() {
    val t = LaunchTimeline()
    coldLaunch(t)
    assertFalse(t.activityResumed()) // dialog, permission prompt, multi-window focus
    assertTrue(t.takeWarmStarts().isEmpty())
  }

  @Test fun returnWithTheActivityAliveIsAWarmStartFromOnStart() {
    val t = LaunchTimeline()
    coldLaunch(t)
    t.activityStopped(changingConfiguration = false)
    assertEquals(1, t.backgroundCount)
    assertEquals(false, t.foreground)
    t.activityStarted(9_000)
    assertTrue(t.activityResumed())
    t.frame(9_180, 77_000, 0)
    assertEquals(listOf(LaunchTimeline.WarmStart(77_000, 180, activityRecreated = false)), t.takeWarmStarts())
    assertTrue(t.takeWarmStarts().isEmpty())
    assertEquals(640L, t.firstFrameMs) // the cold number is not rewritten
  }

  @Test fun returnWithADestroyedActivityIsMeasuredFromOnCreate() {
    val t = LaunchTimeline()
    coldLaunch(t)
    t.activityStopped(false)
    t.activityCreated(20_000)
    t.activityStarted(20_250)
    assertTrue(t.activityResumed())
    t.frame(20_900, 5, 0)
    assertEquals(listOf(LaunchTimeline.WarmStart(5, 900, activityRecreated = true)), t.takeWarmStarts())
  }

  /** Receiver / service / job: the first activity the user sees later is a warm start. */
  @Test fun backgroundLaunchNeverYieldsAColdFirstFrame() {
    val t = LaunchTimeline()
    t.applicationCreated(inBackground = true)
    assertEquals(true, t.launchedInBackground)
    assertEquals(false, t.foreground)
    t.activityCreated(600_000)
    t.activityStarted(600_100)
    assertTrue(t.activityResumed())
    t.frame(600_300, 1, 0)
    assertNull(t.firstFrameMs)
    assertEquals(listOf(300L), t.takeWarmStarts().map { it.durationMs })
  }

  @Test fun rotationIsNotABackgroundVisit() {
    val t = LaunchTimeline()
    coldLaunch(t)
    t.activityStopped(changingConfiguration = true)
    assertEquals(0, t.backgroundCount)
    assertEquals(true, t.foreground)
    t.activityCreated(3_000)
    t.activityStarted(3_010)
    assertFalse(t.activityResumed())
    assertTrue(t.takeWarmStarts().isEmpty())
  }

  @Test fun aSecondActivityOnTopDoesNotLeaveTheForeground() {
    val t = LaunchTimeline()
    coldLaunch(t)
    t.activityCreated(2_000)
    t.activityStarted(2_010) // two started
    t.activityStopped(false) // the first one, now covered
    assertEquals(0, t.backgroundCount)
    assertEquals(true, t.foreground)
  }

  @Test fun stoppedBeforeTheFirstFrameDropsThePendingFrame() {
    val t = LaunchTimeline()
    t.applicationCreated(false)
    t.activityCreated(100)
    t.activityStarted(110)
    assertTrue(t.activityResumed())
    t.activityStopped(false)
    t.frame(5_000, 1, 0) // late Choreographer callback
    assertNull(t.firstFrameMs)
    assertEquals(1, t.backgroundCount)
  }

  @Test fun pendingWarmStartsAreBounded() {
    val t = LaunchTimeline()
    coldLaunch(t)
    for (i in 1..20) {
      t.activityStopped(false)
      t.activityStarted(i * 10_000L)
      t.activityResumed()
      t.frame(i * 10_000L + i, i.toLong(), 0)
    }
    val pending = t.takeWarmStarts()
    assertEquals(8, pending.size)
    assertEquals(20L, pending.last().durationMs) // the newest are kept
  }
}
