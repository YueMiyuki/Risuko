package app.risuko.mobile.ui.theme

import android.os.Build
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Shapes
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.dynamicDarkColorScheme
import androidx.compose.material3.dynamicLightColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextDirection
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.dp

val RisukoLightColors = lightColorScheme(
    primary = Color(0xFF5B5BD6),
    onPrimary = Color(0xFFFFFFFF),
    primaryContainer = Color(0xFFE3E0FF),
    onPrimaryContainer = Color(0xFF151268),
    secondary = Color(0xFF5E5C71),
    onSecondary = Color(0xFFFFFFFF),
    secondaryContainer = Color(0xFFE4E0F9),
    onSecondaryContainer = Color(0xFF1B192C),
    background = Color(0xFFFDF8FF),
    onBackground = Color(0xFF1C1B20),
    surface = Color(0xFFFDF8FF),
    onSurface = Color(0xFF1C1B20),
    surfaceContainerLow = Color(0xFFF7F2FA),
    surfaceContainer = Color(0xFFF1ECF4),
    surfaceContainerHigh = Color(0xFFEBE6EE),
    outline = Color(0xFF787680),
    outlineVariant = Color(0xFFC8C5D0),
    error = Color(0xFFBA1A1A),
)

val RisukoDarkColors = darkColorScheme(
    primary = Color(0xFFC3C0FF),
    onPrimary = Color(0xFF28269A),
    primaryContainer = Color(0xFF413FB4),
    onPrimaryContainer = Color(0xFFE3E0FF),
    secondary = Color(0xFFC7C4DC),
    onSecondary = Color(0xFF302E41),
    secondaryContainer = Color(0xFF464459),
    onSecondaryContainer = Color(0xFFE4E0F9),
    background = Color(0xFF16161D),
    onBackground = Color(0xFFECECF3),
    surface = Color(0xFF16161D),
    onSurface = Color(0xFFECECF3),
    surfaceContainerLowest = Color(0xFF111117),
    surfaceContainerLow = Color(0xFF1C1C25),
    surfaceContainer = Color(0xFF20202A),
    surfaceContainerHigh = Color(0xFF262631),
    surfaceContainerHighest = Color(0xFF31313D),
    outline = Color(0xFF928F99),
    outlineVariant = Color(0xFF47464F),
    error = Color(0xFFFFB4AB),
)

val CardRadius = 20.dp

val RisukoShapes = Shapes(
    small = RoundedCornerShape(12.dp),
    medium = RoundedCornerShape(16.dp),
    large = RoundedCornerShape(CardRadius),
    extraLarge = RoundedCornerShape(28.dp),
)

@Composable
fun isDarkTheme(themePref: String): Boolean = when (themePref.lowercase()) {
    "dark" -> true
    "light" -> false
    else -> isSystemInDarkTheme()
}

@Composable
fun RisukoTheme(
    themePref: String,
    dynamicColor: Boolean = true,
    isRtl: Boolean = false,
    content: @Composable () -> Unit,
) {
    val darkTheme = isDarkTheme(themePref)
    val context = LocalContext.current
    val scheme = when {
        dynamicColor && Build.VERSION.SDK_INT >= Build.VERSION_CODES.S -> {
            if (darkTheme) dynamicDarkColorScheme(context) else dynamicLightColorScheme(context)
        }
        darkTheme -> RisukoDarkColors
        else -> RisukoLightColors
    }
    val direction = if (isRtl) LayoutDirection.Rtl else LayoutDirection.Ltr
    val typography = MaterialTheme.typography
    val fieldStyle = typography.bodyLarge.copy(textDirection = TextDirection.Content, textAlign = TextAlign.Right)
    CompositionLocalProvider(LocalLayoutDirection provides direction) {
        MaterialTheme(
            colorScheme = scheme,
            shapes = RisukoShapes,
            typography = if (isRtl) typography.copy(bodyLarge = fieldStyle) else typography,
            content = content,
        )
    }
}
