package org.andromeda.link.onboarding

import android.Manifest
import android.app.ActivityManager
import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.provider.Settings
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalResources
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import androidx.core.content.ContextCompat
import androidx.core.net.toUri
import androidx.lifecycle.compose.LifecycleResumeEffect
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.viewmodel.compose.viewModel
import org.andromeda.link.AppContainer
import org.andromeda.link.R
import org.andromeda.link.devices.DeviceViewModel
import org.andromeda.link.presence.BondState
import org.andromeda.link.ui.kit.Capsule
import org.andromeda.link.ui.kit.CapsuleKind
import org.andromeda.link.ui.kit.GroupCard
import org.andromeda.link.ui.kit.Icons
import org.andromeda.link.ui.kit.Pill
import org.andromeda.link.ui.kit.Screen
import org.andromeda.link.ui.kit.Separator
import org.andromeda.link.ui.kit.Text
import org.andromeda.link.ui.kit.ValueRow
import org.andromeda.link.ui.rememberGrantRequest
import org.andromeda.link.ui.text
import org.andromeda.link.ui.theme.LinkTheme
import org.andromeda.link.ui.theme.Tok

/**
 * Keeps one desktop connected while the phone is locked: pair it over Bluetooth, let Android keep Link awake for it,
 * and, for phones that stop apps anyway, open Link's battery page to allow background activity. Skipping keeps the
 * desktop on Wi-Fi only and stops the reminders for it.
 */
@Composable
fun StayConnectedScreen(
    container: AppContainer,
    desktopId: String,
    onDone: () -> Unit,
    modifier: Modifier = Modifier,
    device: DeviceViewModel = viewModel(key = "device-$desktopId") { DeviceViewModel(container.repository, container.bonding, desktopId) },
) {
    val state by device.state.collectAsStateWithLifecycle()
    val associated by container.companion.associated.collectAsStateWithLifecycle()
    val context = LocalContext.current
    val resources = LocalResources.current
    val done by rememberUpdatedState(onDone)
    val askBluetooth =
        rememberGrantRequest { granted ->
            device.refreshBond()
            if (granted[Manifest.permission.BLUETOOTH_CONNECT] == true) device.pairBluetooth()
        }
    var background by remember { mutableStateOf(backgroundAllowed(context)) }
    LifecycleResumeEffect(Unit) {
        device.refreshBond()
        background = backgroundAllowed(context)
        onPauseOrDispose {}
    }
    DisposableEffect(desktopId) {
        container.stayConnected.shown(desktopId)
        onDispose { container.stayConnected.shown(null) }
    }
    val unpaired by device.unpaired.collectAsStateWithLifecycle()
    val desktop = state.desktop
    val address = desktop?.bluetoothAddress?.takeIf { desktop.btPairing }
    // A desktop that offers no Bluetooth has nothing to set up here once its session says so.
    LaunchedEffect(unpaired, desktop?.connected, address) {
        if (unpaired || (desktop != null && desktop.connected && address == null)) done()
    }
    if (desktop == null) return
    val bonded = state.bondState == BondState.BONDED
    val companion = container.companion.supported
    val awake = !companion || address?.uppercase() in associated
    val complete = address != null && bonded && awake
    val skip = {
        container.stayConnected.chooseWifiOnly(desktopId)
        done()
    }
    Screen(
        modifier,
        onBack = done,
        toast = state.failure?.text(resources),
        onToastEnd = device::failureShown,
        background = LinkTheme.scheme.solidRegular,
    ) {
        GrantPage(
            Icons.Bt,
            stringResource(R.string.stay_connected_title),
            stringResource(R.string.stay_connected_body, desktop.name),
            emptyList(),
            stringResource(R.string.stay_connected_foot),
            complete,
            steps = {
                GroupCard {
                    val pairing = state.bondState == BondState.BONDING
                    val off = state.bondState == BondState.OFF
                    Step(stringResource(R.string.stay_connected_step_pair), bonded) {
                        if (desktop.connected && !off) {
                            val label = stringResource(if (pairing) R.string.device_bt_pairing else R.string.stay_connected_pair)
                            Pill(label, {
                                when {
                                    state.busy || pairing -> {}
                                    bluetoothAllowed(context) -> device.pairBluetooth()
                                    else -> askBluetooth(arrayOf(Manifest.permission.BLUETOOTH_CONNECT))
                                }
                            })
                        }
                    }
                    when {
                        off -> StepNote(stringResource(R.string.stay_connected_bt_off))
                        !bonded && !desktop.connected -> StepNote(stringResource(R.string.device_bt_away))
                    }
                    if (companion) {
                        Separator()
                        Step(stringResource(R.string.stay_connected_step_awake, desktop.name), awake) {
                            if (bonded && address != null) {
                                Pill(stringResource(R.string.stay_connected_allow), { container.companion.ask(address) })
                            }
                        }
                    }
                    Separator()
                    // Open stays once allowed: the note's Unrestricted is on the same page.
                    ValueRow(stringResource(R.string.stay_connected_step_battery), icon = if (background) Icons.Check else Icons.Alert) {
                        Pill(stringResource(R.string.stay_connected_open), { openBatterySettings(context) })
                    }
                    StepNote(stringResource(R.string.stay_connected_battery_note))
                }
            },
        ) {
            if (complete) {
                Capsule(
                    stringResource(R.string.onboarding_done),
                    {
                        container.stayConnected.chooseBluetooth(desktopId)
                        done()
                    },
                    Modifier.fillMaxWidth(),
                    kind = CapsuleKind.Primary,
                    large = true,
                )
            } else {
                Capsule(stringResource(R.string.stay_connected_skip), skip, Modifier.fillMaxWidth(), large = true)
            }
        }
    }
}

@Composable
private fun StepNote(text: String) {
    Column(
        Modifier.padding(start = Tok.Space.p16.dp, end = Tok.Space.p16.dp, bottom = Tok.Space.p12.dp),
        verticalArrangement = Arrangement.spacedBy(Tok.Space.p8.dp),
    ) {
        Text(text, LinkTheme.phoneType.footnote, color = LinkTheme.scheme.label2)
    }
}

/** The user has not restricted Link in the background: the Allow background usage switch on its battery page. */
private fun backgroundAllowed(context: Context) = context.getSystemService(ActivityManager::class.java)?.isBackgroundRestricted != true

private fun bluetoothAllowed(context: Context) =
    Build.VERSION.SDK_INT < Build.VERSION_CODES.S ||
        ContextCompat.checkSelfPermission(context, Manifest.permission.BLUETOOTH_CONNECT) == PackageManager.PERMISSION_GRANTED

/**
 * Link's own battery page, where Android offers Unrestricted and phone makers put their own switch (OnePlus: Allow
 * background activity); the app info page where a phone has no such page.
 */
private fun openBatterySettings(context: Context) {
    val app = "package:${context.packageName}".toUri()
    val battery =
        try {
            context.startActivity(Intent(ACTION_APP_BATTERY, app).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
            true
        } catch (_: ActivityNotFoundException) {
            false
        } catch (_: SecurityException) {
            false
        }
    if (!battery) context.startActivity(Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, app).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
}

private const val ACTION_APP_BATTERY = "android.settings.VIEW_ADVANCED_POWER_USAGE_DETAIL"
