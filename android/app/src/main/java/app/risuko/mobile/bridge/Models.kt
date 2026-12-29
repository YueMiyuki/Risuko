package app.risuko.mobile.bridge

import org.json.JSONObject

enum class TaskState {
    Active, Seeding, Checking, Waiting, Paused, Scheduled, Complete, Error, Removed;

    val isRunning get() = this == Active || this == Seeding || this == Checking
    val isStopped get() = this == Complete || this == Error || this == Removed
}

enum class TaskFilter { All, Active, Waiting, Scheduled, Completed, Stopped }

enum class TaskSort { Default, Name, Size, Time }

data class TaskQuery(
    val view: TaskFilter = TaskFilter.All,
    val text: String = "",
    val tag: String = "",
    val sort: TaskSort = TaskSort.Default,
    val isDescending: Boolean = false,
)

data class TaskError(val code: String, val message: String)

data class TaskView(
    val gid: String,
    val name: String,
    val state: TaskState,
    val protocol: String,
    val canShare: Boolean = false,
    val total: Long = 0,
    val completed: Long = 0,
    val uploaded: Long = 0,
    val downloadSpeed: Long = 0,
    val uploadSpeed: Long = 0,
    val seeders: Int = 0,
    val connections: Int = 0,
    val dir: String = "",
    val path: String = "",
    val tag: String? = null,
    val startAt: Long? = null,
    val error: TaskError? = null,
    val warningKey: String? = null,
    val files: Int = 0,
    val canCheckFiles: Boolean = false,
    val createdAt: Long = 0,
) {
    val progress: Float
        get() = when {
            total > 0 -> (completed.toDouble() / total).toFloat().coerceIn(0f, 1f)
            state == TaskState.Complete -> 1f
            else -> 0f
        }
}

data class TaskCounts(
    val all: Int = 0,
    val active: Int = 0,
    val checking: Int = 0,
    val waiting: Int = 0,
    val paused: Int = 0,
    val scheduled: Int = 0,
    val missed: Int = 0,
    val completed: Int = 0,
    val stopped: Int = 0,
)

data class StatUpdate(
    val counts: TaskCounts = TaskCounts(),
    val retrying: Int = 0,
    val downloadSpeed: Long = 0,
    val uploadSpeed: Long = 0,
    val progress: Double? = null,
)

data class TaskList(
    val view: TaskFilter = TaskFilter.All,
    val tasks: List<TaskView> = emptyList(),
    val tags: List<String> = emptyList(),
    val stat: StatUpdate = StatUpdate(),
    val total: Long = 0,
    val completed: Long = 0,
)

data class TaskFile(
    val index: Int,
    val path: String,
    val name: String,
    val length: Long,
    val completed: Long,
    val isSelected: Boolean,
    val hasFailed: Boolean,
)

data class Mirror(
    val label: String,
    val uri: String,
    val state: String,
    val completed: Long,
    val speed: Long,
    val connections: Int,
)

data class TorrentInfo(
    val hash: String?,
    val hashV2: String?,
    val version: String?,
    val comment: String?,
    val createdAt: Long?,
    val pieceLength: Long,
    val pieces: Int,
    val trackers: List<String>,
)

data class Peer(
    val ip: String,
    val port: Int,
    val client: String,
    val percent: Int,
    val isSeeder: Boolean,
    val downloadSpeed: Long,
    val uploadSpeed: Long,
)

data class TaskDetail(
    val task: TaskView,
    val files: List<TaskFile> = emptyList(),
    val mirrors: List<Mirror> = emptyList(),
    val torrent: TorrentInfo? = null,
    val peers: List<Peer> = emptyList(),
    val options: Map<String, String> = emptyMap(),
    val downloadHistory: List<Long> = emptyList(),
    val uploadHistory: List<Long> = emptyList(),
    // Percent done of each cell
    val pieces: List<Int> = emptyList(),
)

data class MissedTask(val gid: String, val name: String, val startAt: Long)

sealed interface CoreEvent {
    data object TaskListChanged : CoreEvent
    data class StatUpdated(val stat: StatUpdate) : CoreEvent
    data class DownloadComplete(val gid: String, val name: String, val isSeeding: Boolean) : CoreEvent
    data class DownloadFailed(val gid: String, val name: String, val message: String, val willRetry: Boolean) : CoreEvent
    data class FilesChecked(val gid: String, val name: String, val missing: Long, val isPaused: Boolean) : CoreEvent
    data class CloudflareChallenge(
        val gid: String,
        val name: String,
        val host: String,
        val url: String,
        val wasRetried: Boolean,
    ) : CoreEvent
    data class MissedSchedules(val tasks: List<MissedTask>) : CoreEvent
    data object ShareUpdated : CoreEvent
    data object AuthChanged : CoreEvent
    data object PreferencesChanged : CoreEvent
    data class KeepAwake(val isAwake: Boolean) : CoreEvent
}

data class AddOptions(
    val dir: String = "",
    val out: String = "",
    val split: String = "",
    val userAgent: String = "",
    val referer: String = "",
    val cookie: String = "",
    val authorization: String = "",
    val proxy: String = "",
    // Indexes of a magnet's files to fetch, empty for all
    val selectFile: String = "",
)

data class ParsedLink(val uri: String, val out: String, val curl: CurlCommand? = null)

data class CurlCommand(
    val uri: String,
    val out: String,
    val userAgent: String,
    val referer: String,
    val cookie: String,
    val authorization: String = "",
    val proxy: String = "",
)

data class AddedFile(val path: String, val gid: String?, val error: String?)

data class TorrentContentFile(val index: Int, val path: String, val length: Long)

data class TorrentContent(val name: String, val files: List<TorrentContentFile>)

data class Language(val tag: String, val label: String)

data class TextBundle(
    val locale: String,
    val isRtl: Boolean,
    val strings: Map<String, String>,
    val languages: List<Language>,
)

data class AppConfig(
    val theme: String = "auto",
    val locale: String = "auto",
    val isLegalAccepted: Boolean = false,
    val isLimited: Boolean = false,
    // Blank as long as no limit has a number
    val speedLimit: String = "",
    val dir: String = "",
    val split: String = "16",
    val notifiesTasks: Boolean = true,
    val preventsSleep: Boolean = true,
    val json: JSONObject = JSONObject(),
)

data class Setting(
    val key: String,
    val kind: String,
    val label: String,
    val hint: String,
    val text: String,
    val isShown: Boolean,
    val options: List<Pair<String, String>>,
    val own: String?,
    val unit: String,
    val placeholder: String,
    val min: Long?,
    val max: Long?,
    val random: IntRange? = null,
    val canGenerate: Boolean = false,
    val isFolder: Boolean = false,
    val level: Int = 0,
)

data class SettingsSection(val tab: String, val tabLabel: String, val title: String, val settings: List<Setting>)

enum class ShareStatus {
    Preparing, Waiting, Connecting, Transferring, Completed, Terminated, Error, Cancelled;

    val isLive get() = this == Preparing || this == Waiting || this == Connecting || this == Transferring
}

data class ShareTransfer(
    val id: String,
    val isSend: Boolean,
    val status: ShareStatus,
    val fileCount: Int = 0,
    val firstFile: String? = null,
    val deviceCode: String? = null,
    val url: String? = null,
    val path: String = "",
    val transferred: Long = 0,
    val total: Long = 0,
    val speed: Long = 0,
    val error: String? = null,
)

data class ShareFile(val name: String, val size: Long)

// The core takes the session back as it gave it
data class ShareSession(val deviceCode: String, val files: List<ShareFile>, val json: JSONObject)

class EngineInfo(val version: String, val protocols: List<String>)

class QrMatrix(val width: Int, val modules: BooleanArray)

data class Palette(
    val bg: Int,
    val surface1: Int,
    val surface2: Int,
    // The only one with its own alpha, as 0xRRGGBBAA
    val line: Int,
    val text1: Int,
    val text2: Int,
    val text3: Int,
    val accent: Int,
    val onAccent: Int,
    val danger: Int,
    val onDanger: Int,
    val success: Int,
    val warning: Int,
    val download: Int,
    val upload: Int,
)

// The name is a text key, or itself where a scheme has a proper name
data class SchemeChoice(val id: String, val name: String, val bg: Int, val accent: Int)

data class ThemeSide(val selected: String, val colors: Palette, val choices: List<SchemeChoice>)

data class Palettes(val light: ThemeSide, val dark: ThemeSide)

data class ProtocolBytes(val protocol: String, val receivedBytes: Long)

data class StatsBucket(val label: String, val total: Long, val protocols: List<ProtocolBytes>)

data class ProtocolSpeed(val protocol: String, val download: Long, val upload: Long)

data class SpeedSlot(val label: String, val download: Long, val upload: Long, val protocols: List<ProtocolSpeed>)

data class StatsTimeline(
    val buckets: List<StatsBucket>,
    val speeds: List<SpeedSlot>,
    val protocols: List<ProtocolBytes>,
    val peakDownloadSpeed: Long,
    val averageDownloadSpeed: Long,
)

data class HealthCheck(val id: String, val status: String, val message: String, val fix: String?, val fixTarget: String?)

data class HealthCategory(val id: String, val status: String, val checks: List<HealthCheck>)

data class HealthReport(
    val status: String,
    val categories: List<HealthCategory>,
    val json: String,
)

data class LogFile(val name: String, val size: Long)

data class LogEntry(val line: Int, val timestamp: String, val level: String, val message: String)

data class Account(val isLoggedIn: Boolean = false, val label: String? = null)
