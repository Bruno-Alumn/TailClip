package io.github.brunoalumn.tailclip

import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.ui.graphics.Color

// The same palette as the web app, taken from the icon's navy and cyan.
private val Light = lightColorScheme(
    primary = Color(0xFF0B2A8A),
    onPrimary = Color.White,
    primaryContainer = Color(0xFFE7EFFF),
    onPrimaryContainer = Color(0xFF0A58CA),
    secondary = Color(0xFF0A58CA),
    secondaryContainer = Color(0xFFE7EFFF),
    onSecondaryContainer = Color(0xFF0B2A8A),
    background = Color(0xFFF5F6F8),
    onBackground = Color(0xFF111827),
    surface = Color(0xFFF5F6F8),
    onSurface = Color(0xFF111827),
    surfaceContainerLowest = Color.White,
    surfaceContainerLow = Color.White,
    surfaceContainer = Color(0xFFEEF0F3),
    surfaceContainerHigh = Color(0xFFEEF0F3),
    surfaceContainerHighest = Color(0xFFE6E9EE),
    surfaceVariant = Color(0xFFEEF0F3),
    onSurfaceVariant = Color(0xFF4A5363),
    outline = Color(0xFFC9CED6),
    outlineVariant = Color(0xFFE3E6EB),
    error = Color(0xFFB42318),
)

private val Dark = darkColorScheme(
    primary = Color(0xFF5EC8F6),
    onPrimary = Color(0xFF04132F),
    primaryContainer = Color(0xFF142640),
    onPrimaryContainer = Color(0xFF72CDF6),
    secondary = Color(0xFF72CDF6),
    secondaryContainer = Color(0xFF142640),
    onSecondaryContainer = Color(0xFF72CDF6),
    background = Color(0xFF0D1117),
    onBackground = Color(0xFFE8ECF3),
    surface = Color(0xFF0D1117),
    onSurface = Color(0xFFE8ECF3),
    surfaceContainerLowest = Color(0xFF161B24),
    surfaceContainerLow = Color(0xFF161B24),
    surfaceContainer = Color(0xFF1F2531),
    surfaceContainerHigh = Color(0xFF1F2531),
    surfaceContainerHighest = Color(0xFF283040),
    surfaceVariant = Color(0xFF1F2531),
    onSurfaceVariant = Color(0xFFA4AEC0),
    outline = Color(0xFF3A4458),
    outlineVariant = Color(0xFF283040),
    error = Color(0xFFFF8A80),
)

val OkGreenLight = Color(0xFF137333)
val OkGreenDark = Color(0xFF7EE2A8)

@Composable
fun TailClipTheme(content: @Composable () -> Unit) {
    MaterialTheme(colorScheme = if (isSystemInDarkTheme()) Dark else Light, content = content)
}
