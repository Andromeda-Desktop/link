package org.andromeda.link.core.domain

data class Desktop(
    val id: String,
    val name: String,
    val link: DesktopLink,
    /** Connected over Bluetooth, since no Wi-Fi path answered. */
    val bluetooth: Boolean = false,
    /** Unix seconds. */
    val lastSeen: Long,
    val sharing: Sharing = Sharing(),
    /** The desktop's Bluetooth adapter, which the phone pairs with so Bluetooth can carry a session. */
    val bluetoothAddress: String? = null,
    /** The desktop confirms that pairing by the code the phone reports, without asking. */
    val btPairing: Boolean = false,
    /** The desktop takes remote input, commands, and pings. */
    val control: Boolean = false,
    /** The desktop disconnected this phone and refuses it until the user connects it there. */
    val paused: Boolean = false,
) {
    val connected: Boolean get() = link == DesktopLink.Live
}

/** Reconnecting: a session is open but the desktop's heartbeats are late. */
enum class DesktopLink { Live, Reconnecting, Offline }

/** This phone's switches for one desktop; all but browsing, the screen, messages, the microphone, webcam and apps on after pairing. */
data class Sharing(
    val clipboard: Boolean = true,
    val files: Boolean = true,
    val notifications: Boolean = true,
    val media: Boolean = true,
    val ring: Boolean = true,
    val calls: Boolean = true,
    val browse: Boolean = false,
    val screen: Boolean = false,
    val messages: Boolean = false,
    val speaker: Boolean = true,
    val mic: Boolean = false,
    val webcam: Boolean = false,
    val apps: Boolean = false,
) {
    fun allows(feature: Feature): Boolean =
        when (feature) {
            Feature.Clipboard -> clipboard
            Feature.Files -> files
            Feature.Notifications -> notifications
            Feature.Media -> media
            Feature.Ring -> ring
            Feature.Calls -> calls
            Feature.Browse -> browse
            Feature.Screen -> screen
            Feature.Messages -> messages
            Feature.Speaker -> speaker
            Feature.Mic -> mic
            Feature.Webcam -> webcam
            Feature.Apps -> apps
        }
}

enum class Feature { Clipboard, Files, Notifications, Media, Ring, Calls, Browse, Screen, Messages, Speaker, Mic, Webcam, Apps }

/** A desktop asks to turn on [feature] (`"browse"` or `"apps"`). */
data class SharingAsk(
    val desktopId: String,
    val feature: String,
)
