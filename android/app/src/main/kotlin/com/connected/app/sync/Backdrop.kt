package com.connected.app.sync

import android.os.Build
import android.view.Window
import android.view.WindowManager
import android.graphics.drawable.ColorDrawable
import androidx.annotation.RequiresApi
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.drawscope.DrawScope

private const val WallpaperBlurRadiusDp = 72f

/**
 * Shows the real system wallpaper behind this window and asks the compositor
 * to blur everything behind it. This is the Android equivalent of the desktop
 * app's compositor backdrop blur, and works with static and live wallpapers
 * without reading the wallpaper image or requesting storage permissions.
 *
 * Wallpaper touch forwarding is disabled so touches don't leak to live
 * wallpapers behind the app.
 */
@RequiresApi(Build.VERSION_CODES.S)
fun Window.applySystemWallpaperBackdrop(enabled: Boolean) {
    if (enabled) {
        setBackgroundDrawable(ColorDrawable(android.graphics.Color.TRANSPARENT))
        addFlags(WindowManager.LayoutParams.FLAG_SHOW_WALLPAPER)

        val attrs = attributes
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            attrs.setWallpaperTouchEventsEnabled(false)
        }
        attrs.setBlurBehindRadius(
            (WallpaperBlurRadiusDp * context.resources.displayMetrics.density).toInt()
        )
        attributes = attrs
        addFlags(WindowManager.LayoutParams.FLAG_BLUR_BEHIND)
    } else {
        clearFlags(
            WindowManager.LayoutParams.FLAG_SHOW_WALLPAPER or
                WindowManager.LayoutParams.FLAG_BLUR_BEHIND
        )
        val attrs = attributes
        attrs.setBlurBehindRadius(0)
        attributes = attrs
    }
}

/**
 * Pre-Android-12 fallback backdrop. Older releases have no cross-window blur,
 * so paint a soft generated field of colour behind the translucent glass
 * surfaces instead of the system wallpaper.
 */
@Composable
fun BlurBackdrop(
    dark: Boolean,
    modifier: Modifier = Modifier
) {
    Canvas(modifier = modifier.fillMaxSize()) {
        drawAmbientBackdrop(dark = dark)
    }
}

private data class BackdropBlob(
    val x: Float,
    val y: Float,
    val radiusScale: Float,
    val color: Color,
    val alpha: Float
)

private val darkBlobs = listOf(
    BackdropBlob(0.16f, 0.12f, 0.80f, Color(0xFF2F6BFF), 0.58f),
    BackdropBlob(0.94f, 0.26f, 0.72f, Color(0xFF7C4DFF), 0.44f),
    BackdropBlob(0.84f, 0.74f, 0.82f, Color(0xFF14B8A6), 0.48f),
    BackdropBlob(0.08f, 0.80f, 0.78f, Color(0xFF1D4ED8), 0.46f),
    BackdropBlob(0.50f, 0.44f, 0.56f, Color(0xFFD946EF), 0.22f),
    BackdropBlob(0.46f, 0.98f, 0.60f, Color(0xFF30D158), 0.24f)
)

private val lightBlobs = listOf(
    BackdropBlob(0.14f, 0.10f, 0.84f, Color(0xFF60A5FA), 0.50f),
    BackdropBlob(0.94f, 0.24f, 0.74f, Color(0xFFA78BFA), 0.40f),
    BackdropBlob(0.84f, 0.76f, 0.84f, Color(0xFF5EEAD4), 0.40f),
    BackdropBlob(0.08f, 0.82f, 0.80f, Color(0xFF38BDF8), 0.38f),
    BackdropBlob(0.50f, 0.46f, 0.58f, Color(0xFFF9A8D4), 0.28f),
    BackdropBlob(0.46f, 0.99f, 0.62f, Color(0xFF86EFAC), 0.28f)
)

private fun DrawScope.drawAmbientBackdrop(dark: Boolean) {
    val base = if (dark) Color(0xFF0A0D13) else Color(0xFFEEF2F8)
    drawRect(color = base)

    val unit = minOf(size.width, size.height)
    val blobs = if (dark) darkBlobs else lightBlobs
    blobs.forEach { blob ->
        val center = Offset(size.width * blob.x, size.height * blob.y)
        val radius = unit * blob.radiusScale
        drawCircle(
            brush = Brush.radialGradient(
                colors = listOf(
                    blob.color.copy(alpha = blob.alpha),
                    blob.color.copy(alpha = blob.alpha * 0.55f),
                    Color.Transparent
                ),
                center = center,
                radius = radius
            ),
            radius = radius,
            center = center
        )
    }
}
