package org.andromeda.link

import android.content.Intent
import android.graphics.Color
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.SystemBarStyle
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import kotlinx.coroutines.flow.MutableStateFlow
import org.andromeda.link.presence.StayConnected
import org.andromeda.link.ui.LinkApp
import org.andromeda.link.ui.theme.LinkTheme

class MainActivity : ComponentActivity() {
    /** A pairing URI opened from the desktop's QR code, waiting for the user to confirm it. */
    private val pairingLink = MutableStateFlow<String?>(null)

    /** A desktop whose Stay connected page a reminder opened. */
    private val stayConnectedLink = MutableStateFlow<String?>(null)

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        // No scrim under 3-button navigation: pages run to the bottom edge and float their bottom controls above it.
        enableEdgeToEdge(navigationBarStyle = SystemBarStyle.auto(Color.TRANSPARENT, Color.TRANSPARENT))
        window.isNavigationBarContrastEnforced = false
        pairingLink.value = intent.pairingUri()
        if (savedInstanceState == null) stayConnectedLink.value = intent.stayConnectedDesktop()
        val container = (application as LinkApplication).container
        container.companion.watch(this)
        setContent {
            LinkTheme {
                LinkApp(
                    container,
                    pairingLink,
                    onLinkHandle = { pairingLink.value = null },
                    stayConnectedLink = stayConnectedLink,
                    onStayConnectedHandle = { stayConnectedLink.value = null },
                )
            }
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        intent.pairingUri()?.let { pairingLink.value = it }
        intent.stayConnectedDesktop()?.let { stayConnectedLink.value = it }
    }
}

private fun Intent.stayConnectedDesktop(): String? = getStringExtra(StayConnected.EXTRA_DESKTOP)?.takeIf { action == StayConnected.ACTION }

private fun Intent.pairingUri(): String? = dataString?.takeIf { action == Intent.ACTION_VIEW && it.startsWith("andromeda-link:pair?") }
