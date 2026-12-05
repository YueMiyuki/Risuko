package app.risuko.mobile

import android.Manifest
import android.content.ActivityNotFoundException
import android.content.Intent
import android.content.pm.PackageManager
import android.graphics.Color
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Environment
import android.provider.DocumentsContract
import android.provider.OpenableColumns
import android.provider.Settings
import android.system.Os
import android.util.Log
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
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

class MainActivity : ComponentActivity() {
    private val viewModel: RisukoViewModel by viewModels()
    private var pendingDirectoryRequestId: String? = null
    private var directoryCallback: ((String?) -> Unit)? = null
    private var fileCallback: ((List<String>) -> Unit)? = null
    private var requestedNotificationPermission = false

    private val directoryPicker =
        registerForActivityResult(ActivityResultContracts.OpenDocumentTree()) { uri: Uri? ->
            val requestId = pendingDirectoryRequestId
            pendingDirectoryRequestId = null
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
            if (requestId != null) {
                nativeOnDirectoryPicked(requestId, resolved)
            }
            directoryCallback?.invoke(resolved)
            directoryCallback = null
        }

    private val filePicker =
        registerForActivityResult(ActivityResultContracts.OpenMultipleDocuments()) { uris: List<Uri> ->
            val callback = fileCallback
            fileCallback = null
            if (callback == null) return@registerForActivityResult
            lifecycleScope.launch(Dispatchers.IO) {
                val staged = uris.mapNotNull { stageContentUri(it.toString()) }
                withContext(Dispatchers.Main) {
                    callback.invoke(staged)
                }
            }
        }

    override fun onCreate(savedInstanceState: Bundle?) {
        current = this
        enableEdgeToEdge()
        super.onCreate(savedInstanceState)
        setSystemBarsForTheme(false)
        lifecycleScope.launch(Dispatchers.IO) {
            pruneOldStagingFiles(cacheDir)
        }
        handleIntent(intent)

        setContent {
            val uiState by viewModel.state.collectAsState()
            val dark = when (uiState.themePref.lowercase()) {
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

    private fun handleIntent(intent: Intent?) {
        if (intent == null) return
        when (intent.action) {
            Intent.ACTION_VIEW -> {
                intent.dataString?.takeIf { it.isNotBlank() }?.let {
                    intent.data = null
                    viewModel.handleIncomingUri(it)
                }
            }
            Intent.ACTION_SEND -> {
                val text = intent.getStringExtra(Intent.EXTRA_TEXT)
                if (!text.isNullOrBlank()) {
                    viewModel.handleIncomingUri(text.trim())
                    return
                }
                @Suppress("DEPRECATION")
                val stream = intent.getParcelableExtra<Uri>(Intent.EXTRA_STREAM)
                stream?.let { viewModel.handleIncomingUri(it.toString()) }
            }
            Intent.ACTION_SEND_MULTIPLE -> {
                @Suppress("DEPRECATION")
                val list = intent.getParcelableArrayListExtra<Uri>(Intent.EXTRA_STREAM)
                list?.firstOrNull()?.let { viewModel.handleIncomingUri(it.toString()) }
            }
        }
    }

    private external fun nativeOnDirectoryPicked(requestId: String, uri: String?)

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
        ActivityCompat.requestPermissions(this, arrayOf(Manifest.permission.POST_NOTIFICATIONS), 4738)
    }

    private fun treeUriToPath(uri: Uri): String? {
        return try {
            val docId = DocumentsContract.getTreeDocumentId(uri)
            val parts = docId.split(":", limit = 2)
            if (parts.size == 2 && parts[0].equals("primary", ignoreCase = true)) {
                val base = Environment.getExternalStorageDirectory().absolutePath
                if (parts[1].isEmpty()) base else "$base/${parts[1]}"
            } else {
                null
            }
        } catch (_: Exception) {
            null
        }
    }

    companion object {
        private var current: MainActivity? = null
        private const val STAGE_TAG = "RisukoStage"
        private const val REVEAL_TAG = "RisukoReveal"
        private const val OPEN_TAG = "RisukoOpen"

        @JvmStatic
        fun pickDirectory(requestId: String): Boolean {
            val activity = current ?: return false
            activity.runOnUiThread {
                try {
                    activity.pendingDirectoryRequestId = requestId
                    activity.directoryPicker.launch(null)
                } catch (_: Exception) {
                    activity.pendingDirectoryRequestId = null
                    activity.nativeOnDirectoryPicked(requestId, null)
                }
            }
            return true
        }

        @JvmStatic
        fun requestAllFilesAccess(): Boolean {
            val activity = current ?: return false
            if (activity.hasExternalStorageAccess()) return true
            activity.runOnUiThread { activity.requestExternalStorageAccess() }
            return false
        }

        @JvmStatic
        fun setSystemBars(darkMode: Boolean) {
            current?.runOnUiThread { current?.setSystemBarsForTheme(darkMode) }
        }

        @JvmStatic
        fun requestNotificationPermissionIfActive() {
            current?.runOnUiThread {
                current?.ensureNotificationPermission()
            }
        }

        @JvmStatic
        fun showDownloadNotification(progress: Int, activeCount: Int, detail: String) {
            current?.runOnUiThread {
                val activity = current ?: return@runOnUiThread
                activity.ensureNotificationPermission()
                RisukoForegroundService.show(activity, progress, activeCount, detail)
            }
        }

        @JvmStatic
        fun hideDownloadNotification() {
            current?.runOnUiThread {
                val activity = current ?: return@runOnUiThread
                RisukoForegroundService.hide(activity)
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

        private fun isInsidePrivateAppData(activity: MainActivity, fd: Int): Boolean {
            val resolved = runCatching {
                File(Os.readlink("/proc/self/fd/$fd")).canonicalFile
            }.getOrNull() ?: return false
            val dataDir = runCatching {
                File(activity.applicationInfo.dataDir).canonicalFile
            }.getOrNull() ?: return false
            val stagingDir = runCatching {
                File(activity.cacheDir, "share-staging").canonicalFile
            }.getOrNull()
            if (stagingDir != null && resolved.startsWith(stagingDir)) {
                return false
            }
            return resolved == dataDir || resolved.startsWith(dataDir)
        }

        @JvmStatic
        fun stageContentUri(uriString: String): String? {
            val activity = current ?: return null
            if (uriString.isBlank()) return null
            if (!uriString.startsWith("content://")) return uriString
            return try {
                val uri = Uri.parse(uriString)
                val displayName = queryDisplayName(activity, uri)
                    ?: uri.lastPathSegment?.substringAfterLast('/')
                    ?: "shared-file"
                val safeName = displayName.replace(Regex("[\\\\/:*?\"<>|]"), "_")
                val outDir = File(activity.cacheDir, "share-staging").apply { mkdirs() }
                val outFile = File(outDir, "${System.currentTimeMillis()}-$safeName")
                activity.contentResolver.openFileDescriptor(uri, "r")?.use { pfd ->
                    if (isInsidePrivateAppData(activity, pfd.fd)) {
                        throw SecurityException("Refusing to stage private app data file")
                    }
                    FileInputStream(pfd.fileDescriptor).use { input ->
                        outFile.outputStream().use { output -> input.copyTo(output) }
                    }
                } ?: return null
                outFile.absolutePath
            } catch (e: Throwable) {
                Log.w(STAGE_TAG, "stageContentUri failed for $uriString", e)
                null
            }
        }

        private fun queryDisplayName(activity: MainActivity, uri: Uri): String? {
            activity.contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { cursor ->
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

        private fun tryOpenFile(activity: MainActivity, path: String, mime: String): String {
            if (path.isBlank()) return "empty_path"
            val uri = buildOpenFileUri(activity, path)
            val normalizedMime = mime.ifBlank { "*/*" }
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
                activity.externalCacheDir,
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
            val docUri = DocumentsContract.buildDocumentUri(authority, docId)
            val intent = Intent(Intent.ACTION_VIEW).apply {
                setDataAndType(docUri, DocumentsContract.Document.MIME_TYPE_DIR)
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            }
            return try {
                activity.startActivity(Intent.createChooser(intent, "Open folder with"))
                "ok"
            } catch (_: Exception) {
                "no_handler"
            }
        }

        private fun buildExternalStorageDocId(path: String): String? {
            val primaryPrefix = "/storage/emulated/0/"
            return when {
                path == "/storage/emulated/0" || path == "/storage/emulated/0/" -> "primary:"
                path.startsWith(primaryPrefix) -> {
                    val rel = path.removePrefix(primaryPrefix).trimEnd('/')
                    if (rel.isEmpty()) "primary:" else "primary:$rel"
                }
                else -> null
            }
        }
    }
}
