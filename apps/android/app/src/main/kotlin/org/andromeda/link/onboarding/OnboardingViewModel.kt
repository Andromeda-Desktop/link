package org.andromeda.link.onboarding

import android.Manifest
import android.annotation.SuppressLint
import android.app.Application
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.PowerManager
import android.provider.Settings
import androidx.core.content.ContextCompat
import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharingStarted
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.stateIn
import kotlinx.coroutines.launch
import org.andromeda.link.clipboard.ClipboardWatcher
import org.andromeda.link.clipboard.LogAccess
import org.andromeda.link.core.data.LinkRepository
import org.andromeda.link.core.data.LocalNetwork
import org.andromeda.link.core.domain.Feature
import org.andromeda.link.core.domain.LinkFailure
import org.andromeda.link.core.domain.linkFailure
import org.andromeda.link.files.PhoneFiles
import org.andromeda.link.notifications.NotificationMirror
import org.andromeda.link.ring.Ringer

/** One grant the app asks for, and how it is given: a Settings page, or runtime permissions. */
enum class Grant {
    LocalNetwork,
    NotificationAccess,
    DoNotDisturb,
    PostNotifications,
    Battery,
    Calls,
    Bluetooth,
    Texts,
    Files,
    AutoClipboard,
}

/** Grants the setup banner does not ask for: automatic clipboard needs a computer once, and texts and files are a choice. */
private val OPTIONAL = setOf(Grant.Texts, Grant.Files, Grant.AutoClipboard)

/** Every grant this Android version has. */
internal val GRANTS = Grant.entries.filter { it != Grant.LocalNetwork || LocalNetwork.permissions.isNotEmpty() }

/** The grants the setup banner asks for, in setup order. */
internal val REQUIRED = GRANTS - OPTIONAL

data class OnboardingState(
    val granted: Set<Grant> = emptySet(),
    val failure: LinkFailure? = null,
) {
    val complete: Boolean get() = missing.isEmpty()

    /** Required grants not given yet, in setup order. */
    val missing: List<Grant> get() = REQUIRED - granted

    val required: Int get() = REQUIRED.size

    /** Optional grants not given yet that Settings offers; automatic clipboard has its own row there. */
    val choices: List<Grant> get() = listOf(Grant.Texts, Grant.Files) - granted
}

/** The permission onboarding: what is granted, rechecked whenever the app returns from Settings or a prompt. */
class OnboardingViewModel(
    private val application: Application,
    private val repository: LinkRepository,
    mirror: NotificationMirror,
    private val ringer: Ringer,
    private val files: PhoneFiles,
) : ViewModel() {
    private val checked = MutableStateFlow(check())
    private val failure = MutableStateFlow<LinkFailure?>(null)

    val state: StateFlow<OnboardingState> =
        combine(checked, mirror.granted, failure) { others, listener, failed ->
            OnboardingState(
                granted = if (listener) others + Grant.NotificationAccess else others - Grant.NotificationAccess,
                failure = failed,
            )
        }.stateIn(viewModelScope, SharingStarted.Eagerly, OnboardingState(checked.value))

    /** Rechecks the grants; files just granted turn on browsing for every paired desktop, as the page promises. */
    fun refresh() {
        val before = checked.value
        checked.value = check()
        if (Grant.Files in checked.value && Grant.Files !in before) enableBrowseForPaired()
    }

    fun failureShown() {
        failure.value = null
    }

    private fun enableBrowseForPaired() {
        viewModelScope.launch {
            for (desktop in repository.desktops.value) {
                repository.setSharing(desktop.id, Feature.Browse, true).exceptionOrNull()?.let {
                    failure.value = it.linkFailure()
                }
            }
        }
    }

    /** The two halves of automatic clipboard, which the page shows apart since only one is given on the phone. */
    fun overlayAllowed(): Boolean = LogAccess.overlayAllowed(application)

    fun logsAllowed(): Boolean = LogAccess.allowed(application)

    /** The one command to run from a computer with the phone plugged in. */
    fun adbCommand(): String = "adb shell pm grant ${application.packageName} android.permission.READ_LOGS"

    /** The runtime permissions a grant asks for; empty for one given in Settings. */
    fun permissions(grant: Grant): Array<String> =
        when (grant) {
            Grant.LocalNetwork -> LocalNetwork.permissions.toTypedArray()
            Grant.PostNotifications ->
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                    arrayOf(Manifest.permission.POST_NOTIFICATIONS)
                } else {
                    emptyArray()
                }
            Grant.Calls -> CALL_PERMISSIONS
            Grant.Texts -> arrayOf(Manifest.permission.READ_SMS, Manifest.permission.SEND_SMS)
            Grant.Files -> PhoneFiles.allFilesPermissions
            Grant.Bluetooth ->
                when {
                    Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU ->
                        arrayOf(Manifest.permission.BLUETOOTH_CONNECT, Manifest.permission.NEARBY_WIFI_DEVICES)
                    Build.VERSION.SDK_INT >= Build.VERSION_CODES.S ->
                        arrayOf(Manifest.permission.BLUETOOTH_CONNECT, Manifest.permission.ACCESS_FINE_LOCATION)
                    // The local-only hotspot needs location before Android 13.
                    else -> arrayOf(Manifest.permission.ACCESS_FINE_LOCATION)
                }
            else -> emptyArray()
        }

    /** The Settings page that gives a grant, for those not asked at runtime. */
    @SuppressLint("BatteryLife")
    fun settings(
        grant: Grant,
        mirrorSettings: Intent,
    ): Intent? =
        when (grant) {
            Grant.NotificationAccess -> mirrorSettings
            Grant.DoNotDisturb -> ringer.dndSettings()
            // Stay connected is a foreground service Android would otherwise stop to save power; the exemption is the
            // documented way for a companion app to keep it, and the page explains it first.
            Grant.Battery -> Intent(Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS, Uri.parse("package:${application.packageName}"))
            Grant.AutoClipboard -> Intent(Settings.ACTION_MANAGE_OVERLAY_PERMISSION, Uri.parse("package:${application.packageName}"))
            Grant.Files -> PhoneFiles.allFilesSettings(application)
            else -> null
        }?.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)

    private fun check(): Set<Grant> =
        buildSet {
            if (LocalNetwork.allowed(application)) add(Grant.LocalNetwork)
            if (ringer.dndGranted()) add(Grant.DoNotDisturb)
            if (permissions(Grant.PostNotifications).all(::held)) add(Grant.PostNotifications)
            if (application.getSystemService(PowerManager::class.java).isIgnoringBatteryOptimizations(application.packageName)) {
                add(Grant.Battery)
            }
            if (CALL_PERMISSIONS.all(::held)) add(Grant.Calls)
            if (permissions(Grant.Bluetooth).all(::held)) add(Grant.Bluetooth)
            if (permissions(Grant.Texts).all(::held)) add(Grant.Texts)
            if (files.allFiles()) add(Grant.Files)
            if (ClipboardWatcher.granted(application)) add(Grant.AutoClipboard)
        }

    private fun held(permission: String) = ContextCompat.checkSelfPermission(application, permission) == PackageManager.PERMISSION_GRANTED

    private companion object {
        val CALL_PERMISSIONS =
            arrayOf(
                Manifest.permission.READ_PHONE_STATE,
                Manifest.permission.READ_CALL_LOG,
                Manifest.permission.READ_CONTACTS,
                Manifest.permission.ANSWER_PHONE_CALLS,
                Manifest.permission.CALL_PHONE,
            )
    }
}
