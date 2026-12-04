package app.risuko.mobile.ui.dialogs

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import app.risuko.mobile.bridge.RisukoBridge
import app.risuko.mobile.bridge.RisukoUiState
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
    var email by remember { mutableStateOf("") }
    var otpCode by remember { mutableStateOf("") }
    var otpRequested by remember { mutableStateOf(false) }
    var busy by remember { mutableStateOf(false) }
    var statusMsg by remember { mutableStateOf<String?>(null) }

    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text(if (state.isLoggedIn) "Cloud Account" else "Sign In to Risuko Cloud") },
        text = {
            Column(
                modifier = Modifier.fillMaxWidth(),
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                if (state.isLoggedIn) {
                    Text(
                        text = "Signed in as ${state.userLabel ?: "Account"}",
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
                        Text("Sign Out")
                    }
                } else {
                    OutlinedTextField(
                        value = email,
                        onValueChange = { email = it },
                        modifier = Modifier.fillMaxWidth(),
                        singleLine = true,
                        label = { Text("Email address") },
                    )
                    if (!otpRequested) {
                        Button(
                            enabled = email.isNotBlank() && !busy,
                            onClick = {
                                busy = true
                                statusMsg = null
                                scope.launch {
                                    val res = RisukoBridge.call("request_otp", JSONObject().put("email", email.trim()))
                                    busy = false
                                    if (res.isSuccess) {
                                        otpRequested = true
                                        statusMsg = "Verification code sent to $email"
                                    } else {
                                        statusMsg = res.exceptionOrNull()?.message ?: "Failed to send code"
                                    }
                                }
                            },
                            modifier = Modifier.fillMaxWidth(),
                        ) {
                            Text("Send Verification Code")
                        }
                    } else {
                        OutlinedTextField(
                            value = otpCode,
                            onValueChange = { otpCode = it },
                            modifier = Modifier.fillMaxWidth(),
                            singleLine = true,
                            label = { Text("6-digit verification code") },
                        )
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
                                        statusMsg = res.exceptionOrNull()?.message ?: "Verification failed"
                                    }
                                }
                            },
                            modifier = Modifier.fillMaxWidth(),
                        ) {
                            Text("Verify & Sign In")
                        }
                    }

                    HorizontalDivider()

                    OutlinedButton(
                        enabled = !busy,
                        onClick = {
                            scope.launch {
                                val res = RisukoBridge.call("github_oauth_url")
                                val url = (res.getOrNull() as? JSONObject)?.optString("url")
                                if (!url.isNullOrBlank()) {
                                    onOpenExternalUrl(url)
                                } else {
                                    statusMsg = "Could not open GitHub sign-in"
                                }
                            }
                        },
                        modifier = Modifier.fillMaxWidth(),
                    ) {
                        Text("Continue with GitHub")
                    }

                    statusMsg?.let {
                        Text(
                            text = it,
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.primary,
                        )
                    }
                }
            }
        },
        confirmButton = {
            TextButton(onClick = onDismiss) {
                Text("Close")
            }
        },
    )
}
