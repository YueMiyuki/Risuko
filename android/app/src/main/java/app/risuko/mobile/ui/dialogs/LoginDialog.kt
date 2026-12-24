package app.risuko.mobile.ui.dialogs

import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import app.risuko.mobile.bridge.RisukoBridge
import app.risuko.mobile.bridge.RisukoUiState
import app.risuko.mobile.bridge.optNullableString
import app.risuko.mobile.ui.theme.Gap
import kotlinx.coroutines.launch
import org.json.JSONObject

@Composable
fun LoginDialog(
    state: RisukoUiState,
    onOpenExternalUrl: (String) -> Unit,
    onChanged: () -> Unit,
    onDismiss: () -> Unit,
) {
    val scope = rememberCoroutineScope()
    val openedLoggedOut = remember { !state.isLoggedIn }
    var email by remember { mutableStateOf("") }
    var otpCode by remember { mutableStateOf("") }
    var otpRequested by remember { mutableStateOf(false) }
    var linkOnly by remember { mutableStateOf(false) }
    var busy by remember { mutableStateOf(false) }
    var githubBusy by remember { mutableStateOf(false) }
    var statusMsg by remember { mutableStateOf<String?>(null) }

    LaunchedEffect(state.isLoggedIn) {
        if (openedLoggedOut && state.isLoggedIn) {
            onChanged()
            onDismiss()
        }
    }

    AlertDialog(
        onDismissRequest = onDismiss,
        title = {
            Text(
                if (state.isLoggedIn) {
                    state.t("sync.cloud-sync", "Cloud Sync")
                } else {
                    state.t("sync.login-title", "Log in to Risuko Sync")
                },
            )
        },
        text = {
            Column(
                modifier = Modifier.fillMaxWidth(),
                verticalArrangement = Arrangement.spacedBy(Gap.Group),
            ) {
                if (state.isLoggedIn) {
                    Text(
                        text = state.tArgs(
                            "sync.login-logged-in-as",
                            "Logged in as {{email}}",
                            "email" to state.userLabel.orEmpty(),
                        ),
                        style = MaterialTheme.typography.bodyMedium,
                    )
                    Button(
                        enabled = !busy,
                        onClick = {
                            busy = true
                            scope.launch {
                                RisukoBridge.call("logout")
                                busy = false
                                onChanged()
                                onDismiss()
                            }
                        },
                        modifier = Modifier.fillMaxWidth(),
                    ) {
                        if (busy) {
                            CircularProgressIndicator(
                                modifier = Modifier.size(16.dp),
                                strokeWidth = 2.dp,
                                color = MaterialTheme.colorScheme.onPrimary,
                            )
                            Spacer(Modifier.width(Gap.Peer))
                        }
                        Text(state.t("sync.logout", "Logout"))
                    }
                } else {
                    AnimatedContent(
                        targetState = otpRequested,
                        transitionSpec = { fadeIn() togetherWith fadeOut() },
                        label = "login-step",
                    ) { inOtpStep ->
                        Column(
                            modifier = Modifier.fillMaxWidth(),
                            verticalArrangement = Arrangement.spacedBy(Gap.Group),
                        ) {
                            if (!inOtpStep) {
                                OutlinedTextField(
                                    value = email,
                                    onValueChange = { email = it },
                                    modifier = Modifier.fillMaxWidth(),
                                    singleLine = true,
                                    label = { Text(state.t("sync.login-email", "Email")) },
                                )
                                Button(
                                    enabled = email.isNotBlank() && !busy,
                                    onClick = {
                                        busy = true
                                        statusMsg = null
                                        scope.launch {
                                            val res = RisukoBridge.call("request_otp", JSONObject().put("email", email.trim()))
                                            busy = false
                                            if (res.isSuccess) {
                                                linkOnly = (res.getOrNull() as? JSONObject)?.optBoolean("sent", false) == true
                                                otpRequested = true
                                                statusMsg = if (linkOnly) {
                                                    state.t("sync.login-link-only", "A login link has been sent to your email")
                                                } else {
                                                    state.t("sync.login-code-sent", "A login link and verification code have been sent to your email")
                                                }
                                            } else {
                                                statusMsg = res.exceptionOrNull()?.message ?: state.t("sync.login-otp-fail", "Failed to send verification code")
                                            }
                                        }
                                    },
                                    modifier = Modifier.fillMaxWidth(),
                                ) {
                                    if (busy) {
                                        CircularProgressIndicator(
                                            modifier = Modifier.size(16.dp),
                                            strokeWidth = 2.dp,
                                            color = MaterialTheme.colorScheme.onPrimary,
                                        )
                                        Spacer(Modifier.width(Gap.Peer))
                                    }
                                    Text(state.t("sync.login-send-code", "Send login link"))
                                }

                                HorizontalDivider()

                                OutlinedButton(
                                    enabled = !busy && !githubBusy,
                                    onClick = {
                                        githubBusy = true
                                        statusMsg = null
                                        scope.launch {
                                            val res = RisukoBridge.call("github_oauth_url")
                                            githubBusy = false
                                            val url = (res.getOrNull() as? JSONObject)?.optNullableString("url")
                                            if (!url.isNullOrBlank()) {
                                                onOpenExternalUrl(url)
                                            } else {
                                                statusMsg = state.t("sync.login-github-fail", "GitHub login failed")
                                            }
                                        }
                                    },
                                    modifier = Modifier.fillMaxWidth(),
                                ) {
                                    if (githubBusy) {
                                        CircularProgressIndicator(
                                            modifier = Modifier.size(16.dp),
                                            strokeWidth = 2.dp,
                                        )
                                        Spacer(Modifier.width(Gap.Peer))
                                    }
                                    Text(state.t("sync.login-github", "Continue with GitHub"))
                                }
                            } else {
                                if (!linkOnly) {
                                    OutlinedTextField(
                                        value = otpCode,
                                        onValueChange = { otpCode = it },
                                        modifier = Modifier.fillMaxWidth(),
                                        singleLine = true,
                                        label = { Text(state.t("sync.login-verify-code", "Verification Code")) },
                                    )
                                }
                                Row(
                                    modifier = Modifier.fillMaxWidth(),
                                    horizontalArrangement = Arrangement.spacedBy(Gap.Peer),
                                ) {
                                    OutlinedButton(
                                        enabled = !busy,
                                        onClick = {
                                            otpRequested = false
                                            linkOnly = false
                                            statusMsg = null
                                        },
                                        modifier = Modifier.weight(1f),
                                    ) {
                                        Text(state.t("sync.login-back", "Back"))
                                    }
                                    if (!linkOnly) {
                                        Button(
                                            enabled = otpCode.isNotBlank() && !busy,
                                            onClick = {
                                                busy = true
                                                statusMsg = null
                                                scope.launch {
                                                    val res = RisukoBridge.call(
                                                        "verify_otp",
                                                        JSONObject().put("email", email.trim()).put("code", otpCode.trim()),
                                                    )
                                                    busy = false
                                                    if (res.isSuccess) {
                                                        onChanged()
                                                        onDismiss()
                                                    } else {
                                                        statusMsg = res.exceptionOrNull()?.message ?: state.t("sync.login-verify-fail", "Invalid or expired verification code")
                                                    }
                                                }
                                            },
                                            modifier = Modifier.weight(1f),
                                        ) {
                                            if (busy) {
                                                CircularProgressIndicator(
                                                    modifier = Modifier.size(16.dp),
                                                    strokeWidth = 2.dp,
                                                    color = MaterialTheme.colorScheme.onPrimary,
                                                )
                                                Spacer(Modifier.width(Gap.Peer))
                                            }
                                            Text(state.t("sync.login-verify", "Verify"))
                                        }
                                    }
                                }
                            }
                        }
                    }

                    statusMsg?.let {
                        Text(
                            text = state.isolate(it),
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.primary,
                        )
                    }
                }
            }
        },
        confirmButton = {
            TextButton(onClick = onDismiss) {
                Text(state.t("window.close", "Close"))
            }
        },
    )
}
