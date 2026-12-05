package app.risuko.mobile

import app.risuko.mobile.bridge.RisukoBridge
import app.risuko.mobile.bridge.RisukoViewModel
import app.risuko.mobile.bridge.optCleanString
import app.risuko.mobile.bridge.optNullableString
import app.risuko.mobile.ui.screens.selectAxisLabels
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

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
    fun formatBytesFormatsUnits() {
        assertEquals("512 B", RisukoViewModel.formatBytes(512L))
        assertEquals("2.0 KB", RisukoViewModel.formatBytes(2048L))
        assertEquals("1.5 MB", RisukoViewModel.formatBytes((1.5 * 1024 * 1024).toLong()))
        assertEquals("2.00 GB", RisukoViewModel.formatBytes(2L * 1024L * 1024L * 1024L))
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
}
