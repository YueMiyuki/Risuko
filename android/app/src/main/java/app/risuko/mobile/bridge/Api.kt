package app.risuko.mobile.bridge

import java.util.Locale
import org.json.JSONArray
import org.json.JSONObject

object Api {
    private fun json(vararg pairs: Pair<String, Any?>) = JSONObject().apply {
        for ((key, value) in pairs) put(key, value)
    }

    private suspend fun <T> obj(method: String, params: JSONObject? = null, parse: (JSONObject) -> T) =
        RisukoBridge.call(method, params) { parse(it as JSONObject) }

    private suspend fun <T> array(method: String, params: JSONObject? = null, parse: (JSONArray) -> T) =
        RisukoBridge.call(method, params) { parse(it as JSONArray) }

    private suspend fun text(method: String, params: JSONObject? = null) =
        RisukoBridge.call(method, params) { it.toString() }

    private suspend fun run(method: String, params: JSONObject? = null) = RisukoBridge.call(method, params) { }

    private fun gid(gid: String) = json("gid" to gid)

    private fun gids(gids: Collection<String>) = json("gids" to JSONArray(gids))

    suspend fun config() = obj("get_config", parse = ::parseConfig)

    suspend fun savePreference(patch: JSONObject) = run("save_preference", json("patch" to patch))

    suspend fun texts(systemLocale: String = Locale.getDefault().toLanguageTag()) =
        obj("get_i18n_bundle", json("systemLocale" to systemLocale), ::parseTextBundle)

    suspend fun engineInfo() = obj("engine_version", parse = ::parseEngineInfo)

    suspend fun settings() = array("settings", parse = ::parseSettings)

    suspend fun searchSettings(query: String) = array("search_settings", json("query" to query)) { keys ->
        List(keys.length()) { keys.getString(it) }
    }

    suspend fun changeSetting(key: String, text: String) = run("change_setting", json("key" to key, "text" to text))

    suspend fun qrCode(content: String) = obj("generate_qr", json("content" to content), ::parseQr)

    suspend fun toggleEngineMode() = text("toggle_engine_mode")

    suspend fun palettes() = obj("palettes", parse = ::parsePalettes)

    // Null forgets the saved one. Answers whether it went to a file for lack of a keychain
    suspend fun soulseekPassword(password: String?) =
        RisukoBridge.call("soulseek_password", json("password" to password)) { it == true }

    suspend fun soulseekRescan() = text("soulseek_rescan")

    suspend fun syncTrackers() = text("sync_trackers", json())

    suspend fun listTasks(query: TaskQuery) = obj(
        "list_tasks",
        json(
            "view" to query.view.name.lowercase(),
            "text" to query.text,
            "tag" to query.tag,
            "sort" to query.sort.name.lowercase(),
            "descending" to query.isDescending,
        ),
        ::parseTaskList,
    )

    suspend fun taskDetail(gid: String) = obj("task_detail", gid(gid), ::parseDetail)

    suspend fun taskLink(gid: String) = RisukoBridge.call("task_link", gid(gid)) { it as? String }

    suspend fun missedSchedules() = array("missed_schedules", parse = ::parseMissedTasks)

    suspend fun scheduledStarts() = array("scheduled_starts") { starts -> List(starts.length()) { starts.getLong(it) } }

    private fun options(options: AddOptions) = JSONObject().apply {
        fun add(key: String, value: String) {
            if (value.isNotBlank()) put(key, value.trim())
        }
        add("dir", options.dir)
        add("out", options.out)
        add("split", options.split)
        add("user-agent", options.userAgent)
        add("referer", options.referer)
        add("all-proxy", options.proxy)
        add("select-file", options.selectFile)
        val headers = listOf("Cookie" to options.cookie, "Authorization" to options.authorization)
            .filter { it.second.isNotBlank() }
            .map { (name, value) -> "$name: ${value.trim()}" }
        if (headers.isNotEmpty()) put("header", JSONArray(headers))
    }

    suspend fun addLinks(links: List<String>, names: List<String>, options: AddOptions) = run(
        "add_links",
        json("links" to JSONArray(links), "names" to JSONArray(names), "options" to options(options)),
    )

    suspend fun addMirrors(links: List<String>, options: AddOptions) =
        run("add_mirrors", json("links" to JSONArray(links), "options" to options(options)))

    suspend fun addFiles(paths: List<String>, options: AddOptions) =
        array("add_files", json("paths" to JSONArray(paths), "options" to options(options)), ::parseAddedFiles)

    suspend fun resolveMagnet(link: String) = obj("resolve_magnet", json("link" to link), ::parseTorrentContent)

    suspend fun parseLinks(raw: String) = array("parse_links", json("raw" to raw), ::parseLinks)

    // Fails when the text is no cURL command
    suspend fun parseCurlCommand(raw: String) = obj("parse_curl", json("raw" to raw), ::parseCurl)

    suspend fun renameOuts(count: Int, pattern: String) =
        array("build_rename_outs", json("count" to count, "pattern" to pattern)) { names ->
            List(names.length()) { if (names.isNull(it)) "" else names.getString(it) }
        }

    suspend fun pauseTasks(gids: Collection<String>) = run("pause_tasks", gids(gids))

    suspend fun resumeTasks(gids: Collection<String>) = run("resume_tasks", gids(gids))

    suspend fun pauseAll() = run("pause_all")

    suspend fun resumeAll() = run("resume_all")

    // Answers why files are left over, when some are
    suspend fun removeTasks(gids: Collection<String>, deleteFiles: Boolean) =
        RisukoBridge.call("remove_tasks", gids(gids).put("deleteFiles", deleteFiles)) { it as? String }

    suspend fun stopSeeding(gid: String) = run("stop_seeding", gid(gid))

    suspend fun restartTask(gid: String) = run("restart_task", gid(gid))

    suspend fun checkTaskFiles(gid: String) = run("check_task_files", gid(gid))

    suspend fun scheduleTask(gid: String, startAt: Long) = run("schedule_task", gid(gid).put("startAt", startAt))

    suspend fun startTaskNow(gid: String) = run("start_task_now", gid(gid))

    suspend fun updateTask(gid: String, out: String? = null, dir: String? = null, trackers: List<String>? = null) = run(
        "update_task",
        gid(gid).put("patch", json("out" to out, "dir" to dir, "trackers" to trackers?.let(::JSONArray))),
    )

    suspend fun changeTaskOptions(gid: String, options: Map<String, String>) =
        run("change_task_options", gid(gid).put("options", JSONObject(options)))

    suspend fun retryWithCookies(gid: String, cookie: String, userAgent: String, keepFor: String?): Result<Unit> {
        val agent = userAgent.trim().ifEmpty { null }
        val payload = json("cookie" to cookie.trim(), "userAgent" to agent, "keepFor" to keepFor)
        return run("retry_with_cookies", gid(gid).put("payload", payload))
    }

    suspend fun skipCloudflareHost(host: String) = run("skip_cloudflare_host", json("host" to host))

    suspend fun statsTimeline(preset: String) = obj("get_stats_timeline", json("preset" to preset), ::parseTimeline)

    suspend fun healthChecks(slowProbes: Boolean, isKeptAwake: Boolean) = obj(
        "run_health_checks",
        json("slowProbes" to slowProbes, "sleepInhibitActive" to isKeptAwake),
        ::parseHealth,
    )

    suspend fun logFiles() = array("list_log_files", parse = ::parseLogFiles)

    suspend fun readLog(name: String, level: String?, search: String) = obj(
        "read_log_file",
        json(
            "name" to name,
            "levels" to level?.let { JSONArray(listOf(it)) },
            "search" to search.ifBlank { null },
        ),
        ::parseLogEntries,
    )

    suspend fun account() = obj("auth_snapshot", parse = ::parseAccount)

    // True when the mail holds only a link, and no code to type
    suspend fun requestOtp(email: String) =
        RisukoBridge.call("request_otp", json("email" to email.trim())) { it == true }

    suspend fun verifyOtp(email: String, code: String) =
        run("verify_otp", json("email" to email.trim(), "code" to code.trim()))

    suspend fun githubOauthUrl() = text("github_oauth_url")

    // "signed-in", "failed" or "ignored"
    suspend fun completeGithubLogin(code: String) = text("complete_github_login", json("code" to code))

    suspend fun logout() = run("logout")

    suspend fun syncNow() = run("sync_now", json())

    suspend fun shareList() = array("share_list") { it.objects(::parseShare) }

    suspend fun shareStartSend(paths: List<String>) =
        obj("share_start_send", json("paths" to JSONArray(paths)), ::parseShare)

    suspend fun shareLookupCode(input: String) = obj("share_lookup_code", json("input" to input), ::parseShareSession)

    suspend fun shareResolveId(shareId: String) =
        obj("share_resolve_id", json("shareId" to shareId), ::parseShareSession)

    suspend fun shareStartReceive(session: ShareSession, destDir: String) =
        run("share_start_receive", json("session" to session.json, "destDir" to destDir))

    suspend fun shareCancel(id: String) = run("share_cancel", json("id" to id))

    suspend fun shareRemove(id: String) = run("share_remove", json("id" to id))

    suspend fun testUsenetServer(host: String, port: Int, isTls: Boolean, username: String, password: String) = run(
        "usenet_test_profile",
        json(
            "profile" to json(
                "id" to "mobile-test-profile",
                "name" to host,
                "host" to host,
                "port" to port,
                "securityMode" to if (isTls) "implicit-tls" else "plain",
                "enabled" to true,
                "priority" to 0,
                "maxConnections" to 4,
                "allowPlain" to !isTls,
            ),
            "username" to username,
            "password" to password,
        ),
    )

    suspend fun resetSession() = run("reset_session")

    suspend fun restartEngine() = run("restart_engine")

    suspend fun stopEngine() = run("stop_engine")
}
