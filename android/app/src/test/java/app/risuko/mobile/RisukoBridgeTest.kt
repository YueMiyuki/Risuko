package app.risuko.mobile

import app.risuko.mobile.bridge.CoreEvent
import app.risuko.mobile.bridge.RisukoBridge
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.flow.take
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class RisukoBridgeTest {
    @Test
    fun anAnswerIsAValueOrTheEnginesError() {
        assertEquals("MAX", RisukoBridge.answer("""{"ok":"MAX"}""").getOrThrow())
        assertEquals("denied", RisukoBridge.answer("""{"err":"denied"}""").exceptionOrNull()?.message)
        assertTrue(RisukoBridge.answer(null).isFailure)
        assertTrue(RisukoBridge.answer("not json").isFailure)
    }

    @Test
    fun aBusyCollectorStillGetsEveryEventInOrder() = runBlocking {
        val got = mutableListOf<String>()
        val collector = launch(start = CoroutineStart.UNDISPATCHED) {
            RisukoBridge.events.take(1000).collect { got.add((it as CoreEvent.DownloadComplete).gid) }
        }
        repeat(1000) { RisukoBridge.onCoreEvent("""{"kind":"download-complete","gid":"$it"}""") }
        withTimeout(5000) { collector.join() }
        assertEquals((0 until 1000).map { it.toString() }, got)
    }
}
