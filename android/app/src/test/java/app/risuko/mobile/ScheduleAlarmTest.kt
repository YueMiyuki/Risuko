package app.risuko.mobile

import app.risuko.mobile.bridge.ShareStatus
import app.risuko.mobile.bridge.ShareTransfer
import app.risuko.mobile.bridge.StatUpdate
import app.risuko.mobile.bridge.TaskCounts
import app.risuko.mobile.bridge.Work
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
        fun needs(counts: TaskCounts, isAlarmSet: Boolean, retrying: Int = 0) =
            Work(StatUpdate(counts, retrying)).needsService(isAlarmSet)
        val idle = TaskCounts(scheduled = 2)
        assertTrue(needs(idle, isAlarmSet = false))
        assertFalse(needs(idle, isAlarmSet = true))
        assertTrue(needs(TaskCounts(active = 1, scheduled = 1), isAlarmSet = true))
        assertTrue(needs(TaskCounts(scheduled = 1), isAlarmSet = true, retrying = 1))
        assertFalse(needs(TaskCounts(scheduled = 1, missed = 1), isAlarmSet = false))
    }

    @Test
    fun pausedTasksAreNotPendingWork() {
        fun held(counts: TaskCounts, retrying: Int = 0) = Work(StatUpdate(counts, retrying)).held
        assertEquals(1, held(TaskCounts(waiting = 3, paused = 2)))
        assertEquals(0, held(TaskCounts(waiting = 2, paused = 2)))
        assertEquals(1, held(TaskCounts(waiting = 2, paused = 2, scheduled = 1)))
        assertEquals(2, held(TaskCounts(scheduled = 2)))
        assertEquals(0, held(TaskCounts(active = 1, scheduled = 2)))
        assertEquals(1, held(TaskCounts(scheduled = 2, missed = 1)))
        assertEquals(1, held(TaskCounts(), retrying = 1))
    }

    @Test
    fun sharesAndUploadsKeepTheService() {
        val share = ShareTransfer("s", isSend = true, ShareStatus.Waiting)
        assertTrue(Work(shares = listOf(share)).needsService(isAlarmSet = true))
        assertFalse(Work(shares = listOf(share.copy(status = ShareStatus.Completed))).needsService(isAlarmSet = true))
        assertTrue(Work(isAwake = true).needsService(isAlarmSet = true))
    }

    @Test
    fun savedStartsAreReadBack() {
        assertEquals(listOf(5L, 70L), parseStarts("5,70"))
        assertEquals(emptyList<Long>(), parseStarts(""))
    }

    @Test
    fun hasNearbyStartMatchesOnlyUpcomingStartsWithinWindow() {
        assertFalse(hasNearbyStart(listOf(secs - 1, secs + 601), now))
        assertTrue(hasNearbyStart(listOf(secs, secs + 3600), now))
        assertTrue(hasNearbyStart(listOf(secs + 600), now))
        assertFalse(hasNearbyStart(emptyList(), now))
    }
}
