package app.risuko.mobile

import android.annotation.SuppressLint
import android.content.Context
import android.os.PowerManager

object KeepAwake {
    private var lock: PowerManager.WakeLock? = null
    private var busy = false
    private var serviceUp = false

    val held: Boolean get() = lock != null

    fun setBusy(context: Context, value: Boolean) {
        busy = value
        update(context)
    }

    fun setServiceUp(context: Context, value: Boolean) {
        serviceUp = value
        update(context)
    }

    // A download has no set end, and the lock goes with its service or the process at the latest
    @SuppressLint("WakelockTimeout")
    private fun update(context: Context) {
        val wanted = busy && serviceUp
        if (wanted == held) return
        lock?.release()
        lock = if (wanted) {
            context.getSystemService(PowerManager::class.java)
                ?.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "risuko:download")
                ?.apply { acquire() }
        } else {
            null
        }
    }
}
