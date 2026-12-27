package app.risuko.mobile.ui.dialogs

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import app.risuko.mobile.bridge.AccountState
import app.risuko.mobile.bridge.Texts
import app.risuko.mobile.ui.theme.BusyButton
import app.risuko.mobile.ui.theme.Field
import app.risuko.mobile.ui.theme.Gap
import app.risuko.mobile.ui.theme.PageSlot
import app.risuko.mobile.ui.theme.Problem
import app.risuko.mobile.ui.theme.Sheet
import app.risuko.mobile.ui.theme.rememberTick
import kotlinx.coroutines.launch

// Where an e-mail sign-in stands
private enum class Step { Address, Code, LinkOnly }

private enum class Busy { No, Sending, Verifying, Github, Leaving }

@Composable
fun LoginDialog(
    texts: Texts,
    onOpenExternalUrl: (String) -> Unit,
    account: AccountState,
    onDismiss: () -> Unit,
) {
    val scope = rememberCoroutineScope()
    val tick = rememberTick()
    val signedIn by account.account.collectAsState()
    val openedLoggedOut = remember { !signedIn.isLoggedIn }
    var email by rememberSaveable { mutableStateOf("") }
    var code by rememberSaveable { mutableStateOf("") }
    var step by rememberSaveable { mutableStateOf(Step.Address) }
    var busy by remember { mutableStateOf(Busy.No) }
    var problem by remember { mutableStateOf<String?>(null) }

    // A sign-in link opened elsewhere closes the sheet too
    LaunchedEffect(signedIn.isLoggedIn) {
        if (openedLoggedOut && signedIn.isLoggedIn) onDismiss()
    }

    fun <T> ask(doing: Busy, fallback: String, request: suspend () -> Result<T>, done: (T) -> Unit) {
        busy = doing
        problem = null
        scope.launch {
            request().onSuccess(done).onFailure { problem = it.message ?: texts.t(fallback) }
            busy = Busy.No
        }
    }

    fun send() {
        if (email.isBlank() || busy != Busy.No) return
        ask(Busy.Sending, "sync.login-otp-fail", { account.requestOtp(email) }) { isLinkOnly ->
            step = if (isLinkOnly) Step.LinkOnly else Step.Code
        }
    }

    fun verify() {
        if (code.isBlank() || busy != Busy.No) return
        ask(Busy.Verifying, "sync.login-verify-fail", { account.verifyOtp(email, code) }) {
            tick()
            onDismiss()
        }
    }

    Sheet(texts.t(if (signedIn.isLoggedIn) "sync.cloud-sync" else "sync.login-title"), onDismiss) {
        PageSlot(step, Step::ordinal) { shown ->
            Column(verticalArrangement = Arrangement.spacedBy(Gap.Group)) {
                if (signedIn.isLoggedIn) {
                    Text("${texts.t("sync.login-logged-in-as")} ${texts.isolate(signedIn.label.orEmpty())}")
                    Problem(problem)
                    BusyButton(
                        texts.t("sync.logout"),
                        onClick = { ask(Busy.Leaving, "sync.logout", account::logout) { onDismiss() } },
                        modifier = Modifier.fillMaxWidth(),
                        isBusy = busy == Busy.Leaving,
                        isTonal = true,
                    )
                } else if (shown == Step.Address) {
                    Field(
                        email,
                        { email = it },
                        texts.t("sync.login-email"),
                        keyboard = KeyboardOptions(keyboardType = KeyboardType.Email, imeAction = ImeAction.Send),
                        actions = KeyboardActions(onSend = { send() }),
                    )
                    Problem(problem)
                    BusyButton(
                        texts.t("sync.login-send-code"),
                        onClick = ::send,
                        modifier = Modifier.fillMaxWidth(),
                        isBusy = busy == Busy.Sending,
                        enabled = email.isNotBlank(),
                    )
                    BusyButton(
                        texts.t("sync.login-github"),
                        onClick = {
                            ask(Busy.Github, "sync.login-github-fail", account::githubUrl) { onOpenExternalUrl(it) }
                        },
                        modifier = Modifier.fillMaxWidth(),
                        isBusy = busy == Busy.Github,
                        isTonal = true,
                    )
                } else {
                    Text(
                        texts.t(if (shown == Step.LinkOnly) "sync.login-link-only" else "sync.login-code-sent"),
                        style = MaterialTheme.typography.bodyMedium,
                    )
                    if (shown == Step.Code) {
                        Field(
                            code,
                            { code = it },
                            texts.t("sync.login-verify-code"),
                            keyboard = KeyboardOptions(keyboardType = KeyboardType.Number, imeAction = ImeAction.Done),
                            actions = KeyboardActions(onDone = { verify() }),
                        )
                        Problem(problem)
                        BusyButton(
                            texts.t("sync.login-verify"),
                            onClick = ::verify,
                            modifier = Modifier.fillMaxWidth(),
                            isBusy = busy == Busy.Verifying,
                            enabled = code.isNotBlank(),
                        )
                    }
                    TextButton(
                        onClick = {
                            step = Step.Address
                            code = ""
                            problem = null
                        },
                    ) { Text(texts.t("sync.login-back")) }
                }
            }
        }
    }
}
