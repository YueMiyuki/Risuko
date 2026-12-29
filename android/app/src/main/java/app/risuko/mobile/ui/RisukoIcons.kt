package app.risuko.mobile.ui

import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.graphics.vector.addPathNodes
import androidx.compose.ui.unit.dp

private fun icon(name: String, path: String, autoMirror: Boolean = false): ImageVector =
    ImageVector.Builder(name, 24.dp, 24.dp, 24f, 24f, autoMirror = autoMirror)
        .addPath(addPathNodes(path), fill = SolidColor(Color.Black))
        .build()

object RisukoIcons {
    val Add by lazy {
        icon("Add", "M19 13h-6v6h-2v-6H5v-2h6V5h2v6h6v2Z")
    }
    val MoreVert by lazy {
        icon("MoreVert", "M12 8c1.1 0 2-0.9 2-2s-0.9-2-2-2s-2 0.9-2 2s0.9 2 2 2ZM12 10c-1.1 0-2 0.9-2 2s0.9 2 2 2s2-0.9 2-2s-0.9-2-2-2ZM12 16c-1.1 0-2 0.9-2 2s0.9 2 2 2s2-0.9 2-2s-0.9-2-2-2Z")
    }
    val ArrowBack by lazy {
        icon("ArrowBack", "M20 11H7.83l5.59-5.59L12 4l-8 8l8 8l1.41-1.41L7.83 13H20v-2Z", autoMirror = true)
    }
    val CheckCircle by lazy {
        icon("CheckCircle", "M12 2C6.48 2 2 6.48 2 12s4.48 10 10 10s10-4.48 10-10S17.52 2 12 2ZM10 17l-5-5l1.41-1.41L10 14.17l7.59-7.59L19 8l-9 9Z")
    }
    val Warning by lazy {
        icon("Warning", "M1 21h22L12 2L1 21ZM13 18h-2v-2h2v2ZM13 14h-2v-4h2v4Z")
    }
    val Cancel by lazy {
        icon("Cancel", "M12 2C6.47 2 2 6.47 2 12s4.47 10 10 10s10-4.47 10-10S17.53 2 12 2ZM17 15.59L15.59 17L12 13.41L8.41 17L7 15.59L10.59 12L7 8.41L8.41 7L12 10.59L15.59 7L17 8.41L13.41 12L17 15.59Z")
    }
    val Skipped by lazy {
        icon("Skipped", "M7 11v2h10v-2H7ZM12 2C6.48 2 2 6.48 2 12s4.48 10 10 10s10-4.48 10-10S17.52 2 12 2ZM12 20c-4.41 0-8-3.59-8-8s3.59-8 8-8s8 3.59 8 8s-3.59 8-8 8Z")
    }
    val Close by lazy {
        icon("Close", "M19 6.41L17.59 5L12 10.59L6.41 5L5 6.41L10.59 12L5 17.59L6.41 19L12 13.41L17.59 19L19 17.59L13.41 12Z")
    }
    val Delete by lazy {
        icon("Delete", "M6 19c0 1.1 0.9 2 2 2h8c1.1 0 2-0.9 2-2V7H6v12ZM19 4h-3.5l-1-1h-5l-1 1H5v2h14V4Z")
    }
    val Edit by lazy {
        icon("Edit", "M3 17.25V21h3.75L17.81 9.94l-3.75-3.75L3 17.25ZM20.71 7.04c0.39-0.39 0.39-1.02 0-1.41l-2.34-2.34c-0.39-0.39-1.02-0.39-1.41 0l-1.83 1.83l3.75 3.75l1.83-1.83Z")
    }
    val KeyboardArrowDown by lazy {
        icon("KeyboardArrowDown", "M7.41 8.59L12 13.17l4.59-4.58L18 10l-6 6l-6-6l1.41-1.41Z")
    }
    val PlayArrow by lazy {
        icon("PlayArrow", "M8 5v14l11-7Z")
    }
    val Refresh by lazy {
        icon("Refresh", "M17.65 6.35C16.2 4.9 14.21 4 12 4c-4.42 0-7.99 3.58-7.99 8s3.57 8 7.99 8c3.73 0 6.84-2.55 7.73-6h-2.08c-0.82 2.33-3.04 4-5.65 4c-3.31 0-6-2.69-6-6s2.69-6 6-6c1.66 0 3.14 0.69 4.22 1.78L13 11h7V4l-2.35 2.35Z")
    }
    val Search by lazy {
        icon("Search", "M15.5 14h-0.79l-0.28-0.27C15.41 12.59 16 11.11 16 9.5C16 5.91 13.09 3 9.5 3S3 5.91 3 9.5S5.91 16 9.5 16c1.61 0 3.09-0.59 4.23-1.57l0.27 0.28v0.79l5 4.99L20.49 19l-4.99-5ZM9.5 14C7.01 14 5 11.99 5 9.5S7.01 5 9.5 5S14 7.01 14 9.5S11.99 14 9.5 14Z")
    }
    val Settings by lazy {
        icon("Settings", "M19.14 12.94c0.04-0.3 0.06-0.61 0.06-0.94c0-0.32-0.02-0.64-0.07-0.94l2.03-1.58c0.18-0.14 0.23-0.41 0.12-0.61l-1.92-3.32c-0.12-0.22-0.37-0.29-0.59-0.22l-2.39 0.96c-0.5-0.38-1.03-0.7-1.62-0.94L14.4 2.81c-0.04-0.24-0.24-0.41-0.48-0.41h-3.84c-0.24 0-0.43 0.17-0.47 0.41L9.25 5.35C8.66 5.59 8.12 5.92 7.63 6.29L5.24 5.33c-0.22-0.08-0.47 0-0.59 0.22L2.74 8.87C2.62 9.08 2.66 9.34 2.86 9.48l2.03 1.58C4.84 11.36 4.8 11.69 4.8 12s0.02 0.64 0.07 0.94l-2.03 1.58c-0.18 0.14-0.23 0.41-0.12 0.61l1.92 3.32c0.12 0.22 0.37 0.29 0.59 0.22l2.39-0.96c0.5 0.38 1.03 0.7 1.62 0.94l0.36 2.54c0.05 0.24 0.24 0.41 0.48 0.41h3.84c0.24 0 0.44-0.17 0.47-0.41l0.36-2.54c0.59-0.24 1.13-0.56 1.62-0.94l2.39 0.96c0.22 0.08 0.47 0 0.59-0.22l1.92-3.32c0.12-0.22 0.07-0.47-0.12-0.61L19.14 12.94ZM12 15.6c-1.98 0-3.6-1.62-3.6-3.6s1.62-3.6 3.6-3.6s3.6 1.62 3.6 3.6S13.98 15.6 12 15.6Z")
    }
    val Share by lazy {
        icon("Share", "M18 16.08c-0.76 0-1.44 0.3-1.96 0.77L8.91 12.7c0.05-0.23 0.09-0.46 0.09-0.7s-0.04-0.47-0.09-0.7l7.05-4.11c0.54 0.5 1.25 0.81 2.04 0.81c1.66 0 3-1.34 3-3s-1.34-3-3-3s-3 1.34-3 3c0 0.24 0.04 0.47 0.09 0.7L8.04 9.81C7.5 9.31 6.79 9 6 9c-1.66 0-3 1.34-3 3s1.34 3 3 3c0.79 0 1.5-0.31 2.04-0.81l7.12 4.16c-0.05 0.21-0.08 0.43-0.08 0.65c0 1.61 1.31 2.92 2.92 2.92c1.61 0 2.92-1.31 2.92-2.92s-1.31-2.92-2.92-2.92Z")
    }
    val BarChart by lazy {
        icon("BarChart", "M4 9h4v11h-4ZM16 13h4v7h-4ZM10 4h4v16h-4Z")
    }
    val ContentCopy by lazy {
        icon("ContentCopy", "M16 1L4 1c-1.1 0-2 0.9-2 2v14h2L4 3h12L16 1ZM19 5L8 5c-1.1 0-2 0.9-2 2v14c0 1.1 0.9 2 2 2h11c1.1 0 2-0.9 2-2L21 7c0-1.1-0.9-2-2-2ZM19 21L8 21L8 7h11v14Z")
    }
    val Download by lazy {
        icon("Download", "M5 20h14v-2H5V20ZM19 9h-4V3H9v6H5l7 7L19 9Z")
    }
    val FolderOpen by lazy {
        icon("FolderOpen", "M20 6h-8l-2-2L4 4c-1.1 0-1.99 0.9-1.99 2L2 18c0 1.1 0.9 2 2 2h16c1.1 0 2-0.9 2-2L22 8c0-1.1-0.9-2-2-2ZM20 18L4 18L4 8h16v10Z")
    }
    val Pause by lazy {
        icon("Pause", "M6 19h4L10 5L6 5v14ZM14 5v14h4L18 5h-4Z")
    }
    val QrCodeScanner by lazy {
        icon("QrCodeScanner", "M9.5 6.5v3h-3v-3H9.5M11 5H5v6h6V5L11 5ZM9.5 14.5v3h-3v-3H9.5M11 13H5v6h6V13L11 13ZM17.5 6.5v3h-3v-3H17.5M19 5h-6v6h6V5L19 5ZM13 13h1.5v1.5H13V13ZM14.5 14.5H16V16h-1.5V14.5ZM16 13h1.5v1.5H16V13ZM13 16h1.5v1.5H13V16ZM14.5 17.5H16V19h-1.5V17.5ZM16 16h1.5v1.5H16V16ZM17.5 14.5H19V16h-1.5V14.5ZM17.5 17.5H19V19h-1.5V17.5ZM22 7h-2V4h-3V2h5V7ZM22 22v-5h-2v3h-3v2H22ZM2 22h5v-2H4v-3H2V22ZM2 2v5h2V4h3V2H2Z")
    }
    val SelectAll by lazy {
        icon("SelectAll", "M3 5h2L5 3c-1.1 0-2 0.9-2 2ZM3 13h2v-2L3 11v2ZM7 21h2v-2L7 19v2ZM3 9h2L5 7L3 7v2ZM13 3h-2v2h2L13 3ZM19 3v2h2c0-1.1-0.9-2-2-2ZM5 21v-2L3 19c0 1.1 0.9 2 2 2ZM3 17h2v-2L3 15v2ZM9 3L7 3v2h2L9 3ZM11 21h2v-2h-2v2ZM19 13h2v-2h-2v2ZM19 21c1.1 0 2-0.9 2-2h-2v2ZM19 9h2L21 7h-2v2ZM19 17h2v-2h-2v2ZM15 21h2v-2h-2v2ZM15 5h2L17 3h-2v2ZM7 17h10L17 7L7 7v10ZM9 9h6v6L9 15L9 9Z")
    }
    val Speed by lazy {
        icon("Speed", "M20.38 8.57l-1.23 1.85a8 8 0 0 1-0.22 7.58L5.07 18A8 8 0 0 1 15.58 6.85l1.85-1.23A10 10 0 0 0 3.35 19a2 2 0 0 0 1.72 1h13.85a2 2 0 0 0 1.74-1a10 10 0 0 0-0.27-10.44ZM10.59 15.41a2 2 0 0 0 2.83 0l5.66-8.49l-8.49 5.66a2 2 0 0 0 0 2.83Z")
    }
    val UploadFile by lazy {
        icon("UploadFile", "M14 2L6 2c-1.1 0-1.99 0.9-1.99 2L4 20c0 1.1 0.89 2 1.99 2L18 22c1.1 0 2-0.9 2-2L20 8l-6-6ZM18 20L6 20L6 4h7v5h5v11ZM8 15.01l1.41 1.41L11 14.84L11 19h2v-4.16l1.59 1.59L16 15.01L12.01 11Z")
    }
}
