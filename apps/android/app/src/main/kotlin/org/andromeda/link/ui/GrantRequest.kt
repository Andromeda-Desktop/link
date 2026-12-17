package org.andromeda.link.ui

import android.app.Activity
import android.content.Intent
import android.content.pm.PackageManager
import android.os.SystemClock
import android.provider.Settings
import androidx.activity.compose.LocalActivity
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.core.app.ActivityCompat
import androidx.core.content.ContextCompat
import androidx.core.net.toUri

/**
 * Asks Android for runtime permissions from a tap. Once the user has refused twice Android answers at once without
 * its dialog, so the tap would do nothing; then App info opens instead, the one place they can still be given.
 */
@Composable
fun rememberGrantRequest(onResult: (Map<String, Boolean>) -> Unit = {}): (Array<String>) -> Unit {
    val activity = LocalActivity.current
    val result by rememberUpdatedState(onResult)
    var unexplained by rememberSaveable { mutableStateOf(listOf<String>()) }
    var askedAt by rememberSaveable { mutableLongStateOf(0L) }
    val launcher =
        rememberLauncherForActivityResult(ActivityResultContracts.RequestMultiplePermissions()) { granted ->
            val answeredAtOnce = SystemClock.elapsedRealtime() - askedAt < NO_DIALOG_MS
            val blocked =
                activity != null &&
                    answeredAtOnce &&
                    granted.isNotEmpty() &&
                    granted.values.none { it } &&
                    unexplained.isNotEmpty() &&
                    unexplained.none { ActivityCompat.shouldShowRequestPermissionRationale(activity, it) }
            unexplained = emptyList()
            if (blocked) activity.startActivity(appInfo(activity))
            result(granted)
        }
    return { permissions ->
        if (activity != null) {
            unexplained =
                permissions.filter {
                    ContextCompat.checkSelfPermission(activity, it) != PackageManager.PERMISSION_GRANTED &&
                        !ActivityCompat.shouldShowRequestPermissionRationale(activity, it)
                }
        }
        askedAt = SystemClock.elapsedRealtime()
        launcher.launch(permissions)
    }
}

private fun appInfo(activity: Activity): Intent =
    Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, "package:${activity.packageName}".toUri())

/** A result sooner than this came without a dialog: no one reads and answers one that fast. */
private const val NO_DIALOG_MS = 400L
