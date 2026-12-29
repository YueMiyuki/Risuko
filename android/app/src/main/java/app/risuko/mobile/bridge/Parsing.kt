package app.risuko.mobile.bridge

import org.json.JSONArray
import org.json.JSONObject

internal fun JSONObject.text(key: String): String = if (isNull(key)) "" else optString(key)

internal fun JSONObject.textOrNull(key: String): String? = text(key).takeIf { it.isNotBlank() }

private fun JSONObject.number(key: String): Long = optLong(key, 0)

private fun JSONObject.count(key: String): Int = optInt(key, 0)

internal fun <T> JSONArray?.objects(parse: (JSONObject) -> T): List<T> {
    if (this == null) return emptyList()
    return List(length()) { optJSONObject(it) }.mapNotNull { it?.let(parse) }
}

private fun JSONObject.strings(key: String): List<String> {
    val array = optJSONArray(key) ?: return emptyList()
    return List(array.length()) { array.optString(it) }
}

private fun JSONObject.longs(key: String): List<Long> {
    val array = optJSONArray(key) ?: return emptyList()
    return List(array.length()) { array.optLong(it) }
}

private inline fun <reified T : Enum<T>> constant(name: String, fallback: T): T =
    enumValues<T>().firstOrNull { it.name.equals(name, ignoreCase = true) } ?: fallback

internal fun parseTask(json: JSONObject) = TaskView(
    gid = json.text("gid"),
    name = json.text("name"),
    state = constant(json.text("state"), TaskState.Waiting),
    protocol = json.text("protocol"),
    canShare = json.optBoolean("shares"),
    total = json.number("total"),
    completed = json.number("completed"),
    uploaded = json.number("uploaded"),
    downloadSpeed = json.number("downloadSpeed"),
    uploadSpeed = json.number("uploadSpeed"),
    seeders = json.count("seeders"),
    connections = json.count("connections"),
    dir = json.text("dir"),
    path = json.text("path"),
    tag = json.textOrNull("tag"),
    startAt = json.number("startAt").takeIf { it > 0 },
    error = json.optJSONObject("error")?.let { TaskError(it.text("code"), it.text("message")) },
    warningKey = json.textOrNull("warning"),
    files = json.count("files"),
    canCheckFiles = json.optBoolean("canCheckFiles"),
    createdAt = json.number("createdAt"),
)

private fun parseCounts(json: JSONObject?) = if (json == null) {
    TaskCounts()
} else {
    TaskCounts(
        all = json.count("all"),
        active = json.count("active"),
        checking = json.count("checking"),
        waiting = json.count("waiting"),
        paused = json.count("paused"),
        scheduled = json.count("scheduled"),
        missed = json.count("missed"),
        completed = json.count("completed"),
        stopped = json.count("stopped"),
    )
}

// A task list carries the same numbers as a stat update, but its `completed` counts bytes
private fun parseStat(json: JSONObject) = StatUpdate(
    counts = parseCounts(json.optJSONObject("counts")),
    retrying = json.count("retrying"),
    downloadSpeed = json.number("downloadSpeed"),
    uploadSpeed = json.number("uploadSpeed"),
    progress = if (json.isNull("progress")) null else json.optDouble("progress"),
)

internal fun parseTaskList(json: JSONObject) = TaskList(
    tasks = json.optJSONArray("tasks").objects(::parseTask),
    tags = json.strings("tags"),
    stat = parseStat(json),
    total = json.number("total"),
    completed = json.number("completed"),
)

internal fun parseDetail(json: JSONObject) = TaskDetail(
    task = parseTask(json.getJSONObject("task")),
    files = json.optJSONArray("files").objects {
        TaskFile(
            index = it.count("index"),
            path = it.text("path"),
            name = it.text("name"),
            length = it.number("length"),
            completed = it.number("completed"),
            isSelected = it.optBoolean("selected"),
            hasFailed = it.optBoolean("failed"),
        )
    },
    mirrors = json.optJSONArray("mirrors").objects {
        Mirror(it.text("label"), it.text("uri"), it.text("state"), it.number("completed"), it.number("speed"), it.count("connections"))
    },
    torrent = json.optJSONObject("torrent")?.let {
        TorrentInfo(
            hash = it.textOrNull("hash"),
            hashV2 = it.textOrNull("hashV2"),
            version = it.textOrNull("version"),
            comment = it.textOrNull("comment"),
            createdAt = it.number("createdAt").takeIf { at -> at > 0 },
            pieceLength = it.number("pieceLength"),
            pieces = it.count("pieces"),
            trackers = it.strings("trackers"),
        )
    },
    peers = json.optJSONArray("peers").objects {
        Peer(
            ip = it.text("ip"),
            port = it.count("port"),
            client = it.text("peerClientName"),
            percent = it.count("percent"),
            isSeeder = it.optBoolean("seeder"),
            downloadSpeed = it.number("downloadSpeed"),
            uploadSpeed = it.number("uploadSpeed"),
        )
    },
    options = json.optJSONObject("options")?.let { options ->
        options.keys().asSequence().associateWith { options.optString(it) }
    }.orEmpty(),
    downloadHistory = json.longs("downloadHistory"),
    uploadHistory = json.longs("uploadHistory"),
    pieces = json.longs("pieces").map { it.toInt() },
)

private fun parseMissed(json: JSONObject) = MissedTask(json.text("gid"), json.text("name"), json.number("startAt"))

internal fun parseMissedTasks(json: JSONArray) = json.objects(::parseMissed)

internal fun parseEvent(json: JSONObject): CoreEvent? {
    val gid = json.text("gid")
    val name = json.text("name").ifBlank { gid }
    return when (json.text("kind")) {
        "task-list-changed" -> CoreEvent.TaskListChanged
        "stat-updated" -> CoreEvent.StatUpdated(parseStat(json))
        "download-complete" -> CoreEvent.DownloadComplete(gid, name, json.optBoolean("seeding"))
        "download-failed" -> CoreEvent.DownloadFailed(
            gid,
            name,
            json.optJSONObject("error")?.text("message").orEmpty(),
            json.optBoolean("willRetry"),
        )
        "files-checked" -> CoreEvent.FilesChecked(gid, name, json.number("missing"), json.optBoolean("paused"))
        "cloudflare-challenge" -> CoreEvent.CloudflareChallenge(
            gid,
            name,
            json.text("host"),
            json.text("url"),
            json.optBoolean("retried"),
        )
        "missed-schedules" -> CoreEvent.MissedSchedules(json.optJSONArray("tasks").objects(::parseMissed))
        "share-updated" -> CoreEvent.ShareUpdated
        "auth-changed" -> CoreEvent.AuthChanged
        "preferences-changed" -> CoreEvent.PreferencesChanged
        "keep-awake" -> CoreEvent.KeepAwake(json.optBoolean("awake"))
        else -> null
    }
}

internal fun parseLinks(json: JSONArray) =
    json.objects { ParsedLink(it.text("uri"), it.text("out"), it.optJSONObject("curl")?.let(::parseCurl)) }
        .filter { it.uri.isNotBlank() }

internal fun parseCurl(json: JSONObject): CurlCommand {
    val headers = json.optJSONObject("headers") ?: JSONObject()
    return CurlCommand(
        uri = json.text("uri"),
        out = json.text("out"),
        userAgent = headers.text("userAgent"),
        referer = headers.text("referer"),
        cookie = headers.text("cookie"),
        authorization = headers.text("authorization"),
        proxy = json.text("proxy"),
    )
}

internal fun parseAddedFiles(json: JSONArray) =
    json.objects { AddedFile(it.text("path"), it.textOrNull("gid"), it.textOrNull("error")) }

internal fun parseTorrentContent(json: JSONObject) = TorrentContent(
    name = json.text("name"),
    files = json.optJSONArray("files").objects { TorrentContentFile(it.count("index"), it.text("path"), it.number("length")) },
)

internal fun parseTextBundle(json: JSONObject): TextBundle {
    val strings = json.optJSONObject("strings") ?: JSONObject()
    return TextBundle(
        locale = json.text("locale").ifBlank { "en-US" },
        isRtl = json.optBoolean("rtl"),
        strings = strings.keys().asSequence().associateWith { strings.optString(it) },
        languages = json.optJSONArray("locales").objects { Language(it.text("tag"), it.text("label")) },
    )
}

internal fun parseConfig(json: JSONObject) = AppConfig(
    theme = json.text("theme").ifBlank { "auto" },
    locale = json.text("locale").ifBlank { "auto" },
    isLegalAccepted = json.optBoolean("legal-accepted"),
    isLimited = json.text("engine-mode") == "LIMIT",
    speedLimit = json.text("speed-limit"),
    dir = json.text("dir"),
    split = json.text("split").ifBlank { "16" },
    notifiesTasks = json.optBoolean("task-notification", true),
    preventsSleep = json.optBoolean("prevent-sleep-while-downloading", true),
    json = json,
)

internal fun parseSettings(json: JSONArray) = json.objects { section ->
    SettingsSection(
        tab = section.text("tab"),
        tabLabel = section.text("tabLabel"),
        title = section.text("title"),
        settings = section.optJSONArray("settings").objects { setting ->
            val options = setting.optJSONArray("options")
            Setting(
                key = setting.text("key"),
                kind = setting.text("kind"),
                label = setting.text("label"),
                hint = setting.text("hint"),
                text = setting.text("text"),
                isShown = setting.optBoolean("shown", true),
                level = setting.optInt("level"),
                options = List(options?.length() ?: 0) { index ->
                    val option = options!!.getJSONArray(index)
                    option.getString(0) to option.getString(1)
                },
                own = setting.textOrNull("own"),
                unit = setting.text("unit"),
                placeholder = setting.text("placeholder"),
                min = if (setting.has("min")) setting.number("min") else null,
                max = if (setting.has("max")) setting.number("max") else null,
                random = setting.optJSONArray("random")?.let { it.getInt(0)..it.getInt(1) },
                canGenerate = setting.optBoolean("can_generate"),
                isFolder = setting.optBoolean("is_folder"),
            )
        },
    )
}

internal fun parseShare(json: JSONObject) = ShareTransfer(
    id = json.text("id"),
    isSend = json.text("direction") != "receive",
    status = constant(json.text("status"), ShareStatus.Error),
    fileCount = json.count("fileCount"),
    firstFile = json.textOrNull("firstFile"),
    deviceCode = json.textOrNull("deviceCode"),
    url = json.textOrNull("url"),
    path = json.text("path"),
    transferred = json.number("transferred"),
    total = json.number("total"),
    speed = json.optDouble("speedBps", 0.0).toLong(),
    error = json.textOrNull("error"),
)

internal fun parseShareSession(json: JSONObject) = ShareSession(
    deviceCode = json.text("deviceCode"),
    files = json.optJSONArray("files").objects { ShareFile(it.text("name"), it.number("size")) },
    json = json,
)

private fun parseThemeSide(json: JSONObject): ThemeSide {
    val colors = json.getJSONObject("colors")
    fun color(key: String) = colors.getLong(key).toInt()
    return ThemeSide(
        selected = json.text("selected"),
        colors = Palette(
            bg = color("bg"),
            surface1 = color("surface1"),
            surface2 = color("surface2"),
            line = color("line"),
            text1 = color("text1"),
            text2 = color("text2"),
            text3 = color("text3"),
            accent = color("accent"),
            onAccent = color("onAccent"),
            danger = color("danger"),
            onDanger = color("onDanger"),
            success = color("success"),
            warning = color("warning"),
            download = color("download"),
            upload = color("upload"),
        ),
        choices = json.optJSONArray("choices").objects {
            SchemeChoice(it.text("id"), it.text("name"), it.count("bg"), it.count("accent"))
        },
    )
}

internal fun parsePalettes(json: JSONObject) =
    Palettes(parseThemeSide(json.getJSONObject("light")), parseThemeSide(json.getJSONObject("dark")))

internal fun parseEngineInfo(json: JSONObject) = EngineInfo(
    version = json.text("version").removePrefix("risuko-engine/"),
    protocols = json.strings("enabledFeatures"),
)

internal fun parseQr(json: JSONObject): QrMatrix {
    val width = json.count("width")
    val modules = json.getJSONArray("modules")
    require(width > 0 && modules.length() == width * width) { "Unreadable QR code" }
    return QrMatrix(width, BooleanArray(modules.length()) { modules.optBoolean(it) })
}

private fun parseProtocolBytes(json: JSONObject) = ProtocolBytes(json.text("protocol"), json.number("receivedBytes"))

internal fun parseTimeline(json: JSONObject) = StatsTimeline(
    buckets = json.optJSONArray("buckets").objects {
        StatsBucket(it.text("label"), it.number("total"), it.optJSONArray("protocols").objects(::parseProtocolBytes))
    },
    speeds = json.optJSONArray("speedSlots").objects { slot ->
        SpeedSlot(
            slot.text("label"),
            slot.number("downloadSpeed"),
            slot.number("uploadSpeed"),
            slot.optJSONArray("protocols").objects {
                ProtocolSpeed(it.text("protocol"), it.number("downloadSpeed"), it.number("uploadSpeed"))
            },
        )
    },
    protocols = json.optJSONArray("protocolTotals").objects(::parseProtocolBytes),
    peakDownloadSpeed = json.number("peakDownloadSpeed"),
    averageDownloadSpeed = json.number("avgDownloadSpeed"),
)

internal fun parseHealth(json: JSONObject) = HealthReport(
    status = json.text("overallStatus"),
    categories = json.optJSONArray("categories").objects { category ->
        HealthCategory(
            category.text("id"),
            category.text("status"),
            category.optJSONArray("checks").objects {
                val fix = it.optJSONObject("fix")
                HealthCheck(it.text("id"), it.text("status"), it.text("message"), fix?.textOrNull("kind"), fix?.textOrNull("target"))
            },
        )
    },
    json = json.toString(2),
)

internal fun parseLogFiles(json: JSONArray) = json.objects { LogFile(it.text("name"), it.number("size")) }

internal fun parseLogEntries(json: JSONObject) = json.optJSONArray("entries").objects {
    LogEntry(it.count("line"), it.text("timestamp"), it.text("level").ifBlank { "info" }, it.text("message"))
}

internal fun parseAccount(json: JSONObject): Account {
    val user = json.optJSONObject("user")
    return Account(json.optBoolean("isLoggedIn"), user?.textOrNull("email") ?: user?.textOrNull("githubUsername"))
}
