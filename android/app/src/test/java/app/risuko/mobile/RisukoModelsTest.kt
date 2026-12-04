package app.risuko.mobile

import app.risuko.mobile.bridge.RisukoBridge
import app.risuko.mobile.bridge.RisukoViewModel
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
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
}
