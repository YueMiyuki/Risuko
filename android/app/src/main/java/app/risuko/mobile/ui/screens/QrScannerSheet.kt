package app.risuko.mobile.ui.screens

import android.Manifest
import android.content.ActivityNotFoundException
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.provider.Settings
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.camera.core.ImageAnalysis
import androidx.camera.core.ImageProxy
import androidx.camera.view.CameraController
import androidx.camera.view.LifecycleCameraController
import androidx.camera.view.PreviewView
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.viewinterop.AndroidView
import androidx.core.content.ContextCompat
import androidx.lifecycle.compose.LocalLifecycleOwner
import app.risuko.mobile.bridge.Texts
import app.risuko.mobile.ui.tasks.BusyButton
import app.risuko.mobile.ui.theme.Gap
import app.risuko.mobile.ui.theme.Inset
import com.google.zxing.BinaryBitmap
import com.google.zxing.PlanarYUVLuminanceSource
import com.google.zxing.ReaderException
import com.google.zxing.common.HybridBinarizer
import com.google.zxing.qrcode.QRCodeReader
import java.util.concurrent.Executors

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun QrScannerSheet(
    texts: Texts,
    onScanned: (String) -> Unit,
    onDismiss: () -> Unit,
) {
    val context = LocalContext.current
    var isAllowed by remember {
        mutableStateOf(
            ContextCompat.checkSelfPermission(context, Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED,
        )
    }
    var isRefused by remember { mutableStateOf(false) }
    val permission = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) {
        isAllowed = it
        isRefused = !it
    }
    LaunchedEffect(Unit) {
        if (!isAllowed) permission.launch(Manifest.permission.CAMERA)
    }

    ModalBottomSheet(
        onDismissRequest = onDismiss,
        sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true),
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .navigationBarsPadding()
                .padding(start = Inset.Dialog, end = Inset.Dialog, bottom = Gap.Section),
            verticalArrangement = Arrangement.spacedBy(Gap.Group),
            horizontalAlignment = Alignment.CenterHorizontally,
        ) {
            Text(texts.t("share.scan-qr", "Scan QR code"), style = MaterialTheme.typography.titleLarge)
            if (isAllowed) {
                CameraPreview(texts, onScanned)
            } else {
                Text(
                    texts.t("app.mobile.camera-permission-required", "Camera permission is required to scan a QR code."),
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
                BusyButton(
                    texts.t("app.mobile.grant-camera-permission", "Grant camera permission"),
                    onClick = { permission.launch(Manifest.permission.CAMERA) },
                )
                // After a second refusal the system no longer asks
                if (isRefused) {
                    TextButton(onClick = {
                        val page = Uri.fromParts("package", context.packageName, null)
                        try {
                            context.startActivity(Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, page))
                        } catch (_: ActivityNotFoundException) {
                        }
                    }) { Text(texts.t("app.mobile.exact-alarm-open", "Open settings")) }
                }
            }
        }
    }
}

@Composable
private fun CameraPreview(texts: Texts, onScanned: (String) -> Unit) {
    val context = LocalContext.current
    val owner = LocalLifecycleOwner.current
    val scanned by rememberUpdatedState(onScanned)
    var failure by remember { mutableStateOf<String?>(null) }
    val controller = remember { LifecycleCameraController(context) }

    DisposableEffect(owner) {
        val executor = Executors.newSingleThreadExecutor()
        val main = ContextCompat.getMainExecutor(context)
        val reader = QRCodeReader()
        var isDelivered = false
        controller.setEnabledUseCases(CameraController.IMAGE_ANALYSIS)
        controller.imageAnalysisBackpressureStrategy = ImageAnalysis.STRATEGY_KEEP_ONLY_LATEST
        controller.setImageAnalysisAnalyzer(executor) { image ->
            val code = image.use { decodeQr(it, reader) } ?: return@setImageAnalysisAnalyzer
            main.execute {
                if (!isDelivered) {
                    isDelivered = true
                    scanned(code)
                }
            }
        }
        controller.bindToLifecycle(owner)
        controller.initializationFuture.addListener(
            { failure = runCatching { controller.initializationFuture.get() }.exceptionOrNull()?.message },
            main,
        )
        onDispose {
            isDelivered = true
            controller.clearImageAnalysisAnalyzer()
            controller.unbind()
            executor.shutdown()
        }
    }

    AndroidView(
        modifier = Modifier.fillMaxWidth().aspectRatio(1f).clip(MaterialTheme.shapes.large),
        factory = { PreviewView(it).apply { this.controller = controller } },
    )
    failure?.let { Text(texts.isolate(it), color = MaterialTheme.colorScheme.error) }
}

private fun decodeQr(image: ImageProxy, reader: QRCodeReader): String? {
    val plane = image.planes.firstOrNull() ?: return null
    val bytes = ByteArray(plane.buffer.remaining()).also { plane.buffer.get(it) }
    val source = PlanarYUVLuminanceSource(
        bytes, plane.rowStride, image.height, 0, 0, image.width, image.height, false,
    )
    return try {
        reader.decode(BinaryBitmap(HybridBinarizer(source))).text?.takeIf { it.isNotBlank() }
    } catch (_: ReaderException) {
        null
    } finally {
        reader.reset()
    }
}
