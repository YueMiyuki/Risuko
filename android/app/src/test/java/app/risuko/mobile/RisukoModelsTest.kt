package app.risuko.mobile

import app.risuko.mobile.bridge.RisukoBridge
import app.risuko.mobile.bridge.RisukoNotifications
import app.risuko.mobile.bridge.RisukoUiState
import app.risuko.mobile.bridge.RisukoViewModel
import app.risuko.mobile.bridge.TaskCountsModel
import app.risuko.mobile.bridge.hasFilesToCheck
import app.risuko.mobile.bridge.optCleanString
import app.risuko.mobile.bridge.optNullableString
import app.risuko.mobile.ui.screens.selectAxisLabels
import app.risuko.mobile.ui.screens.shareCardTitle
import app.risuko.mobile.ui.screens.startSkeleton
import kotlinx.coroutines.runBlocking
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.File
import java.nio.file.Files
import java.util.GregorianCalendar
import java.util.Locale

class RisukoModelsTest {
    @Test
    fun parseEnvelopeHandlesOkAndErr() {
        val ok = RisukoBridge.parseEnvelope("""{"ok":true}""")
        assertTrue(ok.isSuccess)
        assertEquals(true, ok.getOrThrow().optBoolean("ok"))

        val err = RisukoBridge.parseEnvelope("""{"err":"boom"}""")
        assertTrue(err.isFailure)
        assertEquals("boom", err.exceptionOrNull()?.message)
    }

    @Test
    fun parseCallEnvelopeUnwrapsValue() {
        val obj = RisukoBridge.parseCallEnvelope("""{"ok":{"count":3}}""")
        assertTrue(obj.isSuccess)
        assertEquals(3, (obj.getOrThrow() as JSONObject).optInt("count"))

        val err = RisukoBridge.parseCallEnvelope("""{"err":"denied"}""")
        assertTrue(err.isFailure)
        assertEquals("denied", err.exceptionOrNull()?.message)
    }

    @Test
    fun parseTaskListExtractsMetadataAndProgress() {
        val raw = JSONArray().put(
            JSONObject()
                .put("gid", "abc123")
                .put("status", "active")
                .put("dir", "/storage/emulated/0/Download/Risuko")
                .put("totalLength", "1048576")
                .put("completedLength", "524288")
                .put("downloadSpeed", "262144")
                .put("uploadSpeed", "0")
                .put(
                    "files",
                    JSONArray().put(
                        JSONObject()
                            .put("path", "/storage/emulated/0/Download/Risuko/ubuntu.iso.part")
                            .put("uris", JSONArray().put(JSONObject().put("uri", "https://example.com/ubuntu.iso"))),
                    ),
                ),
        )
        val parsed = RisukoViewModel.parseTaskList(raw)
        assertEquals(1, parsed.size)
        val item = parsed[0]
        assertEquals("abc123", item.gid)
        assertEquals("ubuntu.iso", item.name)
        assertEquals("HTTP", item.protocol)
        assertEquals(0.5f, item.progress, 0.001f)
    }

    @Test
    fun cleanStringHelpersIgnoreJsonNulls() {
        val obj = JSONObject("""{"out":null,"error":null,"name":"file.bin","nullText":"null"}""")
        assertEquals("", obj.optCleanString("out"))
        assertEquals("fallback", obj.optCleanString("error", "fallback"))
        assertNull(obj.optNullableString("error"))
        assertNull(obj.optNullableString("nullText"))
        assertEquals("file.bin", obj.optNullableString("name"))
    }

    @Test
    fun parseTaskListHandlesJsonNullFieldsWithoutShowingNull() {
        val raw = JSONArray(
            """[{
                "gid":"g1",
                "status":"active",
                "dir":"/storage/emulated/0/Download/Risuko",
                "bittorrent":null,
                "errorMessage":null,
                "totalLength":"100",
                "completedLength":"50",
                "files":[{"path":null,"uris":[{"uri":"https://example.com/demo.zip"}]}]
            }]""",
        )
        val parsed = RisukoViewModel.parseTaskList(raw)
        assertEquals(1, parsed.size)
        assertEquals("https://example.com/demo.zip", parsed[0].name)
        assertNull(parsed[0].errorMessage)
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
    fun parseTaskListMapsProtocolBadgesFromKindAndUri() {
        val cases = listOf(
            Triple("torrent", "https://example.com/a.torrent", "BT"),
            Triple("torrent", "magnet:?xt=urn:btih:abc", "Magnet"),
            Triple("ed2k", "ed2k://|file|a|1|h|/", "eD2K"),
            Triple("usenet", "", "Usenet"),
            Triple("ftp", "ftp://host/file.bin", "FTP"),
            Triple("ftp", "sftp://host/file.bin", "SFTP"),
            Triple("ftp", "ftps://host/file.bin", "FTPS"),
            Triple("m3u8", "https://example.com/live.m3u8", "HLS"),
            Triple("metalink", "https://example.com/a.meta4", "Metalink"),
            Triple("media", "https://example.com/video", "Media"),
            Triple("adc", "adc://hub", "ADC"),
            Triple("gnutella", "urn:sha1:abc", "Gnutella"),
            Triple("g2", "g2://node", "G2"),
            Triple("http", "https://example.com/file.zip", "HTTP"),
        )
        val arr = JSONArray()
        cases.forEachIndexed { idx, (kind, uri, _) ->
            val files = if (uri.isNotEmpty()) {
                JSONArray().put(JSONObject().put("uris", JSONArray().put(JSONObject().put("uri", uri))))
            } else {
                JSONArray()
            }
            arr.put(
                JSONObject()
                    .put("gid", "g$idx")
                    .put("status", "active")
                    .put("kind", kind)
                    .put("files", files),
            )
        }
        val parsed = RisukoViewModel.parseTaskList(arr)
        assertEquals(cases.size, parsed.size)
        cases.forEachIndexed { idx, (_, _, expected) ->
            assertEquals("case $idx", expected, parsed[idx].protocol)
        }
    }

    @Test
    fun formatBytesIsLocaleIndependent() {
        val prev = Locale.getDefault()
        try {
            Locale.setDefault(Locale.FRANCE)
            assertEquals("512 B", RisukoViewModel.formatBytes(512L))
            assertEquals("2.0 KB", RisukoViewModel.formatBytes(2048L))
            assertEquals("1.5 MB", RisukoViewModel.formatBytes((1.5 * 1024 * 1024).toLong()))
            assertEquals("2.00 GB", RisukoViewModel.formatBytes(2L * 1024L * 1024L * 1024L))
        } finally {
            Locale.setDefault(prev)
        }
    }

    @Test
    fun sanitizeStageFilenameStripsUnsafeCharsAndPreservesExtension() {
        assertEquals("shared-file", MainActivity.sanitizeStageFilename("..."))
        assertEquals("a_b_c.torrent", MainActivity.sanitizeStageFilename("a/b:c\u0000\n.torrent"))
        val longName = "a".repeat(200) + ".metalink"
        val sanitized = MainActivity.sanitizeStageFilename(longName)
        assertTrue(sanitized.length <= 120)
        assertTrue(sanitized.endsWith(".metalink"))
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
    fun ongoingNotificationUsesTheAppLanguage() {
        val texts = RisukoUiState(strings = mapOf("task.active" to "下载中"))
        fun text(progress: Int, count: Int, detail: String, idleTitle: String) =
            RisukoForegroundService.ongoingText(texts, progress, count, detail, idleTitle)
        assertEquals("下载中 (2)" to "40%", text(40, 2, "", ""))
        assertEquals("下载中 (1)" to "下载中", text(-1, 1, "", ""))
        assertEquals("下载中 (1)" to "↓ 1 B/s", text(40, 1, "↓ 1 B/s", ""))
        assertEquals("已排程 (3)" to null, text(-1, 3, "", "已排程 (3)"))
    }

    @Test
    fun notificationChannelNamesUseTheAppLanguage() {
        val texts = RisukoUiState(
            strings = mapOf("task.active" to "下载中", "sync.category-notifications" to "通知"),
        )
        assertEquals("下载中" to "通知", RisukoForegroundService.channelNames(texts))
        assertEquals(
            "Downloading" to "Notifications",
            RisukoForegroundService.channelNames(RisukoUiState()),
        )
    }

    @Test
    fun buildExternalStorageDocIdSupportsPrimaryAndRemovableVolumes() {
        assertEquals(
            "primary:",
            MainActivity.buildExternalStorageDocId("/storage/emulated/0", "/storage/emulated/0"),
        )
        assertEquals(
            "primary:Download/Risuko",
            MainActivity.buildExternalStorageDocId(
                "/storage/emulated/0/Download/Risuko/",
                "/storage/emulated/0",
            ),
        )
        assertEquals(
            "1234-5678:Downloads/TV",
            MainActivity.buildExternalStorageDocId(
                "/storage/1234-5678/Downloads/TV",
                "/storage/emulated/0",
            ),
        )
        assertEquals(
            "1234-5678:",
            MainActivity.buildExternalStorageDocId("/storage/1234-5678", "/storage/emulated/0"),
        )
        assertNull(MainActivity.buildExternalStorageDocId("/data/user/0/app.risuko.mobile", "/storage/emulated/0"))
    }

    @Test
    fun parseTaskListDetectsActiveSeedingTorrent() {
        val raw = JSONArray().put(
            JSONObject()
                .put("gid", "seed1")
                .put("status", "active")
                .put("kind", "torrent")
                .put("totalLength", "1000")
                .put("completedLength", "1000")
                .put("dir", "/storage/emulated/0/Download/Risuko"),
        )
        val parsed = RisukoViewModel.parseTaskList(raw)
        assertEquals(1, parsed.size)
        assertTrue(parsed[0].isSeeding)
    }

    @Test
    fun parseTaskListKeepsTheStartOfAScheduledDownload() {
        fun start(status: String) = RisukoViewModel.parseTaskList(
            JSONArray().put(JSONObject().put("gid", "g").put("status", status).put("startAt", "1700000000")),
        ).single().startAt

        assertEquals(1_700_000_000L, start("scheduled"))
        assertNull(start("waiting"))
    }

    @Test
    fun parseTaskListShowsHowMuchOfTheFilesWasChecked() {
        fun torrent(status: String) = JSONObject()
            .put("gid", "g")
            .put("status", status)
            .put("kind", "torrent")
            .put("numPieces", "4")
            .put("totalLength", "200")
            .put("completedLength", "200")
        fun parsed(task: JSONObject) = RisukoViewModel.parseTaskList(JSONArray().put(task)).single()

        val checked = parsed(torrent("active").put("verifiedLength", "50"))
        assertEquals(50L, checked.verifiedLength)
        assertEquals(0.25f, checked.progress)
        assertFalse(checked.isSeeding)
        val seeding = parsed(torrent("active"))
        assertNull(seeding.verifiedLength)
        assertEquals(1f, seeding.progress)

        for (status in listOf("active", "paused", "error", "complete")) {
            assertTrue(status, torrent(status).hasFilesToCheck())
            assertFalse(status, torrent(status).put("numPieces", "0").hasFilesToCheck())
            assertFalse(status, torrent(status).put("kind", "http").hasFilesToCheck())
        }
        for (status in listOf("waiting", "scheduled", "removed")) {
            assertFalse(status, torrent(status).hasFilesToCheck())
        }
    }

    @Test
    fun theResultOfACheckIsTold() {
        val texts = RisukoUiState(
            strings = mapOf(
                "task.check-files-complete" to "{{taskName}} ok",
                "task.check-files-missing" to "{{taskName}} lacks {{size}}",
                "task.check-files-damaged" to "{{taskName}} loads {{size}}",
            ),
        )
        fun told(missing: Long, paused: Boolean) = RisukoViewModel.checkedFilesText(
            texts,
            JSONObject().put("name", "a.bin").put("missing", missing).put("paused", paused),
        )
        assertEquals("a.bin ok", told(0L, paused = false))
        assertEquals("a.bin ok", told(0L, paused = true))
        assertEquals("a.bin lacks 2.0 KB", told(2048L, paused = true))
        assertEquals("a.bin loads 2.0 KB", told(2048L, paused = false))
    }

    @Test
    fun aStartOnAnotherDayShowsItsDate() {
        val now = GregorianCalendar(2026, 11, 31, 23, 50)
        assertEquals("hm", startSkeleton(GregorianCalendar(2026, 11, 31, 23, 55), now, hours24 = false))
        assertEquals("MMMdHm", startSkeleton(GregorianCalendar(2026, 11, 30, 8, 0), now, hours24 = true))
        assertEquals("yMMMdHm", startSkeleton(GregorianCalendar(2027, 0, 1, 8, 0), now, hours24 = true))
    }

    @Test
    fun notificationSaysWhenOnlyFilesAreChecked() {
        val texts = RisukoUiState(strings = mapOf("task.checking-files" to "正在检查文件"))
        fun detail(active: Int, checking: Int) = RisukoNotifications.detailText(
            texts,
            RisukoNotifications.countsOf(JSONObject().put("num_active", active).put("num_checking", checking)),
            1024L,
            0L,
        )
        assertEquals("正在检查文件", detail(active = 2, checking = 2))
        assertEquals("↓ 1.0 KB/s  ↑ 0 B/s", detail(active = 2, checking = 1))
        assertEquals("Waiting", detail(active = 0, checking = 0))
        assertEquals(1, RisukoViewModel.parseCounts(JSONObject().put("checking", 1)).checking)
    }

    @Test
    fun aRightToLeftLineKeepsValuesAndNamesWhole() {
        fun told(rtl: Boolean): List<String> {
            val strings = mapOf(
                "task.check-files-missing" to "نقص {{taskName}}: {{size}}",
                "app.hint" to "Opens it.\nTwice.",
                "share.copies" to "{{done}}/{{total}} نسخة",
            )
            val texts = RisukoUiState(isRtl = rtl, strings = strings)
            val ev = JSONObject().put("name", "01 a.bin").put("missing", 2048L).put("paused", true)
            return listOf(
                RisukoViewModel.checkedFilesText(texts, ev),
                RisukoNotifications.detailText(texts, TaskCountsModel(active = 1), 1024L, 0L),
                texts.sizeOf(1024L, 2048L),
                texts.t("app.hint"),
                texts.tArgs("share.copies", "", "done" to 3, "total" to 5),
                texts.isolate("a.bin\n\nb.bin"),
            )
        }
        assertEquals(
            listOf(
                "نقص 01 a.bin: 2.0 KB",
                "↓ 1.0 KB/s  ↑ 0 B/s",
                "1.0 KB / 2.0 KB",
                "Opens it.\nTwice.",
                "3/5 نسخة",
                "a.bin\n\nb.bin",
            ),
            told(rtl = false),
        )
        assertEquals(
            listOf(
                "نقص \u206801 a.bin\u2069: \u20682.0 KB\u2069",
                "↓ \u20681.0 KB/s\u2069  ↑ \u20680 B/s\u2069",
                "\u20681.0 KB / 2.0 KB\u2069",
                "\u2066Opens it.\u2069\n\u2066Twice.\u2069",
                "3/5 نسخة",
                "\u2068a.bin\u2069\n\n\u2068b.bin\u2069",
            ),
            told(rtl = true),
        )
    }

    @Test
    fun extractShareIdFromLinkHandlesDeepLinksAndPlainCodes() {
        assertEquals("abc-123", RisukoViewModel.extractShareIdFromLink("risuko://share/abc-123?foo=1"))
        assertEquals("XYZ999", RisukoViewModel.extractShareIdFromLink("RISUKO://SHARE/XYZ999"))
        assertNull(RisukoViewModel.extractShareIdFromLink("ABCDEF"))
    }

    @Test
    fun pausedTasksAreNotPendingWork() {
        val counts = RisukoViewModel.parseCounts(JSONObject().put("waiting", 3).put("paused", 2))
        assertEquals(3, counts.waiting)
        assertEquals(1, counts.pendingWaiting)
        assertEquals(1, counts.heldWaiting)
        assertEquals(0, TaskCountsModel(waiting = 2, paused = 2).heldWaiting)
        assertEquals(1, TaskCountsModel(waiting = 2, paused = 2, scheduled = 1).heldWaiting)
        val scheduledOnly = TaskCountsModel(scheduled = 2)
        assertEquals(2, scheduledOnly.heldWaiting)
        assertEquals(0, scheduledOnly.soonWaiting)
        assertEquals(0, TaskCountsModel(active = 1, scheduled = 2).heldWaiting)
        assertEquals(1, TaskCountsModel(scheduled = 2, missed = 1).heldWaiting)
        val missed = RisukoViewModel.parseCounts(JSONObject().put("scheduled", 1).put("missed", 1))
        assertEquals(1, missed.scheduled)
        assertEquals(0, missed.heldWaiting)
        assertEquals(1, RisukoViewModel.parseCounts(JSONObject().put("retrying", 1)).heldWaiting)
    }

    @Test
    fun globalStatCountsOnlyWorkThatCanRun() {
        fun waiting(active: Int, waiting: Int, paused: Int, scheduled: Int, retrying: Int = 0, missed: Int = 0) =
            RisukoNotifications.countsOf(
                JSONObject()
                    .put("num_active", active)
                    .put("num_waiting", waiting)
                    .put("num_paused", paused)
                    .put("num_scheduled", scheduled)
                    .put("num_missed", missed)
                    .put("num_retrying", retrying),
            ).heldWaiting

        assertEquals(0, waiting(active = 0, waiting = 2, paused = 2, scheduled = 0))
        assertEquals(1, waiting(active = 0, waiting = 3, paused = 2, scheduled = 0))
        assertEquals(0, waiting(active = 1, waiting = 1, paused = 0, scheduled = 1))
        assertEquals(1, waiting(active = 0, waiting = 3, paused = 2, scheduled = 1))
        assertEquals(1, waiting(active = 0, waiting = 1, paused = 0, scheduled = 1))
        assertEquals(0, waiting(active = 0, waiting = 1, paused = 0, scheduled = 1, missed = 1))
        assertEquals(1, waiting(active = 0, waiting = 2, paused = 2, scheduled = 0, retrying = 1))
    }

    @Test
    fun stagedCopiesLeaveUserFilesAlone() {
        val staging = File("/cache/share-staging")
        val copies = RisukoViewModel.stagedCopies(
            listOf("/cache/share-staging/id-video.mp4", "/storage/emulated/0/Movies", "/cache/share-staging"),
            staging,
        )
        assertEquals(listOf(File(staging, "id-video.mp4")), copies)
    }

    @Test
    fun pruningKeepsStagedFilesOfALiveShare() {
        val cache = Files.createTempDirectory("prune").toFile()
        try {
            val staging = File(cache, "share-staging").apply { mkdirs() }
            val old = System.currentTimeMillis() - 48 * 3_600_000L
            val (shared, stale, fresh) = listOf("shared", "stale", "fresh").map { name ->
                File(staging, name).apply { writeText(name) }
            }
            shared.setLastModified(old)
            stale.setLastModified(old)
            MainActivity.pruneOldStagingFiles(cache, setOf(shared))
            assertEquals(setOf(shared, fresh), staging.listFiles()?.toSet())
        } finally {
            cache.deleteRecursively()
        }
    }

    @Test
    fun speedTicksDoNotChangeStateWithoutLiveTaskData() {
        val idle = RisukoUiState()
        val busy = idle.copy(
            listReads = 3L,
            downloadSpeed = 5L,
            uploadSpeed = 1L,
            overallProgress = 0.5,
            counts = TaskCountsModel(active = 1),
        )
        assertEquals(idle.withoutLiveTaskData(), busy.withoutLiveTaskData())
        assertNotEquals(idle.withoutLiveTaskData(), busy.copy(locale = "zh-CN").withoutLiveTaskData())
    }

    @Test
    fun reconcileStagedSharesPrunesFinishedSharesAndKeepsLiveOnes() = runBlocking {
        val staging = Files.createTempDirectory("share-reconcile").toFile()
        RisukoViewModel.resetStagedSharesForTest()
        try {
            val liveFile = File(staging, "live.bin").apply { writeText("live") }
            val completeFile = File(staging, "done.bin").apply { writeText("done") }
            val errorFile = File(staging, "err.bin").apply { writeText("err") }
            val cancelledFile = File(staging, "cancel.bin").apply { writeText("cancel") }
            val removedFile = File(staging, "gone.bin").apply { writeText("gone") }

            listOf(
                "s-live" to liveFile,
                "s-done" to completeFile,
                "s-err" to errorFile,
                "s-cancel" to cancelledFile,
                "s-gone" to removedFile,
            ).forEach { (id, file) ->
                RisukoViewModel.beginShareSend()
                assertEquals(emptyList<File>(), RisukoViewModel.finishShareSend(id, "preparing", listOf(file)))
            }

            val transfers = listOf(
                JSONObject().put("id", "s-live").put("status", "transferring"),
                JSONObject().put("id", "s-done").put("status", "complete"),
                JSONObject().put("id", "s-err").put("status", "error"),
                JSONObject().put("id", "s-cancel").put("status", "cancelled"),
            )
            RisukoViewModel.reconcileStagedShares(transfers)

            assertEquals(setOf(liveFile), RisukoViewModel.filesBeingShared())
            assertTrue(liveFile.exists())
            assertFalse(completeFile.exists())
            assertFalse(errorFile.exists())
            assertFalse(cancelledFile.exists())
            assertFalse(removedFile.exists())
        } finally {
            RisukoViewModel.resetStagedSharesForTest()
            staging.deleteRecursively()
        }
    }

    @Test
    fun cancelWhilePreparingDiscardsStagedFilesAndStaleSnapshotKeepsNewShare() = runBlocking {
        val staging = Files.createTempDirectory("share-race").toFile()
        RisukoViewModel.resetStagedSharesForTest()
        try {
            val racedFile = File(staging, "raced.bin").apply { writeText("raced") }
            RisukoViewModel.beginShareSend()
            RisukoViewModel.markShareCancelled("s-raced")
            val toDelete = RisukoViewModel.finishShareSend("s-raced", "preparing", listOf(racedFile))
            assertEquals(listOf(racedFile), toDelete)
            assertEquals(emptySet<File>(), RisukoViewModel.filesBeingShared())
            RisukoViewModel.deleteStagedFiles(toDelete)
            assertFalse(racedFile.exists())

            val staleGen = RisukoViewModel.currentShareSendGeneration()
            val freshFile = File(staging, "fresh.bin").apply { writeText("fresh") }
            RisukoViewModel.beginShareSend()
            assertEquals(emptyList<File>(), RisukoViewModel.finishShareSend("s-fresh", "waiting", listOf(freshFile)))

            RisukoViewModel.reconcileStagedShares(emptyList(), staleGen)
            assertEquals(setOf(freshFile), RisukoViewModel.filesBeingShared())
            assertTrue(freshFile.exists())

            RisukoViewModel.reconcileStagedShares(emptyList(), RisukoViewModel.currentShareSendGeneration())
            assertEquals(emptySet<File>(), RisukoViewModel.filesBeingShared())
            assertFalse(freshFile.exists())
        } finally {
            RisukoViewModel.resetStagedSharesForTest()
            staging.deleteRecursively()
        }
    }

    @Test
    fun languageSwitchUpdatesRenderedOngoingNotificationAcrossStates() {
        val en = RisukoUiState(
            strings = mapOf(
                "task.active" to "Downloading",
                "task.waiting" to "Waiting",
                "task.checking-files" to "Checking files",
                "task.scheduled" to "Scheduled",
            ),
        )
        val zh = RisukoUiState(
            strings = mapOf(
                "task.active" to "下载中",
                "task.waiting" to "等待中",
                "task.checking-files" to "正在检查文件",
                "task.scheduled" to "已排程",
            ),
        )
        val ar = RisukoUiState(
            isRtl = true,
            strings = mapOf("task.active" to "جارٍ التنزيل"),
        )

        val scheduledSnap = RisukoNotifications.SyncSnapshot(TaskCountsModel(scheduled = 2), -1.0, 0L, 0L)
        val enScheduled = RisukoNotifications.renderOngoing(en, scheduledSnap)!!
        val zhScheduled = RisukoNotifications.renderOngoing(zh, scheduledSnap)!!
        assertEquals("Scheduled (2)", enScheduled.idleTitle)
        assertEquals("已排程 (2)", zhScheduled.idleTitle)
        assertNotEquals(
            RisukoForegroundService.ongoingContent(en, enScheduled.progress, enScheduled.count, enScheduled.detail, enScheduled.idleTitle),
            RisukoForegroundService.ongoingContent(zh, zhScheduled.progress, zhScheduled.count, zhScheduled.detail, zhScheduled.idleTitle),
        )

        val waitingSnap = RisukoNotifications.SyncSnapshot(TaskCountsModel(waiting = 1), -1.0, 0L, 0L)
        val enWaiting = RisukoNotifications.renderOngoing(en, waitingSnap)!!
        val zhWaiting = RisukoNotifications.renderOngoing(zh, waitingSnap)!!
        assertEquals("Waiting", enWaiting.detail)
        assertEquals("等待中", zhWaiting.detail)
        assertNotEquals(
            RisukoForegroundService.ongoingContent(en, enWaiting.progress, enWaiting.count, enWaiting.detail, enWaiting.idleTitle),
            RisukoForegroundService.ongoingContent(zh, zhWaiting.progress, zhWaiting.count, zhWaiting.detail, zhWaiting.idleTitle),
        )

        val checkingSnap = RisukoNotifications.SyncSnapshot(TaskCountsModel(active = 1, checking = 1), 0.5, 0L, 0L)
        assertEquals("正在检查文件", RisukoNotifications.renderOngoing(zh, checkingSnap)!!.detail)

        val activeSnap = RisukoNotifications.SyncSnapshot(TaskCountsModel(active = 2), 0.4, 1024L, 512L)
        val enActive = RisukoNotifications.renderOngoing(en, activeSnap)!!
        val arActive = RisukoNotifications.renderOngoing(ar, activeSnap)!!
        assertEquals("↓ 1.0 KB/s  ↑ 512 B/s", enActive.detail)
        assertEquals("↓ \u20681.0 KB/s\u2069  ↑ \u2068512 B/s\u2069", arActive.detail)
        assertNotEquals(
            RisukoForegroundService.ongoingContent(en, enActive.progress, enActive.count, enActive.detail, enActive.idleTitle),
            RisukoForegroundService.ongoingContent(ar, arActive.progress, arActive.count, arActive.detail, arActive.idleTitle),
        )
    }

    @Test
    fun deniedForegroundStartMarksServiceTimedOutUntilReset() {
        RisukoForegroundService.resetTimeout()
        assertFalse(RisukoForegroundService.isTimedOut())

        assertFalse(
            RisukoForegroundService.runForegroundStart(
                start = { throw IllegalStateException("background start denied") },
                onIllegalState = {},
                onSecurity = {},
            ),
        )
        assertTrue(RisukoForegroundService.isTimedOut())

        RisukoForegroundService.resetTimeout()
        assertFalse(RisukoForegroundService.isTimedOut())

        assertFalse(
            RisukoForegroundService.runForegroundStart(
                start = { throw SecurityException("fgs permission denied") },
                onIllegalState = {},
                onSecurity = {},
            ),
        )
        assertTrue(RisukoForegroundService.isTimedOut())

        RisukoForegroundService.resetTimeout()
        assertTrue(
            RisukoForegroundService.runForegroundStart(
                start = {},
                onIllegalState = {},
                onSecurity = {},
            ),
        )
        assertFalse(RisukoForegroundService.isTimedOut())
    }

    @Test
    fun shareCardTitleIsolatesCountSuffixInRightToLeftLocales() {
        val ltr = RisukoUiState(isRtl = false)
        val rtl = RisukoUiState(isRtl = true)
        assertEquals("report.pdf", shareCardTitle(ltr, "report.pdf", 1))
        assertEquals("report.pdf (+2)", shareCardTitle(ltr, "report.pdf", 3))
        assertEquals("\u2068report.pdf\u2069", shareCardTitle(rtl, "report.pdf", 1))
        assertEquals("\u2068report.pdf\u2069 \u2068(+2)\u2069", shareCardTitle(rtl, "report.pdf", 3))
    }
}
