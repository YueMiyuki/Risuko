package app.risuko.mobile.bridge

import android.content.Context
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.asSharedFlow
import kotlinx.coroutines.withContext
import org.json.JSONObject

object RisukoBridge {
    @Volatile
    private var loaded = false

    private val _events = MutableSharedFlow<JSONObject>(extraBufferCapacity = 128)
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

    suspend fun init(
        context: Context,
        filesDir: String,
        cacheDir: String,
        defaultDownloadDir: String,
    ): Result<JSONObject> =
        withContext(Dispatchers.IO) {
            try {
                ensureLoaded()
                parseEnvelope(nativeInit(context.applicationContext, filesDir, cacheDir, defaultDownloadDir))
            } catch (t: Throwable) {
                Result.failure(t)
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

    internal fun parseCallEnvelope(raw: String?): Result<Any?> {
        if (raw == null) {
            return Result.failure(IllegalStateException("JNI returned null response"))
        }
        return try {
            val obj = JSONObject(raw)
            if (obj.has("err")) {
                Result.failure(IllegalStateException(obj.optString("err", "Unknown error")))
            } else {
                Result.success(obj.opt("ok"))
            }
        } catch (t: Throwable) {
            Result.failure(t)
        }
    }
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
