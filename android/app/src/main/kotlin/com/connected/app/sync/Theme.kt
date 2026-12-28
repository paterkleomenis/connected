package com.connected.app.sync

import android.app.Activity
import android.os.Build
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.ColorScheme
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.MenuDefaults
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.unit.dp
import androidx.core.view.WindowCompat

enum class ThemeMode(val storageValue: String) {
    SYSTEM("system"),
    LIGHT("light"),
    DARK("dark");

    companion object {
        fun fromStorageValue(value: String?): ThemeMode {
            return entries.firstOrNull { it.storageValue == value } ?: SYSTEM
        }
    }
}

@Immutable
data class GlassStyle(
    val enabled: Boolean = false,
    val strength: Int = 40,
    val dark: Boolean = false
)

val LocalGlassStyle = staticCompositionLocalOf { GlassStyle() }

private val ColorBgPrimary = Color(0xFF000000)
private val ColorBgSecondary = Color(0xFF000000)
private val ColorBgTertiary = Color(0xFF1C1C1E)
private val ColorAccent = Color(0xFFFFFFFF)
private val ColorLightText = Color(0xFF1D1D1F)
private val ColorLightBackground = Color(0xFFF5F5F7)
private val ColorLightSurface = Color(0xFFFFFFFF)
private val ColorLightSurfaceVariant = Color(0xFFE8E8ED)
private val ColorSuccess = Color(0xFF30D158)
private val ColorError = Color(0xFFFF453A)
private val ColorDarkGlassBase = Color(0xFF1C1C1E)

private val ConnectedDarkColorScheme = darkColorScheme(
    primary = ColorAccent,
    onPrimary = Color.Black,
    primaryContainer = Color(0xFF333333),
    onPrimaryContainer = Color.White,

    secondary = ColorBgSecondary,
    onSecondary = Color.White,
    secondaryContainer = Color(0xFF333333),
    onSecondaryContainer = Color.White,

    tertiary = ColorSuccess,
    onTertiary = Color.Black,
    tertiaryContainer = Color(0xFF1E5C35),
    onTertiaryContainer = Color(0xFFB8F7CC),

    background = ColorBgPrimary,
    onBackground = Color.White,

    surface = ColorBgSecondary,
    onSurface = Color.White,

    surfaceVariant = ColorBgTertiary,
    onSurfaceVariant = Color(0xFFD1D1D6),
    outline = Color(0xFF8E8E93),
    outlineVariant = Color(0xFF3A3A3C),

    error = ColorError,
    onError = Color.White,
    errorContainer = Color(0xFF5A1A16),
    onErrorContainer = Color(0xFFFFDAD6)
)

private val ConnectedLightColorScheme = lightColorScheme(
    primary = Color.Black,
    onPrimary = Color.White,
    primaryContainer = ColorLightSurfaceVariant,
    onPrimaryContainer = ColorLightText,

    secondary = ColorLightText,
    onSecondary = Color.White,
    secondaryContainer = Color(0xFFD9D9DE),
    onSecondaryContainer = ColorLightText,

    tertiary = ColorSuccess,
    onTertiary = Color.Black,
    tertiaryContainer = Color(0xFFB8F7CC),
    onTertiaryContainer = Color(0xFF00210F),

    background = ColorLightBackground,
    onBackground = ColorLightText,

    surface = ColorLightSurface,
    onSurface = ColorLightText,

    surfaceVariant = ColorLightSurfaceVariant,
    onSurfaceVariant = Color(0xFF3D3D42),
    outline = Color(0xFF737378),
    outlineVariant = Color(0xFFC8C8CC),

    error = ColorError,
    onError = Color.White,
    errorContainer = Color(0xFFF9DEDC),
    onErrorContainer = Color(0xFF410E0B)
)

/**
 * Glass opacity for the app background and glass surfaces.
 * Strength 0 is the most opaque glass, 100 is the most transparent.
 * Light glass stays only slightly more opaque than dark so dark text remains
 * readable over dark wallpapers.
 */
fun glassAlpha(strength: Int, dark: Boolean): Float {
    val s = strength.coerceIn(0, 100).toFloat()
    return if (dark) {
        (0.62f - 0.0044f * s).coerceIn(0.12f, 0.95f)
    } else {
        (0.66f - 0.0046f * s).coerceIn(0.18f, 0.90f)
    }
}

private fun darkGlassColorScheme(strength: Int): ColorScheme {
    val alpha = glassAlpha(strength, true)
    val softAlpha = (alpha * (0.55f / 0.72f)).coerceIn(0.12f, 0.95f)
    val cardAlpha = 0.35f

    return darkColorScheme(
        primary = ColorAccent,
        onPrimary = Color.Black,
        primaryContainer = Color(0xFF333333).copy(alpha = 0.68f),
        onPrimaryContainer = Color.White,

        secondary = ColorDarkGlassBase.copy(alpha = softAlpha),
        onSecondary = Color.White,
        secondaryContainer = Color(0xFF3A3A3C).copy(alpha = 0.62f),
        onSecondaryContainer = Color.White,

        tertiary = ColorSuccess,
        onTertiary = Color.Black,
        tertiaryContainer = Color(0xFF1E5C35).copy(alpha = 0.78f),
        onTertiaryContainer = Color(0xFFB8F7CC),

        background = ColorDarkGlassBase.copy(alpha = alpha),
        onBackground = Color.White,

        surface = ColorDarkGlassBase.copy(alpha = softAlpha),
        onSurface = Color.White,

        surfaceVariant = ColorDarkGlassBase.copy(alpha = cardAlpha),
        onSurfaceVariant = Color(0xFFD1D1D6),
        surfaceTint = Color.Transparent,
        inverseSurface = Color(0xFFE5E5EA),
        inverseOnSurface = Color(0xFF1C1C1E),
        inversePrimary = Color.Black,

        surfaceBright = Color(0xFF2C2C2E).copy(alpha = 0.70f),
        surfaceDim = Color(0xFF0B0B0C).copy(alpha = 0.78f),
        surfaceContainerLowest = ColorDarkGlassBase.copy(alpha = 0.25f),
        surfaceContainerLow = ColorDarkGlassBase.copy(alpha = 0.78f),
        surfaceContainer = ColorDarkGlassBase.copy(alpha = 0.82f),
        surfaceContainerHigh = ColorDarkGlassBase.copy(alpha = 0.86f),
        surfaceContainerHighest = ColorDarkGlassBase.copy(alpha = cardAlpha),

        outline = Color(0xFF8E8E93),
        outlineVariant = Color.White.copy(alpha = 0.16f),
        scrim = Color.Black.copy(alpha = 0.55f),

        error = ColorError,
        onError = Color.White,
        errorContainer = Color(0xFF5A1A16).copy(alpha = 0.82f),
        onErrorContainer = Color(0xFFFFDAD6)
    )
}

private fun lightGlassColorScheme(strength: Int): ColorScheme {
    val alpha = glassAlpha(strength, false)
    val cardAlpha = 0.42f
    val surfaceAlpha = (0.68f - 0.0016f * strength).coerceIn(0.52f, 0.85f)

    return lightColorScheme(
        primary = Color.Black,
        onPrimary = Color.White,
        primaryContainer = ColorLightSurfaceVariant.copy(alpha = 0.64f),
        onPrimaryContainer = ColorLightText,

        secondary = ColorLightText.copy(alpha = 0.88f),
        onSecondary = Color.White,
        secondaryContainer = Color(0xFFD9D9DE).copy(alpha = 0.58f),
        onSecondaryContainer = ColorLightText,

        tertiary = ColorSuccess,
        onTertiary = Color.Black,
        tertiaryContainer = Color(0xFFB8F7CC).copy(alpha = 0.70f),
        onTertiaryContainer = Color(0xFF00210F),

        background = ColorLightBackground.copy(alpha = alpha),
        onBackground = ColorLightText,

        surface = ColorLightSurface.copy(alpha = surfaceAlpha),
        onSurface = ColorLightText,

        surfaceVariant = ColorLightSurface.copy(alpha = cardAlpha),
        onSurfaceVariant = Color(0xFF3D3D42),
        surfaceTint = Color.Transparent,
        inverseSurface = Color(0xFF2C2C2E),
        inverseOnSurface = Color.White,
        inversePrimary = Color.White,

        surfaceBright = ColorLightSurface.copy(alpha = 0.82f),
        surfaceDim = Color(0xFFD6D6DB).copy(alpha = 0.76f),
        surfaceContainerLowest = ColorLightSurface.copy(alpha = 0.25f),
        surfaceContainerLow = ColorLightSurface.copy(alpha = 0.80f),
        surfaceContainer = ColorLightSurface.copy(alpha = 0.84f),
        surfaceContainerHigh = ColorLightSurface.copy(alpha = 0.88f),
        surfaceContainerHighest = ColorLightSurface.copy(alpha = cardAlpha),

        outline = Color(0xFF737378),
        outlineVariant = Color.Black.copy(alpha = 0.10f),
        scrim = Color.Black.copy(alpha = 0.35f),

        error = ColorError,
        onError = Color.White,
        errorContainer = Color(0xFFF9DEDC).copy(alpha = 0.82f),
        onErrorContainer = Color(0xFF410E0B)
    )
}

@Composable
fun ConnectedTheme(
    themeMode: ThemeMode = ThemeMode.SYSTEM,
    blurEnabled: Boolean = false,
    blurStrength: Int = 40,
    content: @Composable () -> Unit
) {
    val systemDarkTheme = isSystemInDarkTheme()
    val darkTheme = when (themeMode) {
        ThemeMode.SYSTEM -> systemDarkTheme
        ThemeMode.LIGHT -> false
        ThemeMode.DARK -> true
    }

    val strength = blurStrength.coerceIn(0, 100)
    val colorScheme = if (blurEnabled) {
        if (darkTheme) darkGlassColorScheme(strength) else lightGlassColorScheme(strength)
    } else {
        if (darkTheme) ConnectedDarkColorScheme else ConnectedLightColorScheme
    }

    val view = LocalView.current
    val usesSystemWallpaper = Build.VERSION.SDK_INT >= Build.VERSION_CODES.S
    if (!view.isInEditMode) {
        DisposableEffect(blurEnabled, view) {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                (view.context as Activity).window.applySystemWallpaperBackdrop(blurEnabled)
            }
            onDispose { }
        }

        SideEffect {
            val window = (view.context as Activity).window
            WindowCompat.getInsetsController(window, view).isAppearanceLightStatusBars = !darkTheme
            WindowCompat.getInsetsController(window, view).isAppearanceLightNavigationBars = !darkTheme
        }
    }

    CompositionLocalProvider(
        LocalGlassStyle provides GlassStyle(
            enabled = blurEnabled,
            strength = strength,
            dark = darkTheme
        )
    ) {
        Box(modifier = Modifier.fillMaxSize()) {
            if (blurEnabled && !usesSystemWallpaper) {
                BlurBackdrop(
                    dark = darkTheme,
                    modifier = Modifier.fillMaxSize()
                )
            }
            MaterialTheme(
                colorScheme = colorScheme,
                content = content
            )
        }
    }
}

/**
 * Card with the subtle hairline used by desktop frosted-glass panels. Falls
 * back to a plain Material card when the blurred backdrop is disabled.
 */
@Composable
fun GlassCard(
    modifier: Modifier = Modifier,
    containerColor: Color = MaterialTheme.colorScheme.surfaceVariant,
    onClick: (() -> Unit)? = null,
    content: @Composable ColumnScope.() -> Unit
) {
    val border = if (LocalGlassStyle.current.enabled) {
        BorderStroke(1.dp, MaterialTheme.colorScheme.outlineVariant)
    } else {
        null
    }
    val colors = CardDefaults.cardColors(containerColor = containerColor)

    if (onClick != null) {
        Card(
            onClick = onClick,
            modifier = modifier,
            colors = colors,
            border = border,
            content = content
        )
    } else {
        Card(
            modifier = modifier,
            colors = colors,
            border = border,
            content = content
        )
    }
}

/**
 * Dropdown menu with the same translucent glass surface and hairline as
 * [GlassCard] when the blurred backdrop is enabled.
 */
@Composable
fun GlassDropdownMenu(
    expanded: Boolean,
    onDismissRequest: () -> Unit,
    modifier: Modifier = Modifier,
    content: @Composable ColumnScope.() -> Unit
) {
    val glass = LocalGlassStyle.current.enabled
    val menuColor = MaterialTheme.colorScheme.surfaceVariant.let { cardColor ->
        cardColor.copy(alpha = (cardColor.alpha + 0.10f).coerceAtMost(0.90f))
    }
    DropdownMenu(
        expanded = expanded,
        onDismissRequest = onDismissRequest,
        modifier = modifier,
        containerColor = if (glass) menuColor else MenuDefaults.containerColor,
        border = if (glass) {
            BorderStroke(1.dp, MaterialTheme.colorScheme.outlineVariant)
        } else {
            null
        },
        content = content
    )
}
