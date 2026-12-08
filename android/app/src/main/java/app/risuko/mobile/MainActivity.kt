package app.risuko.mobile

import android.Manifest
import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.content.res.Configuration
import android.graphics.Color
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Environment
import android.os.Looper
import android.os.ParcelFileDescriptor
import android.provider.DocumentsContract
import android.provider.OpenableColumns
import android.provider.Settings
import android.system.Os
import android.system.OsConstants
import android.util.Log
import android.webkit.MimeTypeMap
import androidx.activity.ComponentActivity
import androidx.activity.SystemBarStyle
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.activity.viewModels
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.core.app.ActivityCompat
import androidx.core.content.ContextCompat
import androidx.core.content.FileProvider
import androidx.core.content.IntentCompat
import androidx.core.view.WindowCompat
import androidx.lifecycle.lifecycleScope
import app.risuko.mobile.bridge.RisukoViewModel
import app.risuko.mobile.ui.RisukoApp
import app.risuko.mobile.ui.theme.RisukoTheme
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.io.File
import java.io.FileInputStream
import java.io.IOException
import java.util.Locale
import java.util.UUID
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

class MainActivity : ComponentActivity() {
    private val viewModel: RisukoViewModel by viewModels()
    private var directoryCallback: ((String?) -> Unit)? = null
    private var fileCallback: ((List<String>) -> Unit)? = null
    private var filePickerMaxBytes: Long = MAX_SHARE_STAGE_BYTES
    private var requestedNotificationPermission = false

    private val notificationPermissionLauncher =
        registerForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
            if (granted) {
                RisukoForegroundService.refreshIfActive(this)
            }
        }

    private val directoryPicker =
        registerForActivityResult(ActivityResultContracts.OpenDocumentTree()) { uri: Uri? ->
            if (uri != null) {
                try {
                    contentResolver.takePersistableUriPermission(
                        uri,
                        Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_WRITE_URI_PERMISSION,
                    )
                } catch (_: Exception) {
                }
            }
            val resolved = uri?.let { treeUriToPath(it) ?: it.toString() }
            directoryCallback?.invoke(resolved)
            directoryCallback = null
        }

    private val filePicker =
        registerForActivityResult(ActivityResultContracts.OpenMultipleDocuments()) { uris: List<Uri> ->
            val callback = fileCallback
            val maxBytes = filePickerMaxBytes
            fileCallback = null
            if (callback == null) return@registerForActivityResult
            lifecycleScope.launch(Dispatchers.IO) {
                val staged = uris.mapNotNull { stageContentUri(it.toString(), maxBytes) }
                withContext(Dispatchers.Main) {
                    if (uris.isNotEmpty() && staged.size < uris.size) {
                        viewModel.showToast("Some selected files could not be opened")
                    }
                    callback.invoke(staged)
                }
            }
        }

    override fun onCreate(savedInstanceState: Bundle?) {
        current = this
        appContext = applicationContext
        enableEdgeToEdge()
        super.onCreate(savedInstanceState)
        val initialDark =
            (resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK) == Configuration.UI_MODE_NIGHT_YES
        setSystemBarsForTheme(initialDark)
        lifecycleScope.launch(Dispatchers.IO) {
            pruneOldStagingFiles(cacheDir)
        }
        if (savedInstanceState == null) {
            handleIntent(intent)
        }

        setContent {
            val uiState by viewModel.state.collectAsState()
            val dark = when (uiState.themePref.lowercase(Locale.ROOT)) {
                "dark" -> true
                "light" -> false
                else -> androidx.compose.foundation.isSystemInDarkTheme()
            }
            LaunchedEffect(dark) {
                setSystemBarsForTheme(dark)
            }
            RisukoTheme(
                themePref = uiState.themePref,
                dynamicColor = uiState.dynamicColor,
                isRtl = uiState.isRtl,
            ) {
                RisukoApp(
                    viewModel = viewModel,
                    onPickDirectory = { cb ->
                        directoryCallback = cb
                        directoryPicker.launch(null)
                    },
                    onPickFiles = { mimeTypes, cb ->
                        fileCallback = cb
                        val isMetadataPicker = mimeTypes.any {
                            it == "application/x-bittorrent" ||
                                it == "application/x-nzb" ||
                                it == "application/metalink4+xml"
                        }
                        filePickerMaxBytes = if (isMetadataPicker) MAX_METADATA_STAGE_BYTES else MAX_SHARE_STAGE_BYTES
                        filePicker.launch(mimeTypes.toTypedArray())
                    },
                    onOpenExternalUrl = { url ->
                        try {
                            startActivity(Intent(Intent.ACTION_VIEW, Uri.parse(url)))
                        } catch (_: Exception) {
                        }
                    },
                    onRequestStorageAccess = { requestExternalStorageAccess() },
                    onFinishApp = { finish() },
                )
            }
        }
    }

    override fun onResume() {
        super.onResume()
        RisukoForegroundService.resetTimeout()
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        handleIntent(intent)
    }

    override fun onDestroy() {
        if (current === this) {
            current = null
        }
        super.onDestroy()
    }

    private fun stageIncomingUrisAsync(uris: List<Uri>) {
        if (uris.isEmpty()) return
        lifecycleScope.launch(Dispatchers.IO) {
            val stagedFiles = mutableListOf<String>()
            val plainUris = mutableListOf<String>()
            var failed = 0
            for (uri in uris) {
                val raw = uri.toString()
                if (raw.startsWith("content://")) {
                    val staged = stageContentUri(raw, MAX_METADATA_STAGE_BYTES)
                    if (staged != null) {
                        stagedFiles.add(staged)
                    } else {
                        failed += 1
                    }
                } else if (raw.isNotBlank()) {
                    plainUris.add(raw)
                }
            }
            withContext(Dispatchers.Main) {
                if (stagedFiles.isNotEmpty()) {
                    viewModel.handleIncomingFiles(stagedFiles)
                }
                for (u in plainUris) {
                    viewModel.handleIncomingUri(u)
                }
                if (failed > 0) {
                    viewModel.showToast("Failed to import $failed shared file(s)")
                }
            }
        }
    }

    private fun handleIntent(intent: Intent?) {
        if (intent == null) return
        when (intent.action) {
            Intent.ACTION_VIEW, ARC_ACTION_VIEW -> {
                val dataUri = intent.data
                val raw = intent.dataString?.takeIf { it.isNotBlank() }
                intent.data = null
                if (dataUri != null && raw != null) {
                    if (raw.startsWith("content://")) {
                        stageIncomingUrisAsync(listOf(dataUri))
                    } else {
                        viewModel.handleIncomingUri(raw)
                    }
                }
            }
            Intent.ACTION_SEND -> {
                val text = intent.getStringExtra(Intent.EXTRA_TEXT)
                if (!text.isNullOrBlank()) {
                    intent.removeExtra(Intent.EXTRA_TEXT)
                    viewModel.handleIncomingUri(text.trim())
                    return
                }
                val stream = IntentCompat.getParcelableExtra(intent, Intent.EXTRA_STREAM, Uri::class.java)
                intent.removeExtra(Intent.EXTRA_STREAM)
                if (stream != null) {
                    stageIncomingUrisAsync(listOf(stream))
                }
            }
            Intent.ACTION_SEND_MULTIPLE -> {
                val list = IntentCompat.getParcelableArrayListExtra(intent, Intent.EXTRA_STREAM, Uri::class.java)
                intent.removeExtra(Intent.EXTRA_STREAM)
                if (!list.isNullOrEmpty()) {
                    stageIncomingUrisAsync(list)
                }
            }
        }
    }

    private fun hasExternalStorageAccess(): Boolean {
        return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            Environment.isExternalStorageManager()
        } else {
            ContextCompat.checkSelfPermission(this, Manifest.permission.WRITE_EXTERNAL_STORAGE) ==
                PackageManager.PERMISSION_GRANTED
        }
    }

    private fun requestExternalStorageAccess(): Boolean {
        if (hasExternalStorageAccess()) return true
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            val packageUri = Uri.parse("package:$packageName")
            val intent = Intent(Settings.ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION, packageUri)
            try {
                startActivity(intent)
            } catch (_: Exception) {
                startActivity(Intent(Settings.ACTION_MANAGE_ALL_FILES_ACCESS_PERMISSION))
            }
        } else {
            ActivityCompat.requestPermissions(this, arrayOf(Manifest.permission.WRITE_EXTERNAL_STORAGE), 4737)
        }
        return false
    }

    private fun setSystemBarsForTheme(darkMode: Boolean) {
        val navScrimLight = Color.rgb(253, 248, 255)
        val navScrimDark = Color.rgb(20, 18, 24)
        val statusBarStyle = if (darkMode) {
            SystemBarStyle.dark(Color.TRANSPARENT)
        } else {
            SystemBarStyle.light(Color.TRANSPARENT, Color.TRANSPARENT)
        }
        val navigationBarStyle = if (darkMode) {
            SystemBarStyle.dark(navScrimDark)
        } else {
            SystemBarStyle.light(navScrimLight, navScrimDark)
        }
        enableEdgeToEdge(statusBarStyle, navigationBarStyle)
        WindowCompat.getInsetsController(window, window.decorView).apply {
            isAppearanceLightStatusBars = !darkMode
            isAppearanceLightNavigationBars = !darkMode
        }
    }

    private fun ensureNotificationPermission() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) return
        if (ContextCompat.checkSelfPermission(this, Manifest.permission.POST_NOTIFICATIONS) == PackageManager.PERMISSION_GRANTED) return
        if (requestedNotificationPermission) return
        requestedNotificationPermission = true
        notificationPermissionLauncher.launch(Manifest.permission.POST_NOTIFICATIONS)
    }

    private fun treeUriToPath(uri: Uri): String? {
        return try {
            val docId = DocumentsContract.getTreeDocumentId(uri)
            val parts = docId.split(":", limit = 2)
            if (parts.size != 2) return null
            val volume = parts[0]
            val rel = parts[1].trim('/')
            when {
                volume.equals("primary", ignoreCase = true) -> {
                    val base = Environment.getExternalStorageDirectory().absolutePath.trimEnd('/')
                    if (rel.isEmpty()) base else "$base/$rel"
                }
                volume.isNotEmpty() && !volume.contains('/') && !volume.contains("..") -> {
                    if (rel.isEmpty()) "/storage/$volume" else "/storage/$volume/$rel"
                }
                else -> null
            }
        } catch (_: Exception) {
            null
        }
    }

    companion object {
        @Volatile
        private var current: MainActivity? = null

        @Volatile
        private var appContext: Context? = null

        private const val ARC_ACTION_VIEW = "org.chromium.arc.intent.action.VIEW"
        private const val STAGE_TAG = "RisukoStage"
        private const val REVEAL_TAG = "RisukoReveal"
        private const val OPEN_TAG = "RisukoOpen"
        private const val MAX_METADATA_STAGE_BYTES = 64L * 1024L * 1024L
        private const val MAX_SHARE_STAGE_BYTES = 2L * 1024L * 1024L * 1024L

        @JvmStatic
        fun requestNotificationPermissionIfActive() {
            current?.runOnUiThread {
                current?.ensureNotificationPermission()
            }
        }

        private fun pruneOldStagingFiles(cacheDir: File) {
            val stagingDir = File(cacheDir, "share-staging")
            if (!stagingDir.isDirectory) return
            val cutoff = System.currentTimeMillis() - TimeUnit.HOURS.toMillis(24)
            stagingDir.listFiles()?.forEach { child ->
                if (child.isFile && child.lastModified() < cutoff) {
                    runCatching { child.delete() }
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
                if (ext.length <= 16) {
                    return base.substring(0, 120 - ext.length) + ext
                }
            }
            return base.substring(0, 120)
        }

        private fun isMetadataFilename(name: String): Boolean {
            val lower = name.lowercase(Locale.ROOT)
            return lower.endsWith(".torrent") ||
                lower.endsWith(".nzb") ||
                lower.endsWith(".meta4") ||
                lower.endsWith(".metalink")
        }

        private fun isInsidePrivateAppData(ctx: Context, pfd: ParcelFileDescriptor): Boolean {
            val dataDir = runCatching {
                File(ctx.applicationInfo.dataDir).canonicalFile
            }.getOrNull() ?: return true
            val linkTarget = runCatching {
                Os.readlink("/proc/self/fd/${pfd.fd}")
            }.getOrNull() ?: return true
            if (!linkTarget.startsWith("/")) {
                val st = runCatching { Os.fstat(pfd.fileDescriptor) }.getOrNull() ?: return true
                return !OsConstants.S_ISFIFO(st.st_mode)
            }
            val resolved = runCatching { File(linkTarget).canonicalFile }.getOrNull() ?: return true
            val stagingDir = runCatching {
                File(ctx.cacheDir, "share-staging").canonicalFile
            }.getOrNull()
            if (stagingDir != null && resolved.startsWith(stagingDir)) {
                return false
            }
            return resolved == dataDir || resolved.startsWith(dataDir)
        }

        @JvmStatic
        fun stageContentUri(uriString: String): String? = stageContentUri(uriString, null)

        fun stageContentUri(uriString: String, maxBytesOverride: Long?): String? {
            val ctx = appContext ?: current?.applicationContext ?: return null
            if (uriString.isBlank()) return null
            if (!uriString.startsWith("content://")) return uriString
            var outFile: File? = null
            return try {
                val uri = Uri.parse(uriString)
                val authority = uri.authority.orEmpty()
                if (authority.equals("${ctx.packageName}.fileprovider", ignoreCase = true) ||
                    authority.equals(ctx.packageName, ignoreCase = true)
                ) {
                    throw SecurityException("Refusing to stage app-owned FileProvider URI")
                }
                val displayName = queryDisplayName(ctx, uri)
                    ?: uri.lastPathSegment?.substringAfterLast('/')
                    ?: "shared-file"
                val safeName = sanitizeStageFilename(displayName)
                val maxBytes = maxBytesOverride ?: if (isMetadataFilename(safeName)) {
                    MAX_METADATA_STAGE_BYTES
                } else {
                    MAX_SHARE_STAGE_BYTES
                }
                val outDir = File(ctx.cacheDir, "share-staging").apply { mkdirs() }
                val target = File(outDir, "${UUID.randomUUID()}-$safeName")
                outFile = target
                ctx.contentResolver.openFileDescriptor(uri, "r")?.use { pfd ->
                    if (isInsidePrivateAppData(ctx, pfd)) {
                        throw SecurityException("Refusing to stage private app data file")
                    }
                    val statSize = pfd.statSize
                    if (statSize > 0L && statSize > maxBytes) {
                        throw IOException("File exceeds maximum staging size")
                    }
                    FileInputStream(pfd.fileDescriptor).use { input ->
                        target.outputStream().use { output ->
                            val buf = ByteArray(16 * 1024)
                            var written = 0L
                            while (true) {
                                val read = input.read(buf)
                                if (read < 0) break
                                written += read
                                if (written > maxBytes) {
                                    throw IOException("File exceeds maximum staging size")
                                }
                                output.write(buf, 0, read)
                            }
                        }
                    }
                } ?: return null
                target.absolutePath
            } catch (e: Throwable) {
                outFile?.let { runCatching { it.delete() } }
                Log.w(STAGE_TAG, "stageContentUri failed for $uriString", e)
                null
            }
        }

        private fun queryDisplayName(ctx: Context, uri: Uri): String? {
            ctx.contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { cursor ->
                if (cursor.moveToFirst()) {
                    val idx = cursor.getColumnIndex(OpenableColumns.DISPLAY_NAME)
                    if (idx >= 0) return cursor.getString(idx)
                }
            }
            return null
        }

        @JvmStatic
        fun openFile(path: String, mime: String): String {
            val activity = current ?: return "no_activity"
            if (Looper.myLooper() == Looper.getMainLooper()) {
                return try {
                    tryOpenFile(activity, path, mime)
                } catch (e: Throwable) {
                    Log.w(OPEN_TAG, "openFile threw", e)
                    "error: ${e.message}"
                }
            }
            val resultRef = java.util.concurrent.atomic.AtomicReference("ok")
            val latch = CountDownLatch(1)
            activity.runOnUiThread {
                try {
                    resultRef.set(tryOpenFile(activity, path, mime))
                } catch (e: Throwable) {
                    Log.w(OPEN_TAG, "openFile threw", e)
                    resultRef.set("error: ${e.message}")
                }
                latch.countDown()
            }
            if (!latch.await(5, TimeUnit.SECONDS)) return "timeout"
            return resultRef.get()
        }

        @JvmStatic
        fun revealFolder(path: String): String {
            val activity = current ?: return "no_activity"
            if (Looper.myLooper() == Looper.getMainLooper()) {
                return try {
                    tryRevealFolder(activity, path)
                } catch (e: Throwable) {
                    Log.w(REVEAL_TAG, "revealFolder threw", e)
                    "error: ${e.message}"
                }
            }
            val resultRef = java.util.concurrent.atomic.AtomicReference("ok")
            val latch = CountDownLatch(1)
            activity.runOnUiThread {
                try {
                    resultRef.set(tryRevealFolder(activity, path))
                } catch (e: Throwable) {
                    Log.w(REVEAL_TAG, "revealFolder threw", e)
                    resultRef.set("error: ${e.message}")
                }
                latch.countDown()
            }
            if (!latch.await(5, TimeUnit.SECONDS)) return "timeout"
            return resultRef.get()
        }

        private fun resolveMimeType(path: String, mime: String): String {
            val trimmed = mime.trim()
            if (trimmed.isNotEmpty() && trimmed != "*/*") return trimmed
            val ext = path.substringAfterLast('/', path)
                .substringAfterLast('.', "")
                .lowercase(Locale.ROOT)
            if (ext.isNotEmpty()) {
                MimeTypeMap.getSingleton().getMimeTypeFromExtension(ext)?.let { return it }
            }
            return "*/*"
        }

        private fun tryOpenFile(activity: MainActivity, path: String, mime: String): String {
            if (path.isBlank()) return "empty_path"
            val uri = buildOpenFileUri(activity, path)
            val normalizedMime = resolveMimeType(path, mime)
            val intent = Intent(Intent.ACTION_VIEW).apply {
                setDataAndType(uri, normalizedMime)
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_GRANT_READ_URI_PERMISSION)
            }
            return try {
                activity.startActivity(Intent.createChooser(intent, "Open file with"))
                "ok"
            } catch (e: ActivityNotFoundException) {
                "no_handler"
            }
        }

        private fun buildOpenFileUri(activity: MainActivity, path: String): Uri {
            if (path.startsWith("content://")) return Uri.parse(path)
            val filePath = if (path.startsWith("file://")) Uri.parse(path).path ?: path.removePrefix("file://") else path
            val file = File(filePath).canonicalFile
            val allowedRoots = listOfNotNull(
                activity.getExternalFilesDir(null),
                activity.cacheDir,
                Environment.getExternalStorageDirectory(),
            ).map { it.canonicalFile }
            if (allowedRoots.none { root -> file.startsWith(root) }) {
                throw SecurityException("open_path only allows downloads and app-owned files")
            }
            return FileProvider.getUriForFile(activity, "${activity.packageName}.fileprovider", file)
        }

        private fun tryRevealFolder(activity: MainActivity, path: String): String {
            val docId = buildExternalStorageDocId(path) ?: return "invalid_path"
            val authority = "com.android.externalstorage.documents"
            val docUri = try {
                DocumentsContract.buildDocumentUri(authority, docId)
            } catch (e: Throwable) {
                Log.w(REVEAL_TAG, "buildDocumentUri failed for docId=$docId", e)
                return "uri_error:$docId"
            }
            val treeUri = try {
                DocumentsContract.buildTreeDocumentUri(authority, docId)
            } catch (e: Throwable) {
                Log.w(REVEAL_TAG, "buildTreeDocumentUri failed for docId=$docId", e)
                null
            }
            val treeDocUri = treeUri?.let { tree ->
                try {
                    DocumentsContract.buildDocumentUriUsingTree(tree, docId)
                } catch (e: Throwable) {
                    Log.w(REVEAL_TAG, "buildDocumentUriUsingTree failed for docId=$docId", e)
                    null
                }
            }

            val dirMime = DocumentsContract.Document.MIME_TYPE_DIR
            val newViewIntent: (Uri, String?) -> Intent = { target, mime ->
                Intent(Intent.ACTION_VIEW).apply {
                    if (mime != null) {
                        setDataAndType(target, mime)
                    } else {
                        setData(target)
                    }
                    addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                }
            }
            data class Attempt(
                val label: String,
                val probe: Intent,
                val launchFactory: () -> Intent,
            )
            val attempts = mutableListOf<Attempt>()
            if (treeDocUri != null) {
                attempts += Attempt(
                    label = "tree-doc+dirmime",
                    probe = newViewIntent(treeDocUri, dirMime),
                    launchFactory = { newViewIntent(treeDocUri, dirMime) },
                )
                attempts += Attempt(
                    label = "tree-doc+nomime",
                    probe = newViewIntent(treeDocUri, null),
                    launchFactory = { newViewIntent(treeDocUri, null) },
                )
            }
            attempts += Attempt(
                label = "doc+dirmime",
                probe = newViewIntent(docUri, dirMime),
                launchFactory = { newViewIntent(docUri, dirMime) },
            )
            attempts += Attempt(
                label = "chooser+doc+dirmime",
                probe = newViewIntent(docUri, dirMime),
                launchFactory = {
                    Intent.createChooser(newViewIntent(docUri, dirMime), "Open folder with").apply {
                        addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                    }
                },
            )
            attempts += Attempt(
                label = "doc+nomime",
                probe = newViewIntent(docUri, null),
                launchFactory = { newViewIntent(docUri, null) },
            )

            var anyResolved = false
            val errors = mutableListOf<String>()
            for (attempt in attempts) {
                val resolved = activity.packageManager.queryIntentActivities(attempt.probe, 0)
                if (resolved.isEmpty()) {
                    errors.add("${attempt.label}: no_handler")
                    continue
                }
                anyResolved = true
                try {
                    activity.startActivity(attempt.launchFactory())
                    return "ok"
                } catch (e: Throwable) {
                    Log.w(REVEAL_TAG, "${attempt.label} dispatch failed", e)
                    errors.add("${attempt.label}: ${e.javaClass.simpleName}")
                }
            }
            return if (!anyResolved) "no_handler" else errors.joinToString("; ")
        }

        internal fun buildExternalStorageDocId(
            path: String,
            primaryRootOverride: String? = null,
        ): String? {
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
            val emulatedPrefix = "/storage/emulated/0"
            return when {
                normalized == primaryRoot -> "primary:"
                normalized.startsWith("$primaryRoot/") -> {
                    val rel = normalized.removePrefix("$primaryRoot/").trimEnd('/')
                    if (rel.isEmpty()) "primary:" else "primary:$rel"
                }
                normalized == emulatedPrefix -> "primary:"
                normalized.startsWith("$emulatedPrefix/") -> {
                    val rel = normalized.removePrefix("$emulatedPrefix/").trimEnd('/')
                    if (rel.isEmpty()) "primary:" else "primary:$rel"
                }
                normalized.startsWith("/storage/") -> {
                    val rest = normalized.removePrefix("/storage/").trimEnd('/')
                    if (rest.isEmpty() || rest == "emulated" || rest.startsWith("emulated/")) {
                        null
                    } else {
                        val slash = rest.indexOf('/')
                        if (slash < 0) {
                            "$rest:"
                        } else {
                            val volume = rest.substring(0, slash)
                            val rel = rest.substring(slash + 1).trimEnd('/')
                            if (rel.isEmpty()) "$volume:" else "$volume:$rel"
                        }
                    }
                }
                else -> null
            }
        }
    }
}
