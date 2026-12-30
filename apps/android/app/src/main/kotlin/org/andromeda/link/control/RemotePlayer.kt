package org.andromeda.link.control

import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaFormat
import android.os.Build
import android.util.Log
import android.view.Surface
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.channels.BufferOverflow
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.andromeda.link.core.domain.RemoteEvent
import org.andromeda.link.core.domain.RemoteUnit
import kotlin.coroutines.coroutineContext

/**
 * Plays a desktop's stream: H.264 into [surface] through the hardware decoder, and its Opus sound through an
 * [AudioTrack] unless [muted] says otherwise. Runs until the stream ends or the caller is cancelled.
 */
suspend fun play(
    stream: RemoteEvent.Stream,
    surface: Surface,
    muted: () -> Boolean,
) = withContext(Dispatchers.IO) {
    Log.i(TAG, "decoding ${stream.width}x${stream.height}")
    val codec = MediaCodec.createDecoderByType(MediaFormat.MIMETYPE_VIDEO_AVC)
    val format = MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_AVC, stream.width, stream.height)
    format.setInteger(MediaFormat.KEY_PRIORITY, 0)
    format.setInteger(MediaFormat.KEY_OPERATING_RATE, Short.MAX_VALUE.toInt())
    // Without it a decoder may hold several frames before the first output.
    val lowLatency =
        Build.VERSION.SDK_INT >= Build.VERSION_CODES.R &&
            codec.codecInfo
                .getCapabilitiesForType(MediaFormat.MIMETYPE_VIDEO_AVC)
                .isFeatureSupported(MediaCodecInfo.CodecCapabilities.FEATURE_LowLatency)
    if (lowLatency) format.setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
    // Qualcomm's decoders hold frames to reorder them unless told the stream's order; the desktop sends no B-frames.
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S && QTI_PICTURE_ORDER in codec.supportedVendorParameters) {
        format.setInteger(QTI_PICTURE_ORDER, 1)
    }
    Log.i(TAG, "${codec.name} low latency $lowLatency")
    codec.configure(format, surface, null, 0)
    codec.start()
    // The sound runs beside the picture; a full queue drops the oldest packets, so the sound never falls behind.
    val sound = Channel<RemoteUnit>(SOUND_QUEUE, BufferOverflow.DROP_OLDEST)
    // Decouple reading from MediaCodec input stalls so audio packets are never delayed behind video decoding.
    val video = Channel<RemoteUnit>(VIDEO_QUEUE)
    try {
        coroutineScope {
            launch { playSound(sound) }
            val fed =
                launch {
                    // Guard fresh decoders started mid-stream (e.g. after rotation): ignore orphan delta frames
                    // until the first SPS/PPS config arrives so Qualcomm MediaCodec never stalls on unconfigured P-frames.
                    var configured = false
                    for (unit in video) {
                        if (unit.config) configured = true
                        if (!configured) continue
                        decode(codec, unit)
                    }
                }
            // Each frame shows as soon as it is decoded, not when the next unit comes in.
            val shown = launch { show(codec) }
            while (coroutineContext.isActive) {
                val unit = stream.video.next() ?: break
                if (unit.audio) {
                    if (!muted()) sound.trySend(unit)
                } else {
                    video.send(unit)
                }
            }
            video.close()
            sound.close()
            fed.join()
            shown.cancel()
        }
    } finally {
        // A codec in its error state throws from stop(); release() still frees it, and the first error stays the thrown one.
        try {
            codec.stop()
        } catch (e: IllegalStateException) {
            Log.w(TAG, "stop", e)
        }
        codec.release()
    }
}

private suspend fun decode(
    codec: MediaCodec,
    unit: RemoteUnit,
) {
    var index = codec.dequeueInputBuffer(INPUT_WAIT_US)
    while (index < 0) {
        currentCoroutineContext().ensureActive()
        index = codec.dequeueInputBuffer(INPUT_WAIT_US)
    }
    codec.getInputBuffer(index)?.apply {
        clear()
        put(unit.data)
    }
    val flags = if (unit.config) MediaCodec.BUFFER_FLAG_CODEC_CONFIG else 0
    codec.queueInputBuffer(index, 0, unit.data.size, unit.ptsUs, flags)
}

/**
 * Shows the newest decoded frame at once: the picture is live, not timed. If multiple frames are already decoded
 * after a stall or burst, intermediate stale ones are dropped rather than played back in slow motion.
 */
private suspend fun show(codec: MediaCodec) {
    val info = MediaCodec.BufferInfo()
    while (coroutineContext.isActive) {
        var latest = codec.dequeueOutputBuffer(info, OUTPUT_WAIT_US)
        if (latest < 0) continue
        while (true) {
            val next = codec.dequeueOutputBuffer(info, 0)
            if (next < 0) break
            codec.releaseOutputBuffer(latest, false)
            latest = next
        }
        codec.releaseOutputBuffer(latest, true)
    }
}

private const val TAG = "RemotePlayer"
private const val INPUT_WAIT_US = 10_000L
private const val OUTPUT_WAIT_US = 10_000L
private const val QTI_PICTURE_ORDER = "vendor.qti-ext-dec-picture-order.enable"
private const val SOUND_QUEUE = 25
private const val VIDEO_QUEUE = 4
