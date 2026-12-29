package app.risuko.mobile

import app.risuko.mobile.bridge.CoreEvent
import app.risuko.mobile.bridge.ShareStatus
import app.risuko.mobile.bridge.ShareTransfer
import app.risuko.mobile.bridge.StatUpdate
import app.risuko.mobile.bridge.TaskCounts
import app.risuko.mobile.bridge.TaskState
import app.risuko.mobile.bridge.Texts
import app.risuko.mobile.bridge.Work
import app.risuko.mobile.bridge.checkedFilesText
import app.risuko.mobile.bridge.formatBytes
import app.risuko.mobile.bridge.isLocalFile
import app.risuko.mobile.bridge.parseDetail
import app.risuko.mobile.bridge.parseEvent
import app.risuko.mobile.bridge.parseTaskList
import app.risuko.mobile.bridge.renderOngoing
import app.risuko.mobile.bridge.shareIdFromLink
import app.risuko.mobile.ui.screens.changedOptions
import app.risuko.mobile.ui.screens.selectAxisLabels
import app.risuko.mobile.ui.screens.shareCardTitle
import app.risuko.mobile.ui.tasks.startSkeleton
import java.util.GregorianCalendar
import java.util.Locale
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class RisukoModelsTest {
    @Test
    fun aTaskListIsReadAsTheCoreSendsIt() {
        val list = parseTaskList(
            JSONObject(
                """{"tasks":[
                    {"gid":"a","name":"a.iso","state":"checking","protocol":"BT","total":200,"completed":50,
                     "tag":null,"startAt":null,"error":null,"warning":null},
                    {"gid":"b","name":"b.zip","state":"scheduled","protocol":"HTTP","startAt":1700000000},
                    {"gid":"c","name":"c.bin","state":"complete","protocol":"HTTP","total":0}
                ],"tags":["work"],"counts":{"all":3,"checking":1,"scheduled":1},"retrying":1,
                "downloadSpeed":7,"progress":null,"total":200,"completed":50}""",
            ),
        )
        val (checking, scheduled, done) = list.tasks
        assertEquals(TaskState.Checking, checking.state)
        assertEquals(0.25f, checking.progress)
        assertNull(checking.tag)
        assertNull(checking.startAt)
        assertNull(checking.error)
        assertNull(checking.warningKey)
        assertEquals(1_700_000_000L, scheduled.startAt)
        assertEquals(1f, done.progress)
        assertEquals(listOf("work"), list.tags)
        assertEquals(1, list.stat.retrying)
        assertEquals(1, list.stat.counts.checking)
        assertEquals(7L, list.stat.downloadSpeed)
        assertNull(list.stat.progress)
        assertEquals(50L, list.completed)
    }

    @Test
    fun aTaskDetailKeepsFileNumbersAndOptions() {
        val detail = parseDetail(
            JSONObject(
                """{"task":{"gid":"a","name":"a","state":"active"},
                    "files":[{"index":2,"name":"two","selected":false}],
                    "torrent":{"hash":null,"trackers":["udp://t"]},
                    "peers":null,"options":{"split":"8"}}""",
            ),
        )
        assertEquals(2, detail.files.single().index)
        assertEquals(false, detail.files.single().isSelected)
        assertNull(detail.torrent?.hash)
        assertEquals(listOf("udp://t"), detail.torrent?.trackers)
        assertTrue(detail.peers.isEmpty())
        assertEquals("8", detail.options["split"])
    }

    @Test
    fun eventsAreReadByTheirKind() {
        fun event(json: String) = parseEvent(JSONObject(json))
        assertEquals(
            CoreEvent.DownloadFailed("g", "g", "disk full", willRetry = true),
            event("""{"kind":"download-failed","gid":"g","name":"","error":{"message":"disk full"},"willRetry":true}"""),
        )
        assertEquals(
            CoreEvent.FilesChecked("g", "a", 5, isPaused = true),
            event("""{"kind":"files-checked","gid":"g","name":"a","missing":5,"paused":true}"""),
        )
        val stat = event("""{"kind":"stat-updated","counts":{"active":2},"retrying":1,"progress":0.5}""")
        assertEquals(CoreEvent.StatUpdated(StatUpdate(TaskCounts(active = 2), retrying = 1, progress = 0.5)), stat)
        assertNull(event("""{"kind":"something-new"}"""))
    }

    @Test
    fun theOngoingNotificationUsesTheAppLanguage() {
        val zh = Texts(strings = mapOf("task.active" to "下载中", "task.scheduled" to "已排程"))
        fun shown(work: Work) = renderOngoing(zh, work)
        val active = shown(Work(StatUpdate(TaskCounts(active = 2), downloadSpeed = 1024, progress = 0.4)))
        assertEquals("下载中 (2)", active.title)
        assertEquals("↓ 1.00 KB/s  ↑ 0 B/s", active.text)
        assertEquals(40, active.progress)
        assertEquals("已排程 (3)", shown(Work(StatUpdate(TaskCounts(scheduled = 3)))).title)
        assertNull(shown(Work(StatUpdate(TaskCounts(scheduled = 3)))).progress)
        assertEquals(-1, shown(Work(StatUpdate(TaskCounts(waiting = 1)))).progress)
    }

    @Test
    fun theOngoingNotificationSaysWhatTheWorkIs() {
        fun shown(counts: TaskCounts) = renderOngoing(Texts(), Work(StatUpdate(counts, downloadSpeed = 1024)))
        assertEquals("Checking files", shown(TaskCounts(active = 2, checking = 2)).text)
        assertEquals("↓ 1.00 KB/s  ↑ 0 B/s", shown(TaskCounts(active = 2, checking = 1)).text)
        assertEquals("Waiting", shown(TaskCounts(waiting = 1)).text)

        val share = ShareTransfer("s", isSend = true, ShareStatus.Transferring, transferred = 1, total = 4, speed = 2048)
        val later = StatUpdate(TaskCounts(scheduled = 2))
        val sharing = renderOngoing(Texts(), Work(later, shares = listOf(share)))
        assertEquals("Share (1)", sharing.title)
        assertEquals("2.00 KB/s", sharing.text)
        assertEquals(25, sharing.progress)
        assertEquals("Uploading", renderOngoing(Texts(), Work(isAwake = true)).title)
    }

    @Test
    fun theOngoingNotificationOffersWhatCanBeDone() {
        fun shown(counts: TaskCounts) = renderOngoing(Texts(), Work(StatUpdate(counts)))
        val running = shown(TaskCounts(active = 1))
        assertEquals("Pause all", running.pauseLabel)
        assertNull(running.resumeLabel)
        val mixed = shown(TaskCounts(active = 1, waiting = 1, paused = 1))
        assertEquals("Pause all", mixed.pauseLabel)
        assertEquals("Resume all", mixed.resumeLabel)
    }

    @Test
    fun theResultOfACheckIsTold() {
        val texts = Texts(
            strings = mapOf(
                "task.check-files-complete" to "{{taskName}} ok",
                "task.check-files-missing" to "{{taskName}} lacks {{size}}",
                "task.check-files-damaged" to "{{taskName}} loads {{size}}",
            ),
        )
        fun told(missing: Long, isPaused: Boolean) =
            checkedFilesText(texts, CoreEvent.FilesChecked("g", "a.bin", missing, isPaused))
        assertEquals("a.bin ok", told(0L, isPaused = false))
        assertEquals("a.bin ok", told(0L, isPaused = true))
        assertEquals("a.bin lacks 2.00 KB", told(2048L, isPaused = true))
        assertEquals("a.bin loads 2.00 KB", told(2048L, isPaused = false))
    }

    @Test
    fun aRightToLeftLineKeepsValuesAndNamesWhole() {
        fun told(isRtl: Boolean): List<String?> {
            val strings = mapOf(
                "task.check-files-missing" to "نقص {{taskName}}: {{size}}",
                "app.hint" to "Opens it.\nTwice.",
                "share.copies" to "{{done}}/{{total}} نسخة",
            )
            val texts = Texts(isRtl = isRtl, strings = strings)
            return listOf(
                checkedFilesText(texts, CoreEvent.FilesChecked("g", "01 a.bin", 2048, isPaused = true)),
                renderOngoing(texts, Work(StatUpdate(TaskCounts(active = 1), downloadSpeed = 1024))).text,
                texts.sizeOf(1024L, 2048L),
                texts.t("app.hint"),
                texts.tArgs("share.copies", "done" to 3, "total" to 5),
                texts.isolate("a.bin\n\nb.bin"),
            )
        }
        assertEquals(
            listOf(
                "نقص 01 a.bin: 2.00 KB",
                "↓ 1.00 KB/s  ↑ 0 B/s",
                "1.00 KB / 2.00 KB",
                "Opens it.\nTwice.",
                "3/5 نسخة",
                "a.bin\n\nb.bin",
            ),
            told(isRtl = false),
        )
        assertEquals(
            listOf(
                "نقص \u206801 a.bin\u2069: \u20682.00 KB\u2069",
                "↓ \u20681.00 KB/s\u2069  ↑ \u20680 B/s\u2069",
                "\u20681.00 KB / 2.00 KB\u2069",
                "\u2066Opens it.\u2069\n\u2066Twice.\u2069",
                "3/5 نسخة",
                "\u2068a.bin\u2069\n\n\u2068b.bin\u2069",
            ),
            told(isRtl = true),
        )
    }

    @Test
    fun aShareLinkNamesAShareByItsId() {
        assertEquals("abc-123", shareIdFromLink("risuko://share/abc-123?foo=1"))
        assertEquals("XYZ999", shareIdFromLink("RISUKO://SHARE/XYZ999"))
        assertNull(shareIdFromLink("ABCDEF"))
    }

    @Test
    fun selectAxisLabelsShowsAllSevenDaysAndThinsThirtyDaysWithoutOverlap() {
        val weekLabels = listOf("11-29", "11-30", "12-01", "12-02", "12-03", "12-04", "12-05")
        val weekSlot = 328f / 7f
        val weekCenters = FloatArray(7) { (it + 0.5f) * weekSlot }
        val weekWidths = FloatArray(7) { 32f }
        val weekPicked = selectAxisLabels(weekCenters, weekWidths, weekLabels, 328f, 6f)
        assertEquals(7, weekPicked.size)

        val monthLabels = (1..30).map { "11-%02d".format(it) }
        val monthSlot = 328f / 30f
        val monthCenters = FloatArray(30) { (it + 0.5f) * monthSlot }
        val monthWidths = FloatArray(30) { 32f }
        val monthPicked = selectAxisLabels(monthCenters, monthWidths, monthLabels, 328f, 6f)
        assertTrue(monthPicked.size in 5..10)
        assertEquals(29, monthPicked.last().index)
        for (i in 0 until monthPicked.size - 1) {
            val rightEdge = monthPicked[i].leftPx + monthWidths[monthPicked[i].index]
            assertTrue(rightEdge + 6f <= monthPicked[i + 1].leftPx + 0.01f)
        }

        val dupLabels = listOf("12-03", "12-03", "12-04", "12-04", "12-05", "12-05")
        val dupSlot = 300f / 6f
        val dupCenters = FloatArray(6) { (it + 0.5f) * dupSlot }
        val dupWidths = FloatArray(6) { 32f }
        val dupPicked = selectAxisLabels(dupCenters, dupWidths, dupLabels, 300f, 6f)
        assertEquals(listOf("12-03", "12-04", "12-05"), dupPicked.map { dupLabels[it.index] })
    }

    @Test
    fun formatBytesIsLocaleIndependent() {
        val prev = Locale.getDefault()
        try {
            Locale.setDefault(Locale.FRANCE)
            assertEquals("512 B", formatBytes(512L))
            assertEquals("2.00 KB", formatBytes(2048L))
            assertEquals("15.5 MB", formatBytes((15.5 * 1024 * 1024).toLong()))
            assertEquals("150 GB", formatBytes(150L * 1024L * 1024L * 1024L))
            assertEquals("2.00 TB", formatBytes(2L * 1024L * 1024L * 1024L * 1024L))
        } finally {
            Locale.setDefault(prev)
        }
    }

    @Test
    fun sanitizeStageFilenameStripsUnsafeCharsAndPreservesExtension() {
        assertEquals("shared-file", sanitizeStageFilename("..."))
        assertEquals("a_b_c.torrent", sanitizeStageFilename("a/b:c\u0000\n.torrent"))
        val longName = "a".repeat(200) + ".metalink"
        val sanitized = sanitizeStageFilename(longName)
        assertTrue(sanitized.length <= 120)
        assertTrue(sanitized.endsWith(".metalink"))
    }

    @Test
    fun aFileToAddIsToldApartByItsName() {
        assertEquals("msf_12.torrent", metadataName("msf_12", "application/x-bittorrent"))
        assertEquals("a.NZB", metadataName("a.NZB", "application/x-bittorrent"))
        assertEquals("notes", metadataName("notes", "application/octet-stream"))
        assertTrue(isLocalFile("/storage/emulated/0/a.torrent"))
        assertTrue(isLocalFile("content://downloads/12"))
        assertTrue(!isLocalFile("https://example.org/a.torrent"))
        assertTrue(!isLocalFile("magnet:?xt=urn:btih:0&dn=a.torrent"))
    }

    @Test
    fun eventNotificationIdNeverCollidesWithForegroundNotificationId() {
        for (gid in listOf("", "abc", "0", "4737", "deadbeef12345678")) {
            val id = RisukoForegroundService.eventNotificationId(gid)
            assertNotEquals(4737, id)
            assertTrue(id >= 10_000)
        }
    }

    @Test
    fun buildExternalStorageDocIdSupportsPrimaryAndRemovableVolumes() {
        assertEquals(
            "primary:",
            buildExternalStorageDocId("/storage/emulated/0", "/storage/emulated/0"),
        )
        assertEquals(
            "primary:Download/Risuko",
            buildExternalStorageDocId(
                "/storage/emulated/0/Download/Risuko/",
                "/storage/emulated/0",
            ),
        )
        assertEquals(
            "1234-5678:Downloads/TV",
            buildExternalStorageDocId(
                "/storage/1234-5678/Downloads/TV",
                "/storage/emulated/0",
            ),
        )
        assertEquals(
            "1234-5678:",
            buildExternalStorageDocId("/storage/1234-5678", "/storage/emulated/0"),
        )
        assertNull(buildExternalStorageDocId("/data/user/0/app.risuko.mobile", "/storage/emulated/0"))
    }

    @Test
    fun aStartOnAnotherDayShowsItsDate() {
        val now = GregorianCalendar(2026, 11, 31, 23, 50)
        assertEquals("hm", startSkeleton(GregorianCalendar(2026, 11, 31, 23, 55), now, hours24 = false))
        assertEquals("MMMdHm", startSkeleton(GregorianCalendar(2026, 11, 30, 8, 0), now, hours24 = true))
        assertEquals("yMMMdHm", startSkeleton(GregorianCalendar(2027, 0, 1, 8, 0), now, hours24 = true))
    }

    @Test
    fun shareCardTitleIsolatesCountSuffixInRightToLeftLocales() {
        val ltr = Texts(isRtl = false)
        val rtl = Texts(isRtl = true)
        assertEquals("report.pdf", shareCardTitle(ltr, "report.pdf", 1))
        assertEquals("report.pdf (+2)", shareCardTitle(ltr, "report.pdf", 3))
        assertEquals("\u2068report.pdf\u2069", shareCardTitle(rtl, "report.pdf", 1))
        assertEquals("\u2068report.pdf\u2069 \u2068(+2)\u2069", shareCardTitle(rtl, "report.pdf", 3))
    }

    @Test
    fun editingSendsOnlyWhatChangedAndAnEmptiedLimitAsNone() {
        val options = mapOf("max-download-limit" to "500K", "max-upload-limit" to "0", "split" to "16")

        assertEquals(emptyMap<String, String>(), changedOptions(options, mapOf("max-upload-limit" to "", "split" to "16")))
        assertEquals(
            mapOf("max-download-limit" to "0"),
            changedOptions(options, mapOf("max-download-limit" to " ", "split" to "")),
        )
    }
}
