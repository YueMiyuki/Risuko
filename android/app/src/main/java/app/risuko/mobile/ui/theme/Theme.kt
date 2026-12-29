package app.risuko.mobile.ui.theme

import android.os.Build
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.ColorScheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Shapes
import androidx.compose.material3.Typography
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.dynamicDarkColorScheme
import androidx.compose.material3.dynamicLightColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.compositeOver
import androidx.compose.ui.graphics.lerp
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextDirection
import androidx.compose.ui.unit.Density
import androidx.compose.ui.unit.LayoutDirection
import app.risuko.mobile.bridge.Palette
import app.risuko.mobile.bridge.Repository

// What Material has no role for
data class Accents(val success: Color, val warning: Color, val download: Color, val upload: Color)

val LocalAccents = staticCompositionLocalOf {
    Accents(Color(0xFF09AC45), Color(0xFFD78000), Color(0xFF619EFF), Color(0xFF5C5F66))
}

// Shown only until the core has answered with the chosen scheme
private val StartLight = Palette(
    bg = 0xFFFFFF, surface1 = 0xF8F8F9, surface2 = 0xF0F0F2, line = 0x00000024,
    text1 = 0x17181A, text2 = 0x5C5F66, text3 = 0x6E727B, accent = 0x3774D5, onAccent = 0xFFFFFF,
    danger = 0xDE3333, onDanger = 0xFFFFFF, success = 0x09AC45, warning = 0xD78000,
    download = 0x619EFF, upload = 0x5C5F66,
)
private val StartDark = StartLight.copy(
    bg = 0x16161D, surface1 = 0x1C1C25, surface2 = 0x262631, line = 0xFFFFFF29.toInt(),
    text1 = 0xECECF3, text2 = 0xA6A6B5, text3 = 0x8C8C9E, accent = 0x619EFF, onAccent = 0x111111,
    danger = 0xEF4444, onDanger = 0x111111, success = 0x22C55E, warning = 0xF59E0B, upload = 0xA6A6B5,
)

// Material draws menus and snackbars with the smallest shape and chips with the next one
private val RisukoShapes = Shapes(
    extraSmall = RoundedCornerShape(Radius.Card),
    small = RoundedCornerShape(Radius.Inner),
    medium = RoundedCornerShape(Radius.Control),
    large = RoundedCornerShape(Radius.Card),
    extraLarge = RoundedCornerShape(Radius.Dialog),
)

fun opaque(rgb: Int) = Color(0xFF000000.toInt() or rgb)

private fun schemeOf(palette: Palette, isDark: Boolean): ColorScheme {
    val bg = opaque(palette.bg)
    val surface1 = opaque(palette.surface1)
    val surface2 = opaque(palette.surface2)
    val text = opaque(palette.text1)
    val muted = opaque(palette.text2)
    val accent = opaque(palette.accent)
    val danger = opaque(palette.danger)
    val line = Color((palette.line ushr 8) or (palette.line shl 24)).compositeOver(bg)
    val soft = accent.copy(alpha = if (isDark) 0.24f else 0.14f).compositeOver(bg)
    val base = if (isDark) darkColorScheme() else lightColorScheme()
    return base.copy(
        primary = accent,
        onPrimary = opaque(palette.onAccent),
        primaryContainer = soft,
        onPrimaryContainer = lerp(accent, text, 0.45f),
        secondary = muted,
        onSecondary = bg,
        secondaryContainer = soft,
        onSecondaryContainer = lerp(accent, text, 0.45f),
        tertiary = opaque(palette.upload),
        background = bg,
        onBackground = text,
        surface = bg,
        onSurface = text,
        surfaceVariant = surface2,
        onSurfaceVariant = muted,
        surfaceTint = accent,
        surfaceContainerLowest = bg,
        surfaceContainerLow = bg,
        surfaceContainer = surface1,
        surfaceContainerHigh = surface2,
        surfaceContainerHighest = lerp(surface2, text, 0.05f),
        outline = opaque(palette.text3),
        outlineVariant = line,
        error = danger,
        onError = opaque(palette.onDanger),
        errorContainer = danger.copy(alpha = 0.14f).compositeOver(bg),
        onErrorContainer = lerp(danger, text, 0.3f),
        inverseSurface = text,
        inverseOnSurface = bg,
        inversePrimary = accent,
    )
}

private fun Typography.withTabularNumbers(): Typography {
    fun TextStyle.tabular() = copy(fontFeatureSettings = "tnum")
    return copy(
        displayLarge = displayLarge.tabular(),
        displayMedium = displayMedium.tabular(),
        displaySmall = displaySmall.tabular(),
        headlineLarge = headlineLarge.tabular(),
        headlineMedium = headlineMedium.tabular(),
        headlineSmall = headlineSmall.tabular(),
        titleLarge = titleLarge.tabular(),
        titleMedium = titleMedium.tabular(),
        titleSmall = titleSmall.tabular(),
        bodyLarge = bodyLarge.tabular(),
        bodyMedium = bodyMedium.tabular(),
        bodySmall = bodySmall.tabular(),
        labelLarge = labelLarge.tabular(),
        labelMedium = labelMedium.tabular(),
        labelSmall = labelSmall.tabular(),
    )
}

private fun fontScaleOf(size: String) = when (size) {
    "small" -> 13f / 14f
    "large" -> 15f / 14f
    "extra-large" -> 16f / 14f
    else -> 1f
}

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
    val isDark = isDarkTheme(themePref)
    val context = LocalContext.current
    val palettes by Repository.palettes.collectAsState()
    val config by Repository.config.collectAsState()
    val palette = palettes?.let { if (isDark) it.dark.colors else it.light.colors }
        ?: if (isDark) StartDark else StartLight
    val isDynamic = dynamicColor && Build.VERSION.SDK_INT >= Build.VERSION_CODES.S
    val scheme = when {
        !isDynamic -> schemeOf(palette, isDark)
        isDark -> dynamicDarkColorScheme(context)
        else -> dynamicLightColorScheme(context)
    }
    val accents = Accents(
        success = opaque(palette.success),
        warning = opaque(palette.warning),
        download = if (isDynamic) scheme.primary else opaque(palette.download),
        upload = if (isDynamic) scheme.onSurfaceVariant else opaque(palette.upload),
    )
    val density = LocalDensity.current
    val scale = fontScaleOf(config.json.optString("font-size"))
    val direction = if (isRtl) LayoutDirection.Rtl else LayoutDirection.Ltr
    val typography = MaterialTheme.typography.withTabularNumbers()
    // Fields align right whatever is typed into them
    val rtlBody = typography.bodyLarge.copy(textDirection = TextDirection.Content, textAlign = TextAlign.Right)
    CompositionLocalProvider(
        LocalLayoutDirection provides direction,
        LocalDensity provides Density(density.density, density.fontScale * scale),
        LocalAccents provides accents,
    ) {
        MaterialTheme(
            colorScheme = scheme,
            shapes = RisukoShapes,
            typography = if (isRtl) typography.copy(bodyLarge = rtlBody) else typography,
            content = content,
        )
    }
}
