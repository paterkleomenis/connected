package com.connected.app.sync

import android.app.DownloadManager
import android.content.Context
import androidx.core.net.toUri
import android.os.Environment
import android.util.Log
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import uniffi.connected_ffi.checkForUpdates

data class UpdateInfo(
    val versionName: String,
    val downloadUrl: String
)

object AppUpdater {
    private const val TAG = "AppUpdater"
    const val PLAY_STORE_PACKAGE = "com.connected.app.sync"
    const val PLAY_STORE_URL = "https://play.google.com/store/apps/details?id=$PLAY_STORE_PACKAGE"

    /**
     * Whether the direct-APK self-update flow is allowed in this build.
     * Play Store-flavor builds and Play-managed installs update via Google Play.
     */
    fun isSelfUpdateAllowed(context: Context): Boolean {
        if (BuildConfig.DEBUG) return false
        return !isPlayStoreInstall(context)
    }

    /**
     * Redirects Play-flavor users to the Play Store listing instead of
     * offering a direct APK download.
     */
    fun openPlayStoreListing(context: Context) {
        try {
            val marketIntent = android.content.Intent(
                android.content.Intent.ACTION_VIEW,
                "market://details?id=$PLAY_STORE_PACKAGE".toUri()
            ).addFlags(android.content.Intent.FLAG_ACTIVITY_NEW_TASK)
            context.startActivity(marketIntent)
        } catch (e: android.content.ActivityNotFoundException) {
            try {
                val webIntent = android.content.Intent(
                    android.content.Intent.ACTION_VIEW,
                    PLAY_STORE_URL.toUri()
                ).addFlags(android.content.Intent.FLAG_ACTIVITY_NEW_TASK)
                context.startActivity(webIntent)
            } catch (e2: Exception) {
                Log.e(TAG, "Failed to open Play Store listing", e2)
            }
        } catch (e: Exception) {
            Log.e(TAG, "Failed to open Play Store listing", e)
        }
    }

    /**
     * Checks if the app is Play Store-managed: installed via Google Play, or
     * built as a non-sideload flavor (which cannot self-update).
     */
    fun isPlayStoreInstall(context: Context): Boolean {
        try {
            val installer = if (android.os.Build.VERSION.SDK_INT >= android.os.Build.VERSION_CODES.R) {
                context.packageManager.getInstallSourceInfo(context.packageName).installingPackageName
            } else {
                @Suppress("DEPRECATION")
                context.packageManager.getInstallerPackageName(context.packageName)
            }
            if (installer != null && installer.startsWith("com.android.vending")) return true
        } catch (e: Exception) {
            Log.e(TAG, "Error checking installer package", e)
        }
        return BuildConfig.FLAVOR != "sideload"
    }

    /**
     * Checks GitHub for the latest release.
     * Returns UpdateInfo if a newer version is found, null otherwise.
     */
    suspend fun checkForUpdate(currentVersion: String): UpdateInfo? = withContext(Dispatchers.IO) {
        try {
            val info = checkForUpdates(currentVersion, "android")
            if (!info.hasUpdate) return@withContext null
            val downloadUrl = info.downloadUrl ?: return@withContext null
            UpdateInfo(info.latestVersion, downloadUrl)
        } catch (e: Exception) {
            Log.e(TAG, "Failed to check for updates", e)
            null
        }
    }

    /**
     * Downloads the APK and triggers install once completed via DownloadManager.
     */
    fun downloadUpdate(context: Context, downloadUrl: String, versionName: String) {
        try {
            val request = DownloadManager.Request(downloadUrl.toUri())
                .setTitle("Downloading Connected $versionName")
                .setDescription("Downloading app update")
                .setNotificationVisibility(DownloadManager.Request.VISIBILITY_VISIBLE_NOTIFY_COMPLETED)
                .setDestinationInExternalPublicDir(Environment.DIRECTORY_DOWNLOADS, "connected-update-$versionName.apk")
                .setMimeType("application/vnd.android.package-archive")

            val downloadManager = context.getSystemService(Context.DOWNLOAD_SERVICE) as DownloadManager
            downloadManager.enqueue(request)
        } catch (e: Exception) {
            Log.e(TAG, "Failed to download update", e)
        }
    }
}
