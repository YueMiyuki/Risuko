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
import android.provider.DocumentsContract
import android.provider.Settings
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
import androidx.core.content.IntentCompat
import androidx.core.view.WindowCompat
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.lifecycleScope
import androidx.lifecycle.repeatOnLifecycle
import app.risuko.mobile.bridge.Repository
import app.risuko.mobile.bridge.RisukoNotifications
import app.risuko.mobile.bridge.RisukoViewModel
import app.risuko.mobile.ui.RisukoApp
import app.risuko.mobile.ui.theme.RisukoTheme
import app.risuko.mobile.ui.theme.isDarkTheme
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

class MainActivity : ComponentActivity() {
    private val viewModel: RisukoViewModel by viewModels()
    private var onDirectoryPicked: ((String?) -> Unit)? = null
    private var onFilesPicked: ((List<String>) -> Unit)? = null
    private var pickerMaxBytes = MAX_SHARE_STAGE_BYTES
    private var hasAskedForNotifications = false

    private val notificationPermissionLauncher =
        registerForActivityResult(ActivityResultContracts.RequestPermission()) { isGranted ->
            if (isGranted) RisukoForegroundService.repost(this)
        }

    private val directoryPicker =
        registerForActivityResult(ActivityResultContracts.OpenDocumentTree()) { uri: Uri? ->
            if (uri != null) {
                try {
                    contentResolver.takePersistableUriPermission(
                        uri,
                        Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_WRITE_URI_PERMISSION,
                    )
                } catch (_: SecurityException) {
                }
            }
            onDirectoryPicked?.invoke(uri?.let { treeUriToPath(it) ?: it.toString() })
            onDirectoryPicked = null
        }

    private val filePicker =
        registerForActivityResult(ActivityResultContracts.OpenMultipleDocuments()) { uris: List<Uri> ->
            val callback = onFilesPicked ?: return@registerForActivityResult
            onFilesPicked = null
            stage(uris, pickerMaxBytes, callback)
        }

    override fun onCreate(savedInstanceState: Bundle?) {
        appContext = applicationContext
        enableEdgeToEdge()
        super.onCreate(savedInstanceState)
        setSystemBars(
            isDark = (resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK) ==
                Configuration.UI_MODE_NIGHT_YES,
        )
        val staging = viewModel.stagingDir
        val beingShared = Repository.stagedFiles()
        lifecycleScope.launch(Dispatchers.IO) {
            pruneOldStagingFiles(staging, beingShared)
        }
        // Opening the app again from Recents hands over the old intent, and its task was added back then
        val isFromRecents = intent.flags and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY != 0
        if (savedInstanceState == null && !isFromRecents) {
            handleIntent(intent)
        }
        lifecycleScope.launch {
            repeatOnLifecycle(Lifecycle.State.STARTED) {
                RisukoNotifications.isWanted.first { it }
                askForNotifications()
            }
        }

        setContent {
            val config by viewModel.config.collectAsState()
            val texts by viewModel.texts.collectAsState()
            val dynamicColor by viewModel.dynamicColor.collectAsState()
            val isDark = isDarkTheme(config.theme)
            LaunchedEffect(isDark) {
                setSystemBars(isDark)
            }
            RisukoTheme(themePref = config.theme, dynamicColor = dynamicColor, isRtl = texts.isRtl) {
                RisukoApp(
                    viewModel = viewModel,
                    onPickDirectory = { callback ->
                        onDirectoryPicked = callback
                        directoryPicker.launch(null)
                    },
                    onPickFiles = { mimeTypes, callback ->
                        onFilesPicked = callback
                        val isMetadata = mimeTypes.any { it in METADATA_TYPES }
                        pickerMaxBytes = if (isMetadata) MAX_METADATA_STAGE_BYTES else MAX_SHARE_STAGE_BYTES
                        filePicker.launch(mimeTypes.toTypedArray())
                    },
                    onOpenExternalUrl = ::openUrl,
                    onRequestStorageAccess = ::requestStorageAccess,
                    onFinishApp = ::finish,
                )
            }
        }
    }

    override fun onResume() {
        super.onResume()
        RisukoForegroundService.resetTimeout()
        ScheduleAlarm.apply(this)
        viewModel.resume()
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        handleIntent(intent)
    }

    private fun stage(uris: List<Uri>, maxBytes: Long, onStaged: (List<String>) -> Unit) {
        if (uris.isEmpty()) return
        lifecycleScope.launch {
            val staged = withContext(Dispatchers.IO) {
                uris.mapNotNull { stageUri(applicationContext, it.toString(), maxBytes) }
            }
            val failed = uris.size - staged.size
            if (failed > 0) {
                Repository.texts.first { it.strings.isNotEmpty() }.let { texts ->
                    viewModel.showToast(
                        texts.tArgs(
                            "app.mobile.import-failed",
                            "Couldn't open some of the files ({{count}})",
                            "count" to failed,
                        ),
                    )
                }
            }
            onStaged(staged)
        }
    }

    private fun handOver(uris: List<Uri>) = stage(uris, MAX_METADATA_STAGE_BYTES, viewModel::receiveFiles)

    private fun handleIntent(intent: Intent) {
        when (intent.action) {
            Intent.ACTION_VIEW, ARC_ACTION_VIEW -> {
                val uri = intent.data ?: return
                intent.data = null
                if (uri.scheme == "content" || uri.scheme == "file") {
                    handOver(listOf(uri))
                } else if (uri.toString().isNotBlank()) {
                    viewModel.receiveLink(uri.toString())
                }
            }
            Intent.ACTION_SEND -> {
                val text = intent.getStringExtra(Intent.EXTRA_TEXT)
                if (!text.isNullOrBlank()) {
                    intent.removeExtra(Intent.EXTRA_TEXT)
                    viewModel.receiveLink(text.trim())
                    return
                }
                val stream = IntentCompat.getParcelableExtra(intent, Intent.EXTRA_STREAM, Uri::class.java)
                intent.removeExtra(Intent.EXTRA_STREAM)
                if (stream != null) handOver(listOf(stream))
            }
            Intent.ACTION_SEND_MULTIPLE -> {
                val streams = IntentCompat.getParcelableArrayListExtra(intent, Intent.EXTRA_STREAM, Uri::class.java)
                intent.removeExtra(Intent.EXTRA_STREAM)
                if (streams != null) handOver(streams)
            }
        }
    }

    private fun openUrl(url: String) {
        try {
            startActivity(Intent(Intent.ACTION_VIEW, Uri.parse(url)))
        } catch (_: ActivityNotFoundException) {
            val texts = Repository.texts.value
            viewModel.showToast(texts.t("app.mobile.no-app-handler", "No app available to open this item"))
        }
    }

    private fun hasStorageAccess(): Boolean = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
        Environment.isExternalStorageManager()
    } else {
        ContextCompat.checkSelfPermission(this, Manifest.permission.WRITE_EXTERNAL_STORAGE) ==
            PackageManager.PERMISSION_GRANTED
    }

    private fun requestStorageAccess(): Boolean {
        if (hasStorageAccess()) return true
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            val packageUri = Uri.parse("package:$packageName")
            try {
                startActivity(Intent(Settings.ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION, packageUri))
            } catch (_: ActivityNotFoundException) {
                startActivity(Intent(Settings.ACTION_MANAGE_ALL_FILES_ACCESS_PERMISSION))
            }
        } else {
            ActivityCompat.requestPermissions(this, arrayOf(Manifest.permission.WRITE_EXTERNAL_STORAGE), 4737)
        }
        return false
    }

    private fun setSystemBars(isDark: Boolean) {
        val scrimLight = Color.rgb(253, 248, 255)
        val scrimDark = Color.rgb(22, 22, 29)
        val statusBar = if (isDark) {
            SystemBarStyle.dark(Color.TRANSPARENT)
        } else {
            SystemBarStyle.light(Color.TRANSPARENT, Color.TRANSPARENT)
        }
        val navigationBar = if (isDark) SystemBarStyle.dark(scrimDark) else SystemBarStyle.light(scrimLight, scrimDark)
        enableEdgeToEdge(statusBar, navigationBar)
        WindowCompat.getInsetsController(window, window.decorView).apply {
            isAppearanceLightStatusBars = !isDark
            isAppearanceLightNavigationBars = !isDark
        }
    }

    private fun askForNotifications() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU || hasAskedForNotifications) return
        val permission = Manifest.permission.POST_NOTIFICATIONS
        if (ContextCompat.checkSelfPermission(this, permission) == PackageManager.PERMISSION_GRANTED) return
        hasAskedForNotifications = true
        notificationPermissionLauncher.launch(permission)
    }

    private fun treeUriToPath(uri: Uri): String? {
        val parts = runCatching { DocumentsContract.getTreeDocumentId(uri) }.getOrNull()
            ?.split(":", limit = 2)
            ?.takeIf { it.size == 2 }
            ?: return null
        val volume = parts[0]
        val rest = parts[1].trim('/')
        val base = when {
            volume.equals("primary", ignoreCase = true) ->
                Environment.getExternalStorageDirectory().absolutePath.trimEnd('/')
            volume.isNotEmpty() && !volume.contains('/') && !volume.contains("..") -> "/storage/$volume"
            else -> return null
        }
        return if (rest.isEmpty()) base else "$base/$rest"
    }

    companion object {
        @Volatile
        private var appContext: Context? = null

        private const val ARC_ACTION_VIEW = "org.chromium.arc.intent.action.VIEW"
        private val METADATA_TYPES =
            setOf("application/x-bittorrent", "application/x-nzb", "application/metalink4+xml")

        // Called from Rust for content:// paths
        @JvmStatic
        fun stageContentUri(uriString: String): String? = appContext?.let { stageUri(it, uriString) }
    }
}
