package app.risuko.mobile

import app.risuko.mobile.bridge.RisukoBridge
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.flow.take
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Test

class RisukoBridgeTest {
    @Test
    fun aBusyCollectorStillGetsEveryEventInOrder() = runBlocking {
        val got = mutableListOf<Int>()
        val collector = launch(start = CoroutineStart.UNDISPATCHED) {
            RisukoBridge.events.take(1000).collect { got.add(it.getInt("n")) }
        }
        repeat(1000) { RisukoBridge.onCoreEvent("""{"n":$it}""") }
        withTimeout(5000) { collector.join() }
        assertEquals((0 until 1000).toList(), got)
    }
}
