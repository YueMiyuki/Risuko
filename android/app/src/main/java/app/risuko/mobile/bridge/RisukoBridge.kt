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
    @Volatile
    private var loaded = false

    // A bounded buffer drops alerts whenever the main thread falls behind
    private val _events = MutableSharedFlow<JSONObject>(extraBufferCapacity = Int.MAX_VALUE)
    val events: SharedFlow<JSONObject> = _events.asSharedFlow()

    fun ensureLoaded() {
        if (!loaded) {
            synchronized(this) {
                if (!loaded) {
                    System.loadLibrary("risuko_mobile")
                    loaded = true
                }
            }
        }
    }

    @JvmStatic
    external fun nativeInit(
        context: Context,
        filesDir: String,
        cacheDir: String,
        defaultDownloadDir: String,
        opened: Boolean,
    ): String?

    @JvmStatic
    external fun nativeCall(method: String, paramsJson: String): String?

    @JvmStatic
    fun onCoreEvent(eventJson: String) {
        try {
            _events.tryEmit(JSONObject(eventJson))
        } catch (_: Throwable) {
        }
    }

    // An alarm and an opening window can both get here, and two at once would start two cores
    private val startLock = Mutex()

    suspend fun start(context: Context, opened: Boolean): Result<JSONObject> =
        withContext(Dispatchers.IO) {
            val app = context.applicationContext
            val downloadsDir = Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOWNLOADS)
                ?.let { File(it, "Risuko") }
                ?.absolutePath
                ?: File(app.getExternalFilesDir(null) ?: app.filesDir, "Downloads").absolutePath
            startLock.withLock {
                try {
                    ensureLoaded()
                    parseEnvelope(
                        nativeInit(app, app.filesDir.absolutePath, app.cacheDir.absolutePath, downloadsDir, opened),
                    )
                } catch (t: Throwable) {
                    Result.failure(t)
                }
            }
        }

    suspend fun call(method: String, params: JSONObject = JSONObject()): Result<Any?> =
        withContext(Dispatchers.IO) {
            try {
                ensureLoaded()
                val raw = nativeCall(method, params.toString())
                parseCallEnvelope(raw)
            } catch (t: Throwable) {
                Result.failure(t)
            }
        }

    internal fun parseEnvelope(raw: String?): Result<JSONObject> {
        if (raw == null) {
            return Result.failure(IllegalStateException("JNI returned null response"))
        }
        return try {
            val obj = JSONObject(raw)
            if (obj.has("err")) {
                Result.failure(IllegalStateException(obj.optString("err", "Unknown error")))
            } else {
                Result.success(obj)
            }
        } catch (t: Throwable) {
            Result.failure(t)
        }
    }

    internal fun parseCallEnvelope(raw: String?): Result<Any?> =
        parseEnvelope(raw).map { it.opt("ok") }
}

fun JSONObject.optCleanString(key: String, fallback: String = ""): String {
    if (!has(key) || isNull(key)) return fallback
    val v = optString(key, fallback)
    return if (v == "null") fallback else v
}

fun JSONObject.optNullableString(key: String): String? {
    if (!has(key) || isNull(key)) return null
    val v = optString(key, "")
    return v.takeIf { it.isNotBlank() && it != "null" }
}
