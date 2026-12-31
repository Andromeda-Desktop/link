package org.andromeda.link.core.data

import android.Manifest
import android.content.Context
import android.content.pm.PackageManager
import android.os.Build

/**
 * From Android 17 an app reaches devices on the network the phone is on only with a permission of its own. Without it
 * Android drops the packets: a connection times out like one to a desktop that is off. Tailscale is not affected.
 */
object LocalNetwork {
    /** Empty where Android has no such permission. */
    val permissions: List<String> =
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.CINNAMON_BUN) listOf(Manifest.permission.ACCESS_LOCAL_NETWORK) else emptyList()

    fun allowed(context: Context): Boolean = permissions.all { context.checkSelfPermission(it) == PackageManager.PERMISSION_GRANTED }
}
