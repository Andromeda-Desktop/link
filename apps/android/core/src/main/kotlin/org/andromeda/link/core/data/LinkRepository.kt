package org.andromeda.link.core.data

import android.content.Context
import android.net.Uri
import android.net.wifi.WifiManager
import android.os.ParcelFileDescriptor
import android.os.SystemClock
import android.util.Log
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.async
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asSharedFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.flow.updateAndGet
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import org.andromeda.link.core.domain.AudioUnits
import org.andromeda.link.core.domain.CallAction
import org.andromeda.link.core.domain.CallState
import org.andromeda.link.core.domain.CameraCommand
import org.andromeda.link.core.domain.ClipPart
import org.andromeda.link.core.domain.Desktop
import org.andromeda.link.core.domain.DesktopCommand
import org.andromeda.link.core.domain.DesktopLink
import org.andromeda.link.core.domain.DesktopPlayer
import org.andromeda.link.core.domain.DesktopStatus
import org.andromeda.link.core.domain.DesktopVolume
import org.andromeda.link.core.domain.Feature
import org.andromeda.link.core.domain.IncomingClip
import org.andromeda.link.core.domain.IncomingPing
import org.andromeda.link.core.domain.IncomingShare
import org.andromeda.link.core.domain.IncomingSystemCommand
import org.andromeda.link.core.domain.LinkFailure
import org.andromeda.link.core.domain.LinkFailureException
import org.andromeda.link.core.domain.MediaCommandKind
import org.andromeda.link.core.domain.MediaPlayer
import org.andromeda.link.core.domain.MicCommand
import org.andromeda.link.core.domain.MirrorAction
import org.andromeda.link.core.domain.MirrorCommand
import org.andromeda.link.core.domain.MirrorStream
import org.andromeda.link.core.domain.NotificationCommand
import org.andromeda.link.core.domain.OfferedFile
import org.andromeda.link.core.domain.PhoneControls
import org.andromeda.link.core.domain.PhoneMediaCommand
import org.andromeda.link.core.domain.PhoneNotification
import org.andromeda.link.core.domain.PlaybackState
import org.andromeda.link.core.domain.PointerButton
import org.andromeda.link.core.domain.RecentClip
import org.andromeda.link.core.domain.RemoteEvent
import org.andromeda.link.core.domain.RemoteInput
import org.andromeda.link.core.domain.RemoteScreens
import org.andromeda.link.core.domain.RemoteSource
import org.andromeda.link.core.domain.RemoteUnit
import org.andromeda.link.core.domain.RemoteVideo
import org.andromeda.link.core.domain.SavedFile
import org.andromeda.link.core.domain.ScreenShape
import org.andromeda.link.core.domain.ShareDelivery
import org.andromeda.link.core.domain.ShareKind
import org.andromeda.link.core.domain.Sharing
import org.andromeda.link.core.domain.SharingAsk
import org.andromeda.link.core.domain.SoundCommand
import org.andromeda.link.core.domain.SpeakerStream
import org.andromeda.link.core.domain.TermSend
import org.andromeda.link.core.domain.TerminalEvent
import org.andromeda.link.core.domain.Terminals
import org.andromeda.link.core.domain.TransferEvent
import org.andromeda.link.core.domain.TransferRecord
import org.andromeda.link.core.domain.VideoCodec
import org.andromeda.link.ffi.BrowseRoot
import org.andromeda.link.ffi.ClipType
import org.andromeda.link.ffi.InputAction
import org.andromeda.link.ffi.InputButton
import org.andromeda.link.ffi.InputEvent
import org.andromeda.link.ffi.InputKey
import org.andromeda.link.ffi.LinkClient
import org.andromeda.link.ffi.LinkEvent
import org.andromeda.link.ffi.LinkException
import org.andromeda.link.ffi.MirrorCodec
import org.andromeda.link.ffi.MirrorSession
import org.andromeda.link.ffi.OutgoingFile
import org.andromeda.link.ffi.PhoneApps
import org.andromeda.link.ffi.PhoneCamera
import org.andromeda.link.ffi.PhoneLibrary
import org.andromeda.link.ffi.PhoneMessages
import org.andromeda.link.ffi.PhoneMulticast
import org.andromeda.link.ffi.PhoneStorage
import org.andromeda.link.ffi.PixelRect
import org.andromeda.link.ffi.PixelShape
import org.andromeda.link.ffi.RemoteView
import org.andromeda.link.ffi.generateIdentity
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.IOException
import org.andromeda.link.ffi.CallAction as FfiCallAction
import org.andromeda.link.ffi.CallState as FfiCallState
import org.andromeda.link.ffi.Desktop as FfiDesktop
import org.andromeda.link.ffi.DesktopLink as FfiDesktopLink
import org.andromeda.link.ffi.Feature as FfiFeature
import org.andromeda.link.ffi.MediaCommandKind as FfiCommand
import org.andromeda.link.ffi.MediaPlayer as FfiPlayer
import org.andromeda.link.ffi.MirrorAction as FfiMirrorAction
import org.andromeda.link.ffi.NotificationButton as FfiNotificationButton
import org.andromeda.link.ffi.PhoneNotification as FfiPhoneNotification
import org.andromeda.link.ffi.PlaybackState as FfiState
import org.andromeda.link.ffi.ShareKind as FfiShareKind
import org.andromeda.link.ffi.ShareSent as FfiShareSent
import org.andromeda.link.ffi.TouchContact as FfiTouchContact

/**
 * The phone side of Link over the Rust core. Every operation returns a [Result] whose failure is a
 * [LinkFailureException]; nothing throws into the UI. [desktops] follows the core's events, so its connected flags
 * are live.
 */
class LinkRepository(
    private val context: Context,
    private val deviceName: String,
) : RemoteScreens,
    Terminals {
    /** Lives as long as the process: it reads the core's events for every screen and service. */
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
    private val clientLock = Mutex()

    @Volatile
    private var client: LinkClient? = null
    private val presenceLock = Mutex()
    private var present = false
    private val multicast = WifiMulticast(context.applicationContext, scope)
    private val _desktops = MutableStateFlow<List<Desktop>>(emptyList())

    private val pausedPrefs = context.getSharedPreferences("paused-desktops", Context.MODE_PRIVATE)

    /** Desktops that refused this phone as paused, until one connects; kept across restarts. */
    private val pausedIds = MutableStateFlow(pausedPrefs.getStringSet(PAUSED_KEY, emptySet()).orEmpty().toSet())
    private val _incoming = MutableSharedFlow<IncomingShare>(extraBufferCapacity = INCOMING_BUFFER)
    private val _transfers = MutableSharedFlow<TransferEvent>(extraBufferCapacity = INCOMING_BUFFER)
    private val downloads = Downloads(context)
    private val running = ActiveTransfers()
    private val activityStore = ActivityStore(context.filesDir.resolve("activity.json"))

    /** One writer at a time, in update order. */
    private val activityWriter = Dispatchers.IO.limitedParallelism(1)
    private val _transferActivity = MutableStateFlow(activityStore.load())
    private val _clips = MutableSharedFlow<IncomingClip>(extraBufferCapacity = INCOMING_BUFFER)
    private val _connections = MutableSharedFlow<String>(extraBufferCapacity = INCOMING_BUFFER)
    private val _notificationCommands = MutableSharedFlow<NotificationCommand>(extraBufferCapacity = INCOMING_BUFFER)
    private val _mediaCommands = MutableSharedFlow<PhoneMediaCommand>(extraBufferCapacity = INCOMING_BUFFER)
    private val _desktopPlayers = MutableStateFlow<List<DesktopPlayer>>(emptyList())
    private val _ringRequests = MutableSharedFlow<Pair<String, Boolean>>(extraBufferCapacity = INCOMING_BUFFER)
    private val _ringingDesktops = MutableStateFlow<Set<String>>(emptySet())
    private val _callActions = MutableSharedFlow<CallAction>(extraBufferCapacity = INCOMING_BUFFER)
    private val _mirrorCommands = MutableSharedFlow<MirrorCommand>(extraBufferCapacity = MIRROR_BUFFER)
    private val _mirrorBlocked = MutableSharedFlow<String>(extraBufferCapacity = INCOMING_BUFFER)
    private val _sharingAsks = MutableSharedFlow<SharingAsk>(extraBufferCapacity = INCOMING_BUFFER)
    private val _remote = MutableSharedFlow<RemoteEvent>(extraBufferCapacity = MIRROR_BUFFER)
    private val _speaker = MutableSharedFlow<SpeakerStream>(extraBufferCapacity = MIRROR_BUFFER)
    private val _terminal = MutableSharedFlow<TerminalEvent>(extraBufferCapacity = MIRROR_BUFFER)
    private val _mic = MutableSharedFlow<MicCommand>(extraBufferCapacity = MIRROR_BUFFER)
    private val _camera = MutableSharedFlow<CameraCommand>(extraBufferCapacity = MIRROR_BUFFER)
    private val _sound = MutableSharedFlow<SoundCommand>(extraBufferCapacity = MIRROR_BUFFER)
    private val _commands = MutableStateFlow<Map<String, List<DesktopCommand>>>(emptyMap())
    private val _capabilities = MutableStateFlow<Map<String, Set<String>>>(emptyMap())
    private val _desktopVolumes = MutableStateFlow<Map<String, DesktopVolume>>(emptyMap())
    private val _desktopStatuses = MutableStateFlow<Map<String, DesktopStatus>>(emptyMap())
    private val _recentClips = MutableStateFlow<List<RecentClip>>(emptyList())
    private val _pings = MutableSharedFlow<IncomingPing>(extraBufferCapacity = INCOMING_BUFFER)
    private val _systemCommands = MutableSharedFlow<IncomingSystemCommand>(extraBufferCapacity = INCOMING_BUFFER)

    val desktops: StateFlow<List<Desktop>> = _desktops.asStateFlow()
    private val _desktopsLoaded = MutableStateFlow(false)

    /** False until the first desktop list arrives: only then does an empty [desktops] mean none is paired. */
    val desktopsLoaded: StateFlow<Boolean> = _desktopsLoaded.asStateFlow()

    /** Shares desktops sent, as they arrive. */
    val incoming: SharedFlow<IncomingShare> = _incoming.asSharedFlow()

    /** Offers, progress, and results of file transfers in both directions. */
    val transfers: SharedFlow<TransferEvent> = _transfers.asSharedFlow()

    /** Desktop clipboards, as they change. */
    val clips: SharedFlow<IncomingClip> = _clips.asSharedFlow()

    /** The latest clips sent or received in this app process, newest first. */
    val recentClips: StateFlow<List<RecentClip>> = _recentClips.asStateFlow()

    /**
     * The battery (percent) and network (wifi, cellular, ethernet, none, or other) desktops show; [signal] is cellular
     * bars, 0 to 4, or null without service; [storage] is free and total bytes of shared storage.
     */
    suspend fun setStatus(
        battery: Int,
        charging: Boolean,
        network: String,
        signal: Int?,
        notificationsOff: Boolean,
        controls: PhoneControls,
        storage: Pair<Long, Long>?,
    ): Result<Unit> =
        call {
            val ffiControls =
                org.andromeda.link.ffi.PhoneControls(
                    controls.mediaVolume?.coerceIn(0, 100)?.toUByte(),
                    controls.ringer,
                    controls.dnd,
                    controls.locked,
                    controls.wifi,
                    controls.bluetooth,
                    controls.torch,
                )
            it.setStatus(
                battery.coerceIn(0, 100).toUByte(),
                charging,
                network,
                signal?.coerceIn(0, 4)?.toUByte(),
                notificationsOff,
                ffiControls,
                storage?.let { (free, total) -> PhoneStorage(free.toULong(), total.toULong()) },
            )
        }

    /**
     * Offers this phone's clip to every connected desktop, or to the next one that connects, and returns how many got
     * it now. URIs are snapshotted while Android's temporary read grant is valid, including providers backed by pipes.
     */
    suspend fun offerClip(parts: List<ClipPart>): Result<Int> =
        withContext(Dispatchers.IO) {
            val snapshots = mutableListOf<File>()
            try {
                val types =
                    parts.map { part ->
                        when (part) {
                            is ClipPart.Text -> ClipType(part.mime, part.text, null)
                            is ClipPart.Content -> {
                                val file = File.createTempFile("clipboard-", ".bin", context.cacheDir).also(snapshots::add)
                                snapshot(part.uri, file)
                                ClipType(part.mime, null, file.absolutePath)
                            }
                        }
                    }
                call { it.offerClip(types).toInt() }.onSuccess { taken ->
                    if (taken > 0) addRecentClip(RecentClip(null, false, parts.filterIsInstance<ClipPart.Text>().firstOrNull()?.text))
                }
            } catch (error: IOException) {
                Result.failure(LinkFailureException(LinkFailure.Rejected(error.message.orEmpty())))
            } catch (error: SecurityException) {
                Result.failure(LinkFailureException(LinkFailure.Rejected(error.message.orEmpty())))
            } finally {
                snapshots.forEach { if (!it.delete()) Log.w("link", "Could not remove the clipboard snapshot") }
            }
        }

    private fun snapshot(
        uri: Uri,
        snapshot: File,
    ) {
        val input = context.contentResolver.openInputStream(uri) ?: throw IOException("The clipboard URI cannot be opened")
        input.use {
            snapshot.outputStream().use { output ->
                val buffer = ByteArray(256 * 1024)
                var size = 0L
                while (true) {
                    val read = it.read(buffer)
                    if (read < 0) break
                    size += read
                    if (size > MAX_CLIP_SIZE) throw IOException("The clipboard exceeds 64 MiB")
                    output.write(buffer, 0, read)
                }
            }
        }
    }

    /** Pulls a text type of a desktop's clip, or null when the pull fails or it is over [limit] bytes. */
    suspend fun pullClipText(
        desktopId: String,
        clipId: Long,
        mime: String,
        limit: Int,
    ): String? =
        coroutineScope {
            val (read, write) = ParcelFileDescriptor.createPipe()
            val pulled = async { pullClip(desktopId, clipId, mime, write.detachFd()) }
            val bytes =
                withContext(Dispatchers.IO) {
                    ParcelFileDescriptor.AutoCloseInputStream(read).use { input ->
                        val bytes = ByteArrayOutputStream()
                        val buffer = ByteArray(8 * 1024)
                        while (bytes.size() <= limit) {
                            val count = input.read(buffer)
                            if (count < 0) break
                            bytes.write(buffer, 0, count)
                        }
                        bytes.toByteArray()
                    }
                }
            bytes.takeIf { pulled.await().isSuccess && it.size <= limit }?.decodeToString()
        }

    /** Writes one type of a desktop's clipboard into [fd], which the core takes over. */
    suspend fun pullClip(
        desktopId: String,
        clipId: Long,
        mime: String,
        fd: Int,
    ): Result<Long> = call { it.pullClip(desktopId, clipId.toULong(), mime, fd).toLong() }

    /** Transfers sent or accepted here that have not finished. */
    val activeTransfers: StateFlow<Set<String>> = running.ids

    /** The latest 30 transfers observed during this app process, newest first. */
    val transferActivity: StateFlow<List<TransferRecord>> = _transferActivity.asStateFlow()

    /** The id of each desktop as a session to it opens. */
    val connections: SharedFlow<String> = _connections.asSharedFlow()

    /** Actions and dismissals desktops ask of mirrored notifications. */
    val notificationCommands: SharedFlow<NotificationCommand> = _notificationCommands.asSharedFlow()

    /** Commands desktops send this phone's player. */
    val mediaCommands: SharedFlow<PhoneMediaCommand> = _mediaCommands.asSharedFlow()

    /** Every connected desktop's players; a desktop's go when its session ends. */
    val desktopPlayers: StateFlow<List<DesktopPlayer>> = _desktopPlayers.asStateFlow()

    /** Requests, input, and stops from desktops mirroring this phone's screen. */
    val mirrorCommands: SharedFlow<MirrorCommand> = _mirrorCommands.asSharedFlow()

    /** Desktops that asked to mirror while their Screen switch is off, by id. */
    val mirrorBlocked: SharedFlow<String> = _mirrorBlocked.asSharedFlow()

    /** Desktops asking to turn on a sharing switch on this phone. */
    val sharingAsks: SharedFlow<SharingAsk> = _sharingAsks.asSharedFlow()

    /** Turns [desktopId]'s Screen switch on, then answers its waiting request as if the switch had been on. */
    suspend fun allowMirror(desktopId: String): Result<Unit> =
        setSharing(desktopId, Feature.Screen, true).onSuccess { _mirrorCommands.emit(MirrorCommand.Requested(desktopId)) }

    /**
     * Tells the desktop that asked the video's size and opens the stream to it, in the desktop's best codec of
     * [encoders] (what this phone encodes in hardware besides H.264), else H.264: see [MirrorStream.codec].
     */
    suspend fun startMirror(
        desktopId: String,
        width: Int,
        height: Int,
        encoders: List<VideoCodec>,
    ): Result<MirrorStream> =
        call {
            FfiMirror(it.startMirror(desktopId, width.toUInt(), height.toUInt(), encoders.map(VideoCodec::toFfi)))
        }

    /** Tells the mirroring desktop the screen's corners and cutouts, so it can draw the phone's edge. */
    suspend fun sendScreenShape(
        desktopId: String,
        shape: ScreenShape,
    ): Result<Unit> =
        call {
            it.sendScreenShape(
                desktopId,
                PixelShape(
                    shape.width.toUInt(),
                    shape.height.toUInt(),
                    shape.corners.map(Int::toUInt),
                    shape.cutouts.map { rect ->
                        PixelRect(rect.left.toUInt(), rect.top.toUInt(), rect.width().toUInt(), rect.height().toUInt())
                    },
                ),
            )
        }

    /** Ends mirroring, or refuses a request, with why. */
    suspend fun stopMirror(
        desktopId: String,
        reason: String?,
    ): Result<Unit> = call { it.stopMirror(desktopId, reason) }

    override val remote: SharedFlow<RemoteEvent> = _remote.asSharedFlow()

    /** Desktops' sound for this phone's speaker, one stream at a time per desktop. */
    val speaker: SharedFlow<SpeakerStream> = _speaker.asSharedFlow()

    /** Desktops' microphone requests and ends; the core passes only those of desktops whose Mic switch is on. */
    val mic: SharedFlow<MicCommand> = _mic.asSharedFlow()

    /** Opens the microphone's stream to [desktopId]: 48 kHz mono through [MirrorStream.audio]. */
    suspend fun startMic(desktopId: String): Result<MirrorStream> = call { FfiMirror(it.startMic(desktopId)) }

    /** Tells [desktopId] the microphone ended, or that the user did not start it. */
    suspend fun stopMic(desktopId: String): Result<Unit> = call { it.stopMic(desktopId) }

    /** Desktops' webcam requests, ends and keyframe asks; the core passes only those of desktops whose Webcam switch is on. */
    val camera: SharedFlow<CameraCommand> = _camera.asSharedFlow()

    /** Tells [desktopId] the webcam's size and opens its video stream, in a codec picked as in [startMirror]. */
    suspend fun startCamera(
        desktopId: String,
        width: Int,
        height: Int,
        encoders: List<VideoCodec>,
    ): Result<MirrorStream> =
        call {
            FfiMirror(it.startCamera(desktopId, width.toUInt(), height.toUInt(), encoders.map(VideoCodec::toFfi)))
        }

    /** Tells [desktopId] the webcam ended, or why it did not start. */
    suspend fun stopCamera(
        desktopId: String,
        reason: String?,
    ): Result<Unit> = call { it.stopCamera(desktopId, reason) }

    /** Desktops' requests for the phone's sound without its screen; only those whose Screen switch is on. */
    val sound: SharedFlow<SoundCommand> = _sound.asSharedFlow()

    /** Opens the phone's media sound stream to [desktopId]: 48 kHz stereo through [MirrorStream.audio]. */
    suspend fun startSound(desktopId: String): Result<MirrorStream> = call { FfiMirror(it.startSound(desktopId)) }

    /** Tells [desktopId] the phone's sound ended, or that its capture was not allowed. */
    suspend fun stopSound(desktopId: String): Result<Unit> = call { it.stopSound(desktopId) }

    override suspend fun startRemote(
        desktopId: String,
        source: Int?,
    ): Result<Unit> = call { it.startRemote(desktopId, source?.toUInt()) }

    override suspend fun stopRemote(desktopId: String): Result<Unit> = call { it.stopRemote(desktopId) }

    override val terminal: SharedFlow<TerminalEvent> = _terminal.asSharedFlow()

    override suspend fun termSend(
        desktopId: String,
        send: TermSend,
    ): Result<Unit> = call { it.termSend(desktopId, send.ffi()) }

    /** What each desktop lets this phone run there, by desktop id. */
    val commands: StateFlow<Map<String, List<DesktopCommand>>> = _commands.asStateFlow()

    /** What each desktop's session can do now, by desktop id; absent for desktops that do not report it. */
    val capabilities: StateFlow<Map<String, Set<String>>> = _capabilities.asStateFlow()

    /** Each desktop's output volume, once its link-session reported it. */
    val desktopVolumes: StateFlow<Map<String, DesktopVolume>> = _desktopVolumes.asStateFlow()

    /** Each desktop's battery, brightness, lock and Do Not Disturb, once its link-session reported them. */
    val desktopStatuses: StateFlow<Map<String, DesktopStatus>> = _desktopStatuses.asStateFlow()

    val pings: SharedFlow<IncomingPing> = _pings.asSharedFlow()

    /** Commands from desktops that granted this phone "Control system"; each wants a [systemResult]. */
    val systemCommands: SharedFlow<IncomingSystemCommand> = _systemCommands.asSharedFlow()

    /** Answers a desktop's command [id]; [error], for the desktop's user, is null when it was done. */
    suspend fun systemResult(
        desktopId: String,
        id: ULong,
        error: String?,
    ): Result<Unit> = call { it.systemResult(desktopId, id, error) }

    /** Connects first if needed. */
    suspend fun sendInput(
        desktopId: String,
        input: RemoteInput,
    ): Result<Unit> = call { it.sendInput(desktopId, input.toFfi()) }

    /** Non-blocking fast path when already connected; returns false if disconnected or full. */
    fun postInput(
        desktopId: String,
        input: RemoteInput,
    ): Boolean = client?.postInput(desktopId, input.toFfi()) == true

    suspend fun setPresenting(
        desktopId: String,
        on: Boolean,
    ): Result<Unit> = call { it.setPresenting(desktopId, on) }

    suspend fun runCommand(
        desktopId: String,
        commandId: String,
    ): Result<Unit> = call { it.runCommand(desktopId, commandId) }

    suspend fun ping(desktopId: String): Result<Unit> = call { it.ping(desktopId, null) }

    /** A desktop asks this phone to ring (true) or stop, as (desktop id, on). */
    val ringRequests: SharedFlow<Pair<String, Boolean>> = _ringRequests.asSharedFlow()

    /** Desktops ringing because this phone asked, as they report it. */
    val ringingDesktops: StateFlow<Set<String>> = _ringingDesktops.asStateFlow()

    /** What desktops ask of a ringing call. */
    val callActions: SharedFlow<CallAction> = _callActions.asSharedFlow()

    /** Tells connected desktops that take calls; `number` and `name` only when known. */
    suspend fun reportCall(
        state: CallState,
        number: String?,
        name: String?,
        app: String?,
    ): Result<Int> =
        call {
            val ffiState =
                when (state) {
                    CallState.Ringing -> FfiCallState.RINGING
                    CallState.Active -> FfiCallState.ACTIVE
                    CallState.Idle -> FfiCallState.IDLE
                }
            it.reportCall(ffiState, number, name, app).toInt()
        }

    /**
     * Connects first if needed. Without [passkey] the desktop starts accepting the pairing connection; with it, it
     * confirms that code.
     */
    suspend fun reportBtPairing(
        desktopId: String,
        passkey: Int?,
    ): Result<Unit> = call { it.reportBtPairing(desktopId, passkey?.toUInt()) }

    suspend fun ringDesktop(
        desktopId: String,
        on: Boolean,
    ): Result<Unit> = call { it.ringDesktop(desktopId, on) }

    /** Tells connected desktops that may ring this phone whether it rings. */
    suspend fun reportRinging(on: Boolean): Result<Int> = call { it.reportRinging(on).toInt() }

    /** Succeeds with how many connected desktops took it. */
    suspend fun publishPlayer(player: MediaPlayer): Result<Int> = call { it.publishPlayer(player.toFfi()).toInt() }

    suspend fun playerGone(player: String): Result<Int> = call { it.playerGone(player).toInt() }

    /** Connects first if needed. */
    suspend fun mediaCommand(
        desktopId: String,
        player: String,
        command: MediaCommandKind,
        value: Long? = null,
    ): Result<Unit> = call { it.mediaCommand(desktopId, player, command.toFfi(), value?.toULong()) }

    /** Sets the desktop's output volume, in percent; needs the desktop's system grant. */
    suspend fun setDesktopVolume(
        desktopId: String,
        percent: Int,
    ): Result<Unit> = call { it.setDesktopVolume(desktopId, percent.coerceIn(0, 100).toUByte()) }

    suspend fun setDesktopMuted(
        desktopId: String,
        muted: Boolean,
    ): Result<Unit> = call { it.setDesktopMuted(desktopId, muted) }

    /** The system commands below need the desktop's system grant, the "control" capability. */
    suspend fun setDesktopBrightness(
        desktopId: String,
        percent: Int,
    ): Result<Unit> = call { it.setDesktopBrightness(desktopId, percent.coerceIn(0, 100).toUByte()) }

    suspend fun setDesktopDnd(
        desktopId: String,
        on: Boolean,
    ): Result<Unit> = call { it.setDesktopDnd(desktopId, on) }

    suspend fun lockDesktop(desktopId: String): Result<Unit> = call { it.lockDesktop(desktopId) }

    suspend fun suspendDesktop(desktopId: String): Result<Unit> = call { it.suspendDesktop(desktopId) }

    suspend fun turnDesktopScreenOff(desktopId: String): Result<Unit> = call { it.turnDesktopScreenOff(desktopId) }

    suspend fun turnDesktopScreenOn(desktopId: String): Result<Unit> = call { it.turnDesktopScreenOn(desktopId) }

    /** Succeeds with how many connected desktops took it; none are dialled. */
    suspend fun postNotification(notification: PhoneNotification): Result<Int> =
        call {
            it.postNotification(notification.toFfi()).toInt()
        }

    suspend fun removeNotification(id: String): Result<Int> = call { it.removeNotification(id).toInt() }

    /** Every notification the phone shows; desktops get only what changed, now and on each connect. */
    suspend fun syncNotifications(notifications: List<PhoneNotification>): Result<Unit> =
        call { it.syncNotifications(notifications.map { n -> n.toFfi() }) }

    suspend fun setSharing(
        desktopId: String,
        feature: Feature,
        on: Boolean,
    ): Result<Unit> = callAndRefresh { it.setSharing(desktopId, feature.toFfi(), on) }

    suspend fun answerSharing(
        desktopId: String,
        feature: String,
        allowed: Boolean,
    ): Result<Unit> = callAndRefresh { it.answerSharing(desktopId, feature, allowed) }

    /** The folders a desktop with this phone's browse switch on sees, by name; empty without All files access. */
    suspend fun setBrowseRoots(
        roots: Map<String, String>,
        library: PhoneLibrary?,
        apps: PhoneApps?,
    ): Result<Unit> = call { it.setBrowseRoots(roots.map { (name, path) -> BrowseRoot(name, path) }, library, apps) }

    suspend fun setMessages(messages: PhoneMessages?): Result<Unit> = call { it.setMessages(messages) }

    suspend fun setCamera(camera: PhoneCamera?): Result<Unit> = call { it.setCamera(camera) }

    suspend fun contactsChanged(): Result<Unit> = call { it.contactsChanged() }

    suspend fun textsChanged(): Result<Unit> = call { it.textsChanged() }

    suspend fun callsChanged(): Result<Unit> = call { it.callsChanged() }

    suspend fun refresh(): Result<Unit> =
        call { client ->
            _desktops.value = client.desktops().map { it.toDomain().copy(paused = it.id in pausedIds.value) }
            _desktopsLoaded.value = true
        }

    suspend fun pairUri(uri: String): Result<Desktop> = callAndRefresh { it.pairUri(uri).toDomain() }

    /** Finds the pairing desktop by mDNS or Bluetooth LE. */
    suspend fun pairCode(code: String): Result<Desktop> = callAndRefresh { it.pairCode(code, emptyList()).toDomain() }

    suspend fun connect(id: String): Result<Unit> = callAndRefresh { it.connect(id) }

    /** Succeeds with whether the desktop was told; it is forgotten on this phone either way. */
    suspend fun unpair(id: String): Result<Boolean> = callAndRefresh { it.unpair(id) }

    /** Connects first if needed; succeeds once the desktop acknowledged the share, or once it waits in the outbox. */
    suspend fun share(
        desktopId: String,
        kind: ShareKind,
        text: String,
    ): Result<ShareDelivery> =
        call { it.share(desktopId, kind.toFfi(), text) }.map {
            when (it) {
                FfiShareSent.DELIVERED -> ShareDelivery.Delivered
                FfiShareSent.QUEUED -> ShareDelivery.Queued
            }
        }

    /**
     * Offers the files behind content URIs; succeeds with the transfer id once the offer is on its way. A URI that is
     * not a regular file (a pipe from some providers) fails the whole send.
     */
    suspend fun sendFiles(
        desktopId: String,
        uris: List<String>,
    ): Result<String> {
        val opened = mutableListOf<Downloads.Opened>()
        val failure =
            withContext(Dispatchers.IO) {
                runCatching { uris.forEach { opened += downloads.open(Uri.parse(it)) } }.exceptionOrNull()
            }
        if (failure != null) {
            opened.forEach { ParcelFileDescriptor.adoptFd(it.fd).close() }
            return Result.failure(LinkFailureException(LinkFailure.Rejected(failure.message.orEmpty())))
        }
        val files = opened.map { OutgoingFile(it.fd, it.name, it.size.toULong(), it.mime) }
        return call { it.sendFiles(desktopId, files) }.onSuccess { id ->
            running.started(id)
            updateTransfer(id) { existing ->
                (existing ?: TransferRecord(id)).copy(
                    desktopName = nameOf(desktopId),
                    incoming = false,
                    files = opened.zip(uris) { file, uri -> OfferedFile(file.name, file.size, uri) },
                    total = opened.sumOf { it.size },
                )
            }
        }
    }

    suspend fun acceptTransfer(transferId: String): Result<Boolean> =
        call { it.acceptTransfer(transferId) }
            .onSuccess { accepted ->
                if (accepted) {
                    running.started(transferId)
                    updateTransfer(transferId) { existing ->
                        val record = existing ?: TransferRecord(transferId)
                        if (record.status == "offered") record.copy(status = "transferring") else record
                    }
                }
            }

    suspend fun declineTransfer(transferId: String): Result<Boolean> = call { it.declineTransfer(transferId) }

    suspend fun cancelTransfer(transferId: String): Result<Boolean> = call { it.cancelTransfer(transferId) }

    /** While present, every paired desktop stays connected and is redialled when it drops. */
    suspend fun setPresent(present: Boolean): Result<Unit> =
        presenceLock.withLock {
            if (present == this.present) return@withLock Result.success(Unit)
            // Recorded only once the core took it; a failed call left the next same request as a no-op that never retried.
            call { it.setPresent(present) }
                .onSuccess { this.present = present }
        }

    /** A nearby network nothing uses stays up longer while the screen is on. */
    suspend fun setScreenOn(on: Boolean): Result<Unit> = call { it.setScreenOn(on) }

    /** A paired desktop's Bluetooth LE advertisement appeared; its session redials at once. */
    suspend fun desktopAppeared(address: String): Result<Unit> = call { it.desktopAppeared(address) }

    private suspend fun <T> callAndRefresh(block: suspend (LinkClient) -> T): Result<T> {
        val result = call(block)
        refresh()
        return result
    }

    private suspend fun <T> call(block: suspend (LinkClient) -> T): Result<T> =
        try {
            Result.success(block(client()))
        } catch (error: LinkException) {
            val blocked = error is LinkException.Unreachable && !LocalNetwork.allowed(context)
            Result.failure(LinkFailureException(if (blocked) LinkFailure.LocalNetworkBlocked else error.toFailure()))
        }

    private suspend fun client(): LinkClient =
        clientLock.withLock {
            client ?: withContext(Dispatchers.IO) {
                val identity = IdentityStore(context.filesDir.resolve("identity.bin")).loadOrCreate(::generateIdentity)
                val incoming = context.noBackupFilesDir.resolve("incoming").apply { mkdirs() }
                LinkClient(
                    identity,
                    context.filesDir.resolve("devices.json").absolutePath,
                    deviceName,
                    incoming.absolutePath,
                    RfcommLink(context),
                    LocalHotspot(context),
                    // Android keeps a group after the process that formed it dies, and this one cannot idle it out.
                    WifiDirectGroup(context).also(WifiDirectGroup::stop),
                    multicast,
                )
            }.also {
                client = it
                scope.launch { follow(it) }
            }
        }

    private suspend fun follow(client: LinkClient) {
        // A process Android started in the background shows no screen that would ask for the list.
        refresh()
        while (true) {
            val event = client.nextEvent() ?: return
            val started = SystemClock.elapsedRealtime()
            when (event) {
                is LinkEvent.Paused -> {
                    setPaused(event.desktopId, true)
                    _desktops.update { list -> list.map { if (it.id == event.desktopId) it.copy(paused = true) else it } }
                }
                is LinkEvent.Connected -> {
                    setPaused(event.desktopId, false)
                    _mirrorCommands.emit(MirrorCommand.SessionOver(event.desktopId))
                    // The desktop list, not the event, says whether it came over Bluetooth.
                    refresh()
                    _connections.emit(event.desktopId)
                }
                is LinkEvent.Link -> setLink(event.desktopId, if (event.live) DesktopLink.Live else DesktopLink.Reconnecting)
                is LinkEvent.Disconnected -> {
                    setLink(event.desktopId, DesktopLink.Offline)
                    _mirrorCommands.emit(MirrorCommand.SessionOver(event.desktopId))
                    _desktopPlayers.update { list -> list.filter { it.desktopId != event.desktopId } }
                    _capabilities.update { it - event.desktopId }
                }
                is LinkEvent.PlayerChanged -> {
                    val player = event.player.toDomain(SystemClock.elapsedRealtime())
                    _desktopPlayers.update { list ->
                        list.filterNot { it.desktopId == event.desktopId && it.player.player == player.player } +
                            DesktopPlayer(event.desktopId, player)
                    }
                }
                is LinkEvent.PlayerGone ->
                    _desktopPlayers.update { list ->
                        list.filterNot { it.desktopId == event.desktopId && it.player.player == event.player }
                    }
                is LinkEvent.RingRequested -> _ringRequests.emit(event.desktopId to event.on)
                is LinkEvent.CallActionRequested ->
                    _callActions.emit(
                        if (event.action == FfiCallAction.MUTE) CallAction.Mute else CallAction.Decline,
                    )
                is LinkEvent.DesktopRinging ->
                    _ringingDesktops.update {
                        if (event.on) it + event.desktopId else it - event.desktopId
                    }
                is LinkEvent.PlayerCommand ->
                    _mediaCommands.emit(
                        PhoneMediaCommand(event.desktopId, event.player, event.command.toDomain(), event.value?.toLong()),
                    )
                is LinkEvent.Received ->
                    _incoming.emit(
                        IncomingShare(event.desktopId, nameOf(event.desktopId), event.kind.toDomain(), event.text),
                    )
                is LinkEvent.Unpaired -> scope.launch { refresh() }
                is LinkEvent.TransferOffered ->
                    emitTransfer(
                        TransferEvent.Offered(
                            event.transferId,
                            nameOf(event.desktopId),
                            event.files.map { OfferedFile(it.name, it.size.toLong()) },
                        ),
                    )
                is LinkEvent.TransferProgress ->
                    emitTransfer(TransferEvent.Progress(event.transferId, event.bytes.toLong(), event.total.toLong()))
                is LinkEvent.TransferFinished -> scope.launch { finished(event) }
                is LinkEvent.ClipOffered -> {
                    _clips.emit(IncomingClip(event.desktopId, event.clipId.toLong(), event.mimes, event.text))
                    addRecentClip(RecentClip(event.desktopId, true, event.text))
                }
                is LinkEvent.NotificationAction ->
                    _notificationCommands.emit(
                        NotificationCommand.Action(event.desktopId, event.id, event.action, event.replyText),
                    )
                is LinkEvent.NotificationDismissed ->
                    _notificationCommands.emit(NotificationCommand.Dismiss(event.desktopId, event.id))
                is LinkEvent.MirrorRequested -> _mirrorCommands.emit(MirrorCommand.Requested(event.desktopId))
                is LinkEvent.MirrorBlocked -> _mirrorBlocked.emit(event.desktopId)
                is LinkEvent.SharingAsked -> _sharingAsks.emit(SharingAsk(event.desktopId, event.feature))
                is LinkEvent.MirrorInput ->
                    _mirrorCommands.emit(
                        MirrorCommand.Input(
                            event.desktopId,
                            event.action.toDomain(),
                            event.x,
                            event.y,
                            event.x2,
                            event.y2,
                            event.ms?.toInt(),
                            event.text,
                            event.code?.toInt(),
                            event.meta?.toInt(),
                        ),
                    )
                is LinkEvent.MirrorKeyframeRequested -> _mirrorCommands.emit(MirrorCommand.Keyframe(event.desktopId))
                is LinkEvent.MirrorPaused -> _mirrorCommands.emit(MirrorCommand.Paused(event.desktopId, event.paused))
                is LinkEvent.MirrorLag -> _mirrorCommands.emit(MirrorCommand.Lag(event.desktopId, event.lagMs.toInt()))
                is LinkEvent.MirrorStopped -> _mirrorCommands.emit(MirrorCommand.Stopped(event.desktopId, event.reason))
                is LinkEvent.RemoteStarted ->
                    _remote.emit(
                        RemoteEvent.Started(
                            event.desktopId,
                            event.sources.map { RemoteSource(it.name, it.window) },
                            event.current.toInt(),
                        ),
                    )
                is LinkEvent.RemoteStream ->
                    _remote.emit(
                        RemoteEvent.Stream(event.desktopId, event.width.toInt(), event.height.toInt(), FfiRemote(event.stream)),
                    )
                is LinkEvent.RemoteStopped -> _remote.emit(RemoteEvent.Stopped(event.desktopId, event.reason))
                is LinkEvent.SpeakerStream -> _speaker.emit(SpeakerStream(event.desktopId, FfiRemote(event.stream)))
                is LinkEvent.TerminalStream ->
                    _terminal.emit(TerminalEvent.Opened(event.desktopId, event.conn.toLong(), FfiTerminal(event.terminal)))
                is LinkEvent.TerminalClosed ->
                    _terminal.emit(TerminalEvent.Closed(event.desktopId, event.conn.toLong(), event.reason.domain()))
                is LinkEvent.MicRequested -> _mic.emit(MicCommand.Requested(event.desktopId))
                is LinkEvent.MicStopped -> _mic.emit(MicCommand.Stopped(event.desktopId))
                is LinkEvent.CameraRequested ->
                    _camera.emit(
                        CameraCommand.Requested(event.desktopId, event.front, event.width.toInt(), event.height.toInt(), event.fps.toInt()),
                    )
                is LinkEvent.CameraStopped -> _camera.emit(CameraCommand.Stopped(event.desktopId))
                is LinkEvent.CameraKeyframeRequested -> _camera.emit(CameraCommand.Keyframe(event.desktopId))
                is LinkEvent.CameraSwitchRequested -> _camera.emit(CameraCommand.Switch(event.desktopId))
                is LinkEvent.SoundRequested -> _sound.emit(SoundCommand.Requested(event.desktopId))
                is LinkEvent.SoundStopped -> _sound.emit(SoundCommand.Stopped(event.desktopId))
                is LinkEvent.CommandsChanged ->
                    _commands.update {
                        it + (event.desktopId to event.commands.map { command -> DesktopCommand(command.id, command.name) })
                    }
                is LinkEvent.Pinged -> _pings.emit(IncomingPing(nameOf(event.desktopId), event.message))
                is LinkEvent.CapabilitiesChanged -> _capabilities.update { it + (event.desktopId to event.can.toSet()) }
                is LinkEvent.SystemCommand ->
                    _systemCommands.emit(
                        IncomingSystemCommand(event.desktopId, event.id, event.command, event.value?.toInt()),
                    )
                is LinkEvent.DesktopStatusChanged -> {
                    val (volume, muted) = event.volume to event.muted
                    _desktopVolumes.update {
                        if (volume != null && muted != null) {
                            it + (event.desktopId to DesktopVolume(volume.toInt(), muted))
                        } else {
                            it - event.desktopId
                        }
                    }
                    val status =
                        DesktopStatus(
                            event.battery?.toInt(),
                            event.charging,
                            event.brightness?.toInt(),
                            event.locked,
                            event.dnd,
                            event.screenOff,
                        )
                    _desktopStatuses.update { it + (event.desktopId to status) }
                }
            }
            val held = SystemClock.elapsedRealtime() - started
            // Events run one at a time: a slow one delays every later event, mirror input included.
            if (held > SLOW_EVENT_MS) Log.w("link", "${event::class.simpleName} held the event loop $held ms")
        }
    }

    /** Publishes what an incoming transfer received; off the event loop, since copying a large file takes a while. */
    private suspend fun finished(event: LinkEvent.TransferFinished) {
        val saved =
            withContext(Dispatchers.IO) {
                event.files.map { received ->
                    val file = File(received.path)
                    val uri = downloads.publish(file, received.sha256)
                    if (uri == null) file.delete()
                    uri?.let { SavedFile(file.name, it.toString()) }
                }
            }
        running.ended(event.transferId)
        val status = if (saved.any { it == null }) "failed" else event.status
        emitTransfer(
            TransferEvent.Finished(event.transferId, nameOf(event.desktopId), event.incoming, status, saved.filterNotNull()),
        )
    }

    private fun updateTransfer(
        id: String,
        transform: (TransferRecord?) -> TransferRecord,
    ) {
        val records =
            _transferActivity.updateAndGet { records ->
                val record = transform(records.firstOrNull { it.transferId == id })
                (listOf(record) + records.filterNot { it.transferId == id }).take(ACTIVITY_LIMIT)
            }
        // Progress ticks many times a second and a restart turns a running transfer into a failed one anyway.
        if (records.first().status != "transferring" || records.first().bytes == 0L) {
            scope.launch(activityWriter) { activityStore.save(records) }
        }
    }

    private fun addRecentClip(clip: RecentClip) = _recentClips.update { (listOf(clip) + it).take(RECENT_CLIPS) }

    private suspend fun emitTransfer(event: TransferEvent) {
        updateTransfer(event.transferId) { existing ->
            val record = existing ?: TransferRecord(event.transferId)
            when (event) {
                is TransferEvent.Offered ->
                    record.copy(
                        desktopName = event.desktopName,
                        incoming = true,
                        files = event.files,
                        total = event.files.sumOf { it.size },
                        status = "offered",
                    )
                is TransferEvent.Progress -> record.copy(bytes = event.bytes, total = event.total, status = "transferring")
                is TransferEvent.Finished ->
                    record.copy(
                        desktopName = event.desktopName,
                        incoming = event.incoming,
                        status = event.status,
                        saved = event.saved,
                    )
            }
        }
        _transfers.emit(event)
    }

    /** A desktop not listed yet was just paired; the list is reread outside the event loop, which must keep reading. */
    private fun setLink(
        id: String,
        link: DesktopLink,
    ) {
        if (_desktops.value.none { it.id == id }) {
            scope.launch { refresh() }
            return
        }
        _desktops.update { list -> list.map { if (it.id == id) it.copy(link = link) else it } }
    }

    private fun setPaused(
        id: String,
        paused: Boolean,
    ) {
        val next = pausedIds.updateAndGet { if (paused) it + id else it - id }
        pausedPrefs.edit().putStringSet(PAUSED_KEY, next).apply()
    }

    private fun nameOf(id: String): String = _desktops.value.firstOrNull { it.id == id }?.name ?: id

    private companion object {
        const val INCOMING_BUFFER = 16
        const val PAUSED_KEY = "ids"
        const val MAX_CLIP_SIZE = 64L shl 20
        const val RECENT_CLIPS = 3
        const val ACTIVITY_LIMIT = 200
        const val SLOW_EVENT_MS = 100L

        // Input comes in bursts while a finger drags.
        const val MIRROR_BUFFER = 64
    }
}

/** Only live native mDNS browses hold a reference; Android receives multicast while any one of them is active. */
private class WifiMulticast(
    context: Context,
    scope: CoroutineScope,
) : PhoneMulticast {
    private val lock by lazy {
        context
            .getSystemService(WifiManager::class.java)
            ?.createMulticastLock("andromeda-link")
            ?.apply { setReferenceCounted(false) }
    }

    private val reception = MulticastReception(scope, ::acquireLock, ::releaseLock)

    override fun acquire(): Boolean = reception.acquire()

    override fun release() = reception.release()

    private fun acquireLock(): Boolean {
        return try {
            val wifiLock = lock ?: return false
            if (!wifiLock.isHeld) wifiLock.acquire()
            true
        } catch (error: RuntimeException) {
            Log.w("link", "Could not enable multicast reception", error)
            false
        }
    }

    private fun releaseLock(): Boolean {
        return try {
            val wifiLock = lock ?: return true
            if (wifiLock.isHeld) wifiLock.release()
            !wifiLock.isHeld
        } catch (error: RuntimeException) {
            Log.w("link", "Could not release multicast reception", error)
            false
        }
    }
}

private fun FfiDesktop.toDomain() =
    Desktop(
        id = id,
        name = name,
        link =
            when (link) {
                FfiDesktopLink.LIVE -> DesktopLink.Live
                FfiDesktopLink.RECONNECTING -> DesktopLink.Reconnecting
                FfiDesktopLink.OFFLINE -> DesktopLink.Offline
            },
        bluetooth = bluetooth,
        lastSeen = lastSeen.toLong(),
        sharing =
            Sharing(
                sharing.clipboard,
                sharing.files,
                sharing.notifications,
                sharing.media,
                sharing.ring,
                sharing.calls,
                sharing.browse,
                sharing.screen,
                sharing.messages,
                sharing.speaker,
                sharing.mic,
                sharing.webcam,
                sharing.apps,
            ),
        bluetoothAddress = bluetoothAddress,
        btPairing = btPairing,
        control = control,
    )

private fun PointerButton.toFfi(): InputButton =
    when (this) {
        PointerButton.Left -> InputButton.LEFT
        PointerButton.Right -> InputButton.RIGHT
        PointerButton.Middle -> InputButton.MIDDLE
    }

private fun RemoteInput.toFfi(): InputEvent =
    when (this) {
        is RemoteInput.Move -> InputEvent(InputAction.MOVE, dx, dy, null, null, null)
        is RemoteInput.Point -> InputEvent(InputAction.POINT, x, y, null, null, null)
        is RemoteInput.Scroll -> InputEvent(InputAction.SCROLL, dx, dy, null, null, null)
        is RemoteInput.Click -> InputEvent(InputAction.CLICK, null, null, button.toFfi(), null, null)
        is RemoteInput.Press -> InputEvent(InputAction.PRESS, null, null, button.toFfi(), null, null)
        is RemoteInput.Release -> InputEvent(InputAction.RELEASE, null, null, button.toFfi(), null, null)
        is RemoteInput.Key -> InputEvent(InputAction.KEY, null, null, null, InputKey.entries[key.ordinal], null)
        is RemoteInput.Text -> InputEvent(InputAction.TEXT, null, null, null, null, text)
        is RemoteInput.Shortcut -> InputEvent(InputAction.SHORTCUT, null, null, null, null, keys)
        is RemoteInput.Touch ->
            InputEvent(
                InputAction.TOUCH,
                null,
                null,
                null,
                null,
                null,
                contacts.map { FfiTouchContact(it.id.toUByte(), it.x.toUInt(), it.y.toUInt()) },
            )
    }

private fun MediaCommandKind.toFfi(): FfiCommand =
    when (this) {
        MediaCommandKind.Play -> FfiCommand.PLAY
        MediaCommandKind.Pause -> FfiCommand.PAUSE
        MediaCommandKind.PlayPause -> FfiCommand.PLAY_PAUSE
        MediaCommandKind.Next -> FfiCommand.NEXT
        MediaCommandKind.Previous -> FfiCommand.PREVIOUS
        MediaCommandKind.Seek -> FfiCommand.SEEK
        MediaCommandKind.Volume -> FfiCommand.VOLUME
    }

private fun FfiCommand.toDomain(): MediaCommandKind = MediaCommandKind.entries.first { it.toFfi() == this }

private fun PlaybackState.toFfi(): FfiState =
    when (this) {
        PlaybackState.Playing -> FfiState.PLAYING
        PlaybackState.Paused -> FfiState.PAUSED
        PlaybackState.Stopped -> FfiState.STOPPED
    }

private fun MediaPlayer.toFfi() =
    FfiPlayer(
        player = player,
        name = name,
        state = state.toFfi(),
        title = title,
        artist = artist,
        album = album,
        lengthMs = lengthMs?.toULong(),
        positionMs = positionMs.toULong(),
        volume = volume?.toUByte(),
        artwork = artwork,
        can = can.map { it.toFfi() },
    )

private fun FfiPlayer.toDomain(receivedAt: Long) =
    MediaPlayer(
        player = player,
        name = name,
        state = PlaybackState.entries.first { it.toFfi() == state },
        title = title,
        artist = artist,
        album = album,
        lengthMs = lengthMs?.toLong(),
        positionMs = positionMs.toLong(),
        volume = volume?.toInt(),
        artwork = artwork,
        can = can.map { it.toDomain() }.toSet(),
        receivedAt = receivedAt,
    )

private fun FfiMirrorAction.toDomain(): MirrorAction =
    when (this) {
        FfiMirrorAction.TAP -> MirrorAction.Tap
        FfiMirrorAction.LONG_PRESS -> MirrorAction.LongPress
        FfiMirrorAction.SWIPE -> MirrorAction.Swipe
        FfiMirrorAction.SCROLL -> MirrorAction.Scroll
        FfiMirrorAction.BACK -> MirrorAction.Back
        FfiMirrorAction.HOME -> MirrorAction.Home
        FfiMirrorAction.RECENTS -> MirrorAction.Recents
        FfiMirrorAction.TEXT -> MirrorAction.Text
        FfiMirrorAction.TOUCH_DOWN -> MirrorAction.TouchDown
        FfiMirrorAction.TOUCH_MOVE -> MirrorAction.TouchMove
        FfiMirrorAction.TOUCH_UP -> MirrorAction.TouchUp
        FfiMirrorAction.WHEEL -> MirrorAction.Wheel
        FfiMirrorAction.KEY_DOWN -> MirrorAction.KeyDown
        FfiMirrorAction.KEY_UP -> MirrorAction.KeyUp
        FfiMirrorAction.SCREEN_OFF -> MirrorAction.ScreenOff
        FfiMirrorAction.SCREEN_ON -> MirrorAction.ScreenOn
        FfiMirrorAction.SCREENSHOT -> MirrorAction.Screenshot
    }

private class FfiRemote(
    private val view: RemoteView,
) : RemoteVideo {
    override suspend fun next(): RemoteUnit? = view.nextUnit()?.let { RemoteUnit(it.ptsUs.toLong(), it.flags.toInt(), it.data) }

    override suspend fun stop() = view.stop()
}

private class FfiMirror(
    private val session: MirrorSession,
) : MirrorStream {
    override val codec =
        when (session.codec()) {
            MirrorCodec.HEVC -> VideoCodec.HEVC
            // The phone never offers AV1, so the core never picks it.
            MirrorCodec.AV1, null -> null
        }

    @Volatile override var quarterTurns = 0

    override suspend fun send(
        ptsUs: Long,
        keyframe: Boolean,
        config: Boolean,
        data: ByteArray,
    ): Result<Unit> {
        val flags = (if (keyframe) MIRROR_KEYFRAME else 0) or (if (config) MIRROR_CONFIG else 0)
        return unit(ptsUs, flags or ((quarterTurns and 3) shl MIRROR_TURNS_SHIFT), data)
    }

    override fun audio(
        channels: Int,
        bitrate: Int,
    ): Result<AudioUnits> =
        try {
            val units = session.audio(channels.toUByte(), bitrate.toUInt())
            Result.success(
                object : AudioUnits {
                    override fun push(
                        ptsUs: Long,
                        pcm: ByteArray,
                    ): Result<Unit> =
                        try {
                            units.push(ptsUs.toULong(), pcm)
                            Result.success(Unit)
                        } catch (error: LinkException) {
                            Result.failure(LinkFailureException(error.toFailure()))
                        }

                    override suspend fun close() {
                        units.finish()
                        units.close()
                    }
                },
            )
        } catch (error: LinkException) {
            Result.failure(LinkFailureException(error.toFailure()))
        }

    private suspend fun unit(
        ptsUs: Long,
        flags: Int,
        data: ByteArray,
    ): Result<Unit> =
        try {
            session.sendUnit(ptsUs.toULong(), flags.toUByte(), data)
            Result.success(Unit)
        } catch (error: LinkException) {
            Result.failure(LinkFailureException(error.toFailure()))
        }

    override suspend fun finish() = session.finish()

    private companion object {
        const val MIRROR_KEYFRAME = 1
        const val MIRROR_CONFIG = 2
        const val MIRROR_TURNS_SHIFT = 5
    }
}

private fun Feature.toFfi(): FfiFeature =
    when (this) {
        Feature.Clipboard -> FfiFeature.CLIPBOARD
        Feature.Files -> FfiFeature.FILES
        Feature.Notifications -> FfiFeature.NOTIFICATIONS
        Feature.Media -> FfiFeature.MEDIA
        Feature.Ring -> FfiFeature.RING
        Feature.Calls -> FfiFeature.CALLS
        Feature.Browse -> FfiFeature.BROWSE
        Feature.Screen -> FfiFeature.SCREEN
        Feature.Messages -> FfiFeature.MESSAGES
        Feature.Speaker -> FfiFeature.SPEAKER
        Feature.Mic -> FfiFeature.MIC
        Feature.Webcam -> FfiFeature.WEBCAM
        Feature.Apps -> FfiFeature.APPS
    }

private fun VideoCodec.toFfi() =
    when (this) {
        VideoCodec.HEVC -> MirrorCodec.HEVC
    }

private fun PhoneNotification.toFfi() =
    FfiPhoneNotification(
        id = id,
        app = app,
        title = title,
        text = text,
        icon = icon,
        actions = actions.map { FfiNotificationButton(it.id, it.label, it.reply) },
        alertOnce = alertOnce,
        category = category,
        replies = replies,
    )

private fun ShareKind.toFfi(): FfiShareKind =
    when (this) {
        ShareKind.Text -> FfiShareKind.TEXT
        ShareKind.Link -> FfiShareKind.LINK
    }

private fun FfiShareKind.toDomain(): ShareKind =
    when (this) {
        FfiShareKind.TEXT -> ShareKind.Text
        FfiShareKind.LINK -> ShareKind.Link
    }

private fun LinkException.toFailure(): LinkFailure =
    when (this) {
        is LinkException.WrongCode -> LinkFailure.WrongCode
        is LinkException.Unpaired -> LinkFailure.Unpaired
        is LinkException.Unreachable -> LinkFailure.Unreachable
        is LinkException.Rejected -> LinkFailure.Rejected(reason)
        is LinkException.Failed -> LinkFailure.Other(reason)
    }
