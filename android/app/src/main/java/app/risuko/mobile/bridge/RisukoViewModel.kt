package app.risuko.mobile.bridge

import android.app.Application
import android.content.Context
import android.net.Uri
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import app.risuko.mobile.isMetadataFilename
import app.risuko.mobile.stagingDir
import java.io.File
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch

// What another app or a link handed over and the window has yet to show
data class Incoming(
    val link: String? = null,
    val files: List<String> = emptyList(),
    val shareLink: String? = null,
)

// A web address that ends like a torrent is still a link to download from
internal fun isLocalFile(link: String): Boolean =
    link.startsWith("content://") || (link.startsWith("/") && isMetadataFilename(link))

class RisukoViewModel(application: Application) : AndroidViewModel(application) {
    private val uiPrefs = application.getSharedPreferences("risuko_ui_prefs", Context.MODE_PRIVATE)

    private val isInitialized_ = MutableStateFlow(false)
    val isInitialized = isInitialized_.asStateFlow()

    private val dynamicColor_ = MutableStateFlow(uiPrefs.getBoolean("dynamic_color", true))
    val dynamicColor = dynamicColor_.asStateFlow()

    private val incoming_ = MutableStateFlow(Incoming())
    val incoming = incoming_.asStateFlow()

    val config = Repository.config
    val texts = Repository.texts
    val message = Repository.message
    val missed = Repository.missed
    val challenge = Repository.challenge

    val tasks = TasksState(viewModelScope)
    val add = AddState(viewModelScope)
    val settings = SettingsState(viewModelScope)
    val share = ShareState(viewModelScope)
    val stats = StatsState()
    val health = HealthState(viewModelScope)
    val account = AccountState(viewModelScope)

    val stagingDir: File = stagingDir(application)

    init {
        viewModelScope.launch {
            Repository.boot(getApplication(), isOpened = true).orSay() ?: return@launch
            Repository.readAccount()
            Repository.readShares()
            Repository.sync()
            Api.missedSchedules().onSuccess { if (it.isNotEmpty()) Repository.missed.value = it }
            isInitialized_.value = true
        }
    }

    fun resume() {
        if (!isInitialized_.value) return
        viewModelScope.launch { Repository.sync() }
    }

    fun showToast(text: String) = Repository.say(text)

    fun setDynamicColor(isEnabled: Boolean) {
        uiPrefs.edit().putBoolean("dynamic_color", isEnabled).apply()
        dynamicColor_.value = isEnabled
    }

    fun acceptLegal() {
        settings.save("legal-accepted", true)
        RisukoNotifications.isWanted.value = true
    }

    fun declineLegal(onStopped: () -> Unit) {
        viewModelScope.launch {
            Api.stopEngine()
            Repository.forgetEngine()
            onStopped()
        }
    }

    private fun whenInitialized(action: () -> Unit) {
        viewModelScope.launch {
            isInitialized_.first { it }
            action()
        }
    }

    fun receiveFiles(paths: List<String>) {
        if (paths.isEmpty()) return
        whenInitialized { incoming_.update { it.copy(files = (it.files + paths).distinct()) } }
    }

    fun receiveLink(link: String) = whenInitialized {
        val lower = link.lowercase()
        when {
            lower.startsWith("risuko://auth") ->
                Uri.parse(link).getQueryParameter("code")?.takeIf { it.isNotBlank() }?.let(account::completeLogin)
            lower.startsWith("risuko://share/") -> incoming_.update { it.copy(shareLink = link) }
            isLocalFile(lower) ->
                incoming_.update { it.copy(files = (it.files + link).distinct()) }
            else -> incoming_.update { it.copy(link = link) }
        }
    }

    // The engine keeps a finished download as it is, so another copy is a new task
    fun downloadAgain(gid: String) {
        viewModelScope.launch {
            Api.taskLink(gid).onSuccess { link ->
                if (link == null) tasks.restart(gid) else receiveLink(link)
            }.orSay()
        }
    }

    fun consumeIncoming() {
        incoming_.value = Incoming()
    }
}
