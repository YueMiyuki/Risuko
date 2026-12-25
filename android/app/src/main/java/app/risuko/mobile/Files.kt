package app.risuko.mobile

import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Environment
import android.os.ParcelFileDescriptor
import android.provider.DocumentsContract
import android.provider.OpenableColumns
import android.system.Os
import android.system.OsConstants
import android.util.Log
import android.webkit.MimeTypeMap
import androidx.core.content.FileProvider
import java.io.File
import java.io.FileInputStream
import java.io.IOException
import java.util.Locale
import java.util.UUID
import java.util.concurrent.TimeUnit

private const val TAG = "RisukoFiles"
internal const val MAX_METADATA_STAGE_BYTES = 64L * 1024L * 1024L
internal const val MAX_SHARE_STAGE_BYTES = 2L * 1024L * 1024L * 1024L

// Copies of what other apps hand over, since the engine reads plain files
internal fun stagingDir(context: Context) = File(context.cacheDir, "share-staging")

internal fun pruneOldStagingFiles(stagingDir: File, keep: Set<File>) {
    val cutoff = System.currentTimeMillis() - TimeUnit.HOURS.toMillis(24)
    stagingDir.listFiles()?.forEach { child ->
        if (child.isFile && child !in keep && child.lastModified() < cutoff) {
            child.delete()
        }
    }
}

internal fun sanitizeStageFilename(raw: String): String {
    val cleaned = buildString(raw.length) {
        for (ch in raw) {
            if (ch.code < 0x20 || ch.code == 0x7f) continue
            if (ch in "\\/:*?\"<>|") append('_') else append(ch)
        }
    }.trim().trimStart('.')
    val base = cleaned.ifBlank { "shared-file" }
    if (base.length <= 120) return base
    val dot = base.lastIndexOf('.')
    if (dot in 1 until base.length - 1) {
        val ext = base.substring(dot)
        if (ext.length <= 16) return base.substring(0, 120 - ext.length) + ext
    }
    return base.substring(0, 120)
}

internal fun isMetadataFilename(name: String): Boolean {
    val lower = name.lowercase(Locale.ROOT)
    return listOf(".torrent", ".nzb", ".meta4", ".metalink").any(lower::endsWith)
}

// The core tells torrents, NZBs and Metalinks apart by the name, which not every app provides
internal fun metadataName(name: String, mimeType: String?): String {
    if (isMetadataFilename(name)) return name
    return name + when (mimeType) {
        "application/x-bittorrent" -> ".torrent"
        "application/x-nzb" -> ".nzb"
        "application/metalink4+xml" -> ".meta4"
        "application/metalink+xml" -> ".metalink"
        else -> ""
    }
}

// Another app can hand over a link to one of our own files, to make us share it
private fun isInsidePrivateAppData(context: Context, pfd: ParcelFileDescriptor): Boolean {
    val dataDir = runCatching { File(context.applicationInfo.dataDir).canonicalFile }.getOrNull() ?: return true
    val linkTarget = runCatching { Os.readlink("/proc/self/fd/${pfd.fd}") }.getOrNull() ?: return true
    if (!linkTarget.startsWith("/")) {
        val st = runCatching { Os.fstat(pfd.fileDescriptor) }.getOrNull() ?: return true
        return !OsConstants.S_ISFIFO(st.st_mode)
    }
    val resolved = runCatching { File(linkTarget).canonicalFile }.getOrNull() ?: return true
    val staging = runCatching { stagingDir(context).canonicalFile }.getOrNull()
    if (staging != null && resolved.startsWith(staging)) return false
    return resolved == dataDir || resolved.startsWith(dataDir)
}

internal fun stageUri(context: Context, uriString: String, maxBytesOverride: Long? = null): String? {
    if (uriString.isBlank()) return null
    if (!uriString.startsWith("content://") && !uriString.startsWith("file://")) return uriString
    var outFile: File? = null
    return try {
        val uri = Uri.parse(uriString)
        val authority = uri.authority.orEmpty()
        if (authority.equals("${context.packageName}.fileprovider", ignoreCase = true) ||
            authority.equals(context.packageName, ignoreCase = true)
        ) {
            throw SecurityException("Refusing to stage app-owned FileProvider URI")
        }
        val displayName = queryDisplayName(context, uri)
            ?: uri.lastPathSegment?.substringAfterLast('/')
            ?: "shared-file"
        var safeName = sanitizeStageFilename(displayName)
        if (maxBytesOverride == MAX_METADATA_STAGE_BYTES) {
            safeName = metadataName(safeName, context.contentResolver.getType(uri))
        }
        val maxBytes = maxBytesOverride
            ?: if (isMetadataFilename(safeName)) MAX_METADATA_STAGE_BYTES else MAX_SHARE_STAGE_BYTES
        val target = File(stagingDir(context).apply { mkdirs() }, "${UUID.randomUUID()}-$safeName")
        outFile = target
        context.contentResolver.openFileDescriptor(uri, "r")?.use { pfd ->
            if (isInsidePrivateAppData(context, pfd)) {
                throw SecurityException("Refusing to stage private app data file")
            }
            if (pfd.statSize > maxBytes) throw IOException("File exceeds maximum staging size")
            FileInputStream(pfd.fileDescriptor).use { input ->
                target.outputStream().use { output ->
                    val buffer = ByteArray(64 * 1024)
                    var written = 0L
                    while (true) {
                        val read = input.read(buffer)
                        if (read < 0) break
                        written += read
                        if (written > maxBytes) throw IOException("File exceeds maximum staging size")
                        output.write(buffer, 0, read)
                    }
                }
            }
        } ?: return null
        target.absolutePath
    } catch (e: Exception) {
        outFile?.delete()
        Log.w(TAG, "staging failed for $uriString", e)
        null
    }
}

private fun queryDisplayName(context: Context, uri: Uri): String? {
    context.contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { cursor ->
        if (cursor.moveToFirst()) {
            val index = cursor.getColumnIndex(OpenableColumns.DISPLAY_NAME)
            if (index >= 0) return cursor.getString(index)
        }
    }
    return null
}

sealed interface OpenOutcome {
    data object Opened : OpenOutcome
    data object NoHandler : OpenOutcome
    data object BadPath : OpenOutcome
    data class Failed(val message: String) : OpenOutcome
}

private inline fun openOrExplain(open: () -> OpenOutcome): OpenOutcome = try {
    open()
} catch (e: ActivityNotFoundException) {
    OpenOutcome.NoHandler
} catch (e: Exception) {
    Log.w(TAG, "open failed", e)
    OpenOutcome.Failed(e.message.orEmpty())
}

fun openFile(activity: Context, path: String, chooserTitle: String): OpenOutcome = openOrExplain {
    if (path.isBlank()) return OpenOutcome.BadPath
    val extension = path.substringAfterLast('/').substringAfterLast('.', "").lowercase(Locale.ROOT)
    val mime = MimeTypeMap.getSingleton().getMimeTypeFromExtension(extension) ?: "*/*"
    val intent = Intent(Intent.ACTION_VIEW).apply {
        setDataAndType(openUri(activity, path), mime)
        addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_GRANT_READ_URI_PERMISSION)
    }
    activity.startActivity(Intent.createChooser(intent, chooserTitle))
    OpenOutcome.Opened
}

private fun openUri(context: Context, path: String): Uri {
    if (path.startsWith("content://")) return Uri.parse(path)
    val filePath = if (path.startsWith("file://")) Uri.parse(path).path ?: path.removePrefix("file://") else path
    val file = File(filePath).canonicalFile
    val allowedRoots = listOfNotNull(
        context.getExternalFilesDir(null),
        context.cacheDir,
        Environment.getExternalStorageDirectory(),
    ).map { it.canonicalFile }
    if (allowedRoots.none { file.startsWith(it) }) {
        throw SecurityException("open_path only allows downloads and app-owned files")
    }
    return FileProvider.getUriForFile(context, "${context.packageName}.fileprovider", file)
}

// File managers differ in what they answer, so the forms are tried from the best one down
fun revealFolder(activity: Context, path: String, chooserTitle: String): OpenOutcome = openOrExplain {
    val docId = buildExternalStorageDocId(path) ?: return OpenOutcome.BadPath
    val authority = "com.android.externalstorage.documents"
    val directory = DocumentsContract.Document.MIME_TYPE_DIR
    val document = DocumentsContract.buildDocumentUri(authority, docId)
    val inTree = runCatching {
        DocumentsContract.buildDocumentUriUsingTree(DocumentsContract.buildTreeDocumentUri(authority, docId), docId)
    }.getOrNull()
    fun view(uri: Uri, mime: String?) = Intent(Intent.ACTION_VIEW).apply {
        if (mime != null) setDataAndType(uri, mime) else data = uri
        addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
    }
    val chooser = Intent.createChooser(view(document, directory), chooserTitle)
        .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
    val attempts = listOfNotNull(
        inTree?.let { view(it, directory) to view(it, directory) },
        inTree?.let { view(it, null) to view(it, null) },
        view(document, directory) to view(document, directory),
        view(document, directory) to chooser,
        view(document, null) to view(document, null),
    )
    var failure: OpenOutcome = OpenOutcome.NoHandler
    for ((probe, intent) in attempts) {
        if (activity.packageManager.queryIntentActivities(probe, 0).isEmpty()) continue
        val outcome = openOrExplain {
            activity.startActivity(intent)
            OpenOutcome.Opened
        }
        if (outcome == OpenOutcome.Opened) return outcome
        failure = outcome
    }
    failure
}

internal fun buildExternalStorageDocId(path: String, primaryRootOverride: String? = null): String? {
    if (path.isBlank()) return null
    val primaryRoot = (
        primaryRootOverride
            ?: runCatching { Environment.getExternalStorageDirectory().canonicalPath }.getOrNull()
            ?: "/storage/emulated/0"
        ).trimEnd('/')
    val normalized = if (primaryRootOverride != null) {
        path.trimEnd('/')
    } else {
        runCatching { File(path).canonicalPath }.getOrNull()?.trimEnd('/') ?: path.trimEnd('/')
    }
    for (root in listOf(primaryRoot, "/storage/emulated/0")) {
        if (normalized == root) return "primary:"
        if (normalized.startsWith("$root/")) return "primary:${normalized.removePrefix("$root/")}"
    }
    if (!normalized.startsWith("/storage/")) return null
    val rest = normalized.removePrefix("/storage/")
    if (rest.isEmpty() || rest == "emulated" || rest.startsWith("emulated/")) return null
    return "${rest.substringBefore('/')}:${rest.substringAfter('/', "")}"
}
