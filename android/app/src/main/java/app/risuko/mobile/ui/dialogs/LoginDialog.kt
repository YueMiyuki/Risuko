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
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import app.risuko.mobile.bridge.AccountState
import app.risuko.mobile.bridge.Texts
import app.risuko.mobile.bridge.orSay
import app.risuko.mobile.ui.theme.Gap
import kotlinx.coroutines.launch

@Composable
fun LoginDialog(
    texts: Texts,
    onOpenExternalUrl: (String) -> Unit,
    account: AccountState,
    onDismiss: () -> Unit,
) {
    val scope = rememberCoroutineScope()
    val signedIn by account.account.collectAsState()
    val openedLoggedOut = remember { !signedIn.isLoggedIn }
    var email by remember { mutableStateOf("") }
    var otpCode by remember { mutableStateOf("") }
    var otpRequested by remember { mutableStateOf(false) }
    var linkOnly by remember { mutableStateOf(false) }
    var busy by remember { mutableStateOf(false) }
    var githubBusy by remember { mutableStateOf(false) }
    var statusMsg by remember { mutableStateOf<String?>(null) }

    LaunchedEffect(signedIn.isLoggedIn) {
        if (openedLoggedOut && signedIn.isLoggedIn) onDismiss()
    }

    AlertDialog(
        onDismissRequest = onDismiss,
        title = {
            Text(
                if (signedIn.isLoggedIn) {
                    texts.t("sync.cloud-sync", "Cloud Sync")
                } else {
                    texts.t("sync.login-title", "Log in to Risuko Sync")
                },
            )
        },
        text = {
            Column(
                modifier = Modifier.fillMaxWidth(),
                verticalArrangement = Arrangement.spacedBy(Gap.Group),
            ) {
                if (signedIn.isLoggedIn) {
                    Text(
                        text = texts.tArgs(
                            "sync.login-logged-in-as",
                            "Logged in as {{email}}",
                            "email" to signedIn.label.orEmpty(),
                        ),
                        style = MaterialTheme.typography.bodyMedium,
                    )
                    Button(
                        enabled = !busy,
                        onClick = {
                            busy = true
                            scope.launch {
                                account.logout().orSay()
                                busy = false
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
                        Text(texts.t("sync.logout", "Logout"))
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
                                    label = { Text(texts.t("sync.login-email", "Email")) },
                                )
                                Button(
                                    enabled = email.isNotBlank() && !busy,
                                    onClick = {
                                        busy = true
                                        statusMsg = null
                                        scope.launch {
                                            val result = account.requestOtp(email)
                                            busy = false
                                            result.onSuccess {
                                                linkOnly = it
                                                otpRequested = true
                                                statusMsg = if (linkOnly) {
                                                    texts.t("sync.login-link-only", "A login link has been sent to your email")
                                                } else {
                                                    texts.t("sync.login-code-sent", "A login link and verification code have been sent to your email")
                                                }
                                            }.onFailure {
                                                statusMsg = it.message ?: texts.t("sync.login-otp-fail", "Failed to send verification code")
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
                                    Text(texts.t("sync.login-send-code", "Send login link"))
                                }

                                HorizontalDivider()

                                OutlinedButton(
                                    enabled = !busy && !githubBusy,
                                    onClick = {
                                        githubBusy = true
                                        statusMsg = null
                                        scope.launch {
                                            val url = account.githubUrl().getOrNull()
                                            githubBusy = false
                                            if (!url.isNullOrBlank()) {
                                                onOpenExternalUrl(url)
                                            } else {
                                                statusMsg = texts.t("sync.login-github-fail", "GitHub login failed")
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
                                    Text(texts.t("sync.login-github", "Continue with GitHub"))
                                }
                            } else {
                                if (!linkOnly) {
                                    OutlinedTextField(
                                        value = otpCode,
                                        onValueChange = { otpCode = it },
                                        modifier = Modifier.fillMaxWidth(),
                                        singleLine = true,
                                        label = { Text(texts.t("sync.login-verify-code", "Verification Code")) },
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
                                        Text(texts.t("sync.login-back", "Back"))
                                    }
                                    if (!linkOnly) {
                                        Button(
                                            enabled = otpCode.isNotBlank() && !busy,
                                            onClick = {
                                                busy = true
                                                statusMsg = null
                                                scope.launch {
                                                    val result = account.verifyOtp(email, otpCode)
                                                    busy = false
                                                    result.onSuccess { onDismiss() }.onFailure {
                                                        statusMsg = it.message ?: texts.t("sync.login-verify-fail", "Invalid or expired verification code")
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
                                            Text(texts.t("sync.login-verify", "Verify"))
                                        }
                                    }
                                }
                            }
                        }
                    }

                    statusMsg?.let {
                        Text(
                            text = texts.isolate(it),
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.primary,
                        )
                    }
                }
            }
        },
        confirmButton = {
            TextButton(onClick = onDismiss) {
                Text(texts.t("window.close", "Close"))
            }
        },
    )
}
