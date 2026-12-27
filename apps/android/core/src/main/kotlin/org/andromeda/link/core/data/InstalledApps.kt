package org.andromeda.link.core.data

import android.content.Context
import android.content.Intent
import android.content.pm.ApplicationInfo
import android.content.pm.PackageManager
import android.graphics.Bitmap
import android.graphics.Canvas
import org.andromeda.link.ffi.InstalledApp
import org.andromeda.link.ffi.PhoneApps
import java.io.ByteArrayOutputStream

/**
 * The launcher's apps with the files Android installed them from, for a desktop whose apps switch is on. Android lets
 * every app read those files; an app's own data stays out of reach. Called off the main thread.
 */
class InstalledApps(
    private val context: Context,
) : PhoneApps {
    private val packages: PackageManager get() = context.packageManager

    override fun list(): List<InstalledApp> =
        packages
            .queryIntentActivities(Intent(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_LAUNCHER), 0)
            .map { it.activityInfo.applicationInfo }
            .distinctBy { it.packageName }
            .filter { it.packageName != context.packageName }
            .mapNotNull(::describe)

    /** Null for an app that went away meanwhile. */
    private fun describe(app: ApplicationInfo): InstalledApp? =
        runCatching {
            val info = packages.getPackageInfo(app.packageName, 0)
            InstalledApp(
                `package` = app.packageName,
                name = app.loadLabel(packages).toString(),
                version = info.versionName.orEmpty(),
                versionCode = info.longVersionCode,
                files = listOf(app.sourceDir) + app.splitSourceDirs.orEmpty(),
            )
        }.getOrNull()

    override fun icon(
        `package`: String,
        px: UShort,
    ): ByteArray? =
        runCatching {
            val size = px.toInt()
            val bitmap = Bitmap.createBitmap(size, size, Bitmap.Config.ARGB_8888)
            packages.getApplicationIcon(`package`).run {
                setBounds(0, 0, size, size)
                draw(Canvas(bitmap))
            }
            ByteArrayOutputStream().also { bitmap.compress(Bitmap.CompressFormat.PNG, 100, it) }.toByteArray()
        }.getOrNull()
}
