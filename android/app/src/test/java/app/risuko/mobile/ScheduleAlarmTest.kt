package app.risuko.mobile

import app.risuko.mobile.bridge.RisukoNotifications
import app.risuko.mobile.bridge.RisukoNotifications.needsService
import app.risuko.mobile.bridge.TaskCountsModel
import kotlinx.coroutines.runBlocking
import org.json.JSONArray
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class ScheduleAlarmTest {
    private val now = 1_000_000_000L
    private val secs = now / 1000

    @Test
    fun theAlarmIsSetForTheNextStart() {
        assertEquals((secs + 60) * 1000, alarmTimeMillis(listOf(secs, secs + 60, secs + 90), now, catchUp = false))
        assertNull(alarmTimeMillis(listOf(secs), now, catchUp = false))
        assertNull(alarmTimeMillis(emptyList(), now, catchUp = true))
    }

    @Test
    fun aRestartedPhoneCatchesUpOnAStartItJustMissed() {
        fun alarm(vararg starts: Long) = alarmTimeMillis(starts.toList(), now, catchUp = true)?.minus(now)
        assertEquals(30_000L, alarm(secs - 270, secs + 60))
        assertEquals(60_000L, alarm(secs - 271, secs + 60))
        assertEquals(30_000L, alarm(secs + 1, secs + 60))
        assertNull(alarm(secs - 271))
    }

    @Test
    fun theAlarmCoversOnlyStartsThatAreFarOff() {
        assertTrue(alarmCovers(listOf(secs - 301, secs + 601), now))
        assertFalse(alarmCovers(listOf(secs + 600, secs + 3600), now))
        assertFalse(alarmCovers(listOf(secs - 301), now))
        assertFalse(alarmCovers(emptyList(), now))
    }

    @Test
    fun aDueStartKeepsTheServiceUntilTheEngineTookIt() {
        assertFalse(alarmCovers(listOf(secs, secs + 3600), now))
        assertTrue(alarmCovers(listOf(secs + 3600), now))
    }

    @Test
    fun theDeviceStaysAwakeForAStartSoonAfterTheAlarm() {
        assertEquals(120_000L, awakeMillis(listOf(secs, secs + 601), now))
        assertEquals(720_000L, awakeMillis(listOf(secs, secs + 300, secs + 600), now))
    }

    @Test
    fun onlyAnIdleScheduleWithAnAlarmDropsTheService() {
        val idle = TaskCountsModel(scheduled = 2)
        assertTrue(needsService(idle, alarmCovers = false))
        assertFalse(needsService(idle, alarmCovers = true))
        assertTrue(needsService(TaskCountsModel(active = 1, scheduled = 1), alarmCovers = true))
        assertTrue(needsService(TaskCountsModel(retrying = 1, scheduled = 1), alarmCovers = true))
        assertFalse(needsService(TaskCountsModel(scheduled = 1, missed = 1), alarmCovers = false))
    }

    @Test
    fun savedStartsAreReadBack() {
        assertEquals(listOf(5L, 70L), parseStarts("5,70"))
        assertEquals(emptyList<Long>(), parseStarts(""))
    }

    @Test
    fun wakeLockHolderReleasesPreviousLockAndSupportsExplicitRelease() {
        class FakeLock : AwakeLock {
            override var isHeld: Boolean = false
            var acquiredTimeout: Long = -1L
            var releaseCalls: Int = 0

            override fun acquire(timeoutMs: Long) {
                isHeld = true
                acquiredTimeout = timeoutMs
            }

            override fun release() {
                releaseCalls += 1
                isHeld = false
            }
        }

        val holder = WakeLockHolder()
        val first = FakeLock()
        val second = FakeLock()

        holder.hold(120_000L) { first }
        assertTrue(holder.isHolding())
        assertEquals(120_000L, first.acquiredTimeout)
        assertEquals(0, first.releaseCalls)

        holder.hold(240_000L) { second }
        assertEquals(1, first.releaseCalls)
        assertFalse(first.isHeld)
        assertTrue(holder.isHolding())
        assertEquals(240_000L, second.acquiredTimeout)

        holder.release()
        assertEquals(1, second.releaseCalls)
        assertFalse(holder.isHolding())

        holder.release()
        assertEquals(1, second.releaseCalls)

        val expired = FakeLock()
        holder.hold(60_000L) { expired }
        expired.isHeld = false
        holder.release()
        assertEquals(0, expired.releaseCalls)
    }

    @Test
    fun hasNearbyStartMatchesOnlyUpcomingStartsWithinWindow() {
        assertFalse(hasNearbyStart(listOf(secs - 1, secs + 601), now))
        assertTrue(hasNearbyStart(listOf(secs, secs + 3600), now))
        assertTrue(hasNearbyStart(listOf(secs + 600), now))
        assertFalse(hasNearbyStart(emptyList(), now))
    }

    @Test
    fun failedScheduleRefreshDoesNotAdvanceStartsRead() = runBlocking {
        RisukoNotifications.resetForTest()
        try {
            var stored = listOf(100L)
            var applied = 0
            assertFalse(
                ScheduleAlarm.refreshWith(
                    fetch = { null },
                    readCurrent = { stored },
                    writeAndApply = { stored = it; applied += 1 },
                ),
            )
            assertEquals(0, applied)

            assertTrue(
                ScheduleAlarm.refreshWith(
                    fetch = { JSONArray("[100]") },
                    readCurrent = { stored },
                    writeAndApply = { stored = it; applied += 1 },
                ),
            )
            assertEquals(0, applied)

            assertTrue(
                ScheduleAlarm.refreshWith(
                    fetch = { JSONArray("[100,200]") },
                    readCurrent = { stored },
                    writeAndApply = { stored = it; applied += 1 },
                ),
            )
            assertEquals(listOf(100L, 200L), stored)
            assertEquals(1, applied)

            val change = RisukoNotifications.recordListChange()
            assertTrue(RisukoNotifications.isIdleWaitingForStartsRead())

            var resyncCalls = 0
            assertFalse(
                RisukoNotifications.handleListChange(
                    change = change,
                    refresh = { false },
                    onRefreshed = { resyncCalls += 1 },
                ),
            )
            assertTrue(RisukoNotifications.isIdleWaitingForStartsRead())
            assertEquals(0, resyncCalls)

            assertTrue(
                RisukoNotifications.handleListChange(
                    change = change,
                    refresh = { true },
                    onRefreshed = { resyncCalls += 1 },
                ),
            )
            assertFalse(RisukoNotifications.isIdleWaitingForStartsRead())
            assertEquals(1, resyncCalls)
        } finally {
            RisukoNotifications.resetForTest()
        }
    }
}
