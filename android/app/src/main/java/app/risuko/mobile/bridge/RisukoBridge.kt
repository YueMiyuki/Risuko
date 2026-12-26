package app.risuko.mobile.bridge

import android.content.Context
import android.os.Environment
import java.io.File
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.asSharedFlow
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import org.json.JSONObject

object RisukoBridge {
    // A bounded buffer drops alerts whenever the main thread falls behind
    private val _events = MutableSharedFlow<CoreEvent>(extraBufferCapacity = Int.MAX_VALUE)
    val events: SharedFlow<CoreEvent> = _events.asSharedFlow()

    private var isLoaded = false

    // An alarm and an opening window can both get here, and two at once would start two cores
    private val startLock = Mutex()

    @JvmStatic
    external fun nativeInit(context: Context, filesDir: String, cacheDir: String, downloadDir: String, isOpened: Boolean): String?

    @JvmStatic external fun nativeCall(request: String): String?

    @JvmStatic
    fun onCoreEvent(eventJson: String) {
        val event = runCatching { parseEvent(JSONObject(eventJson)) }.getOrNull() ?: return
        _events.tryEmit(event)
    }

    @Synchronized
    private fun load() {
        if (isLoaded) return
        System.loadLibrary("risuko_mobile")
        isLoaded = true
    }

    // Locked before the first suspension, so a call made next waits for the engine
    suspend fun start(context: Context, isOpened: Boolean): Result<Unit> = startLock.withLock {
        withContext(Dispatchers.IO) {
            val app = context.applicationContext
            val downloads = Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOWNLOADS)
                ?.let { File(it, "Risuko") }
                ?: File(app.getExternalFilesDir(null) ?: app.filesDir, "Downloads")
            runCatching {
                load()
                val raw = nativeInit(
                    app,
                    app.filesDir.absolutePath,
                    app.cacheDir.absolutePath,
                    downloads.absolutePath,
                    isOpened,
                )
                answer(raw).getOrThrow().let { }
            }
        }
    }

    internal suspend fun <T> call(method: String, params: JSONObject?, parse: (Any) -> T): Result<T> {
        startLock.withLock {}
        return withContext(Dispatchers.IO) {
            runCatching {
                load()
                val request = JSONObject().put("method", method)
                if (params != null) request.put("params", params)
                parse(answer(nativeCall(request.toString())).getOrThrow())
            }
        }
    }

    internal fun answer(raw: String?): Result<Any> = runCatching {
        val envelope = JSONObject(checkNotNull(raw) { "No answer from the engine" })
        check(!envelope.has("err")) { envelope.optString("err") }
        envelope.get("ok")
    }
}
