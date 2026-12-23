package app.risuko.mobile

import app.risuko.mobile.bridge.RisukoNotifications.needsService
import app.risuko.mobile.bridge.TaskCountsModel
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
}
