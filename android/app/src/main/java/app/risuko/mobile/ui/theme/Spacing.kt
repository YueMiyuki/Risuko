package app.risuko.mobile.ui.theme

import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.coerceAtLeast
import androidx.compose.ui.unit.dp

object Gap {
    val Bound = 4.dp
    val Peer = 8.dp
    val Group = 12.dp
    val Section = 16.dp
    val Region = 24.dp
}

object Inset {
    val Chip = 4.dp
    val Control = 8.dp
    val Well = 12.dp
    val Card = 16.dp
    val Page = 16.dp
    val Dialog = 24.dp
    val Empty = 32.dp
}

object Radius {
    val Mark = 4.dp
    val Inner = 8.dp
    val Control = 12.dp
    val Card = 16.dp
    val Dialog = 28.dp

    fun inside(outer: Dp, gap: Dp) = (outer - gap).coerceAtLeast(Mark)
}

val FabClearance = 96.dp

// Buttons and segments grow with the screen only up to here
val ControlsWidth = 480.dp
