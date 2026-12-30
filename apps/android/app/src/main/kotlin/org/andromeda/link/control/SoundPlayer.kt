package org.andromeda.link.control

import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioTrack
import android.media.MediaCodec
import android.media.MediaFormat
import android.os.Build
import android.os.SystemClock
import android.util.Log
import kotlinx.coroutines.channels.ReceiveChannel
import org.andromeda.link.core.domain.RemoteUnit
import java.nio.ByteBuffer
import java.nio.ByteOrder

/**
 * Adaptive playout controller for [playSound]: starts with a tight [MIN_CUSHION_MS] cushion on low-jitter Wi-Fi,
 * grows on real underruns up to [MAX_CUSHION_MS] to keep mobile/Tailscale links glitch-free, decays back down after
 * calm playback, and drops excess packets if the track drifts past `targetMs + MAX_DRIFT_MS`.
 */
internal class AudioJitter(
    private val minCushionMs: Int = MIN_CUSHION_MS,
    private val maxCushionMs: Int = MAX_CUSHION_MS,
    private val maxDriftMs: Int = MAX_DRIFT_MS,
) {
    var targetMs: Int = minCushionMs
        private set

    private var lastUnderrunCount: Int = -1
    private var calmSinceMs: Long = 0L

    /**
     * Updates state on each decoded packet at [nowMs]. Returns the milliseconds of silence to prime when starting or
     * recovering from an underrun, or 0 for normal steady playback.
     */
    fun onPacket(
        underrunCount: Int,
        nowMs: Long,
    ): Int {
        if (lastUnderrunCount < 0) {
            lastUnderrunCount = underrunCount
            calmSinceMs = nowMs
            return targetMs
        }
        if (underrunCount != lastUnderrunCount) {
            lastUnderrunCount = underrunCount
            calmSinceMs = nowMs
            targetMs = (targetMs + STEP_UP_MS).coerceAtMost(maxCushionMs)
            return targetMs
        }
        if (targetMs > minCushionMs && nowMs - calmSinceMs >= CALM_DECAY_MS) {
            calmSinceMs = nowMs
            targetMs = (targetMs - STEP_DOWN_MS).coerceAtLeast(minCushionMs)
        }
        return 0
    }

    /** True when the track already holds too much audio and the incoming packet should be dropped to stay live. */
    fun shouldDrop(bufferedMs: Int): Boolean = bufferedMs > targetMs + maxDriftMs

    companion object {
        const val MIN_CUSHION_MS = 25
        const val MAX_CUSHION_MS = 120
        const val MAX_DRIFT_MS = 40
        private const val STEP_UP_MS = 20
        private const val STEP_DOWN_MS = 10
        private const val CALM_DECAY_MS = 10_000L
    }
}

/**
 * Decodes 48 kHz stereo Opus [packets] into a low-latency [AudioTrack] until the channel closes. An adaptive
 * [AudioJitter] cushion absorbs network jitter while capping drift so audio stays tight and glitch-free.
 */
suspend fun playSound(packets: ReceiveChannel<RemoteUnit>) {
    val format = MediaFormat.createAudioFormat(MediaFormat.MIMETYPE_AUDIO_OPUS, RATE, 2)
    format.setByteBuffer("csd-0", opusHead())
    format.setByteBuffer("csd-1", nanos(0))
    format.setByteBuffer("csd-2", nanos(SEEK_PREROLL_NS))
    val codec =
        try {
            MediaCodec.createDecoderByType(MediaFormat.MIMETYPE_AUDIO_OPUS).apply {
                configure(format, null, null, 0)
                start()
            }
        } catch (error: Exception) {
            // Packets then pile up in the queue, which drops the oldest.
            Log.w(TAG, "no Opus decoder: ${error.message}")
            return
        }
    val bufferBytes = BUFFER_MS * BYTES_PER_MS
    val bufferFrames = bufferBytes / FRAME_BYTES
    val track =
        AudioTrack
            .Builder()
            .setAudioAttributes(AudioAttributes.Builder().setUsage(AudioAttributes.USAGE_MEDIA).build())
            .setAudioFormat(
                AudioFormat
                    .Builder()
                    .setSampleRate(RATE)
                    .setChannelMask(AudioFormat.CHANNEL_OUT_STEREO)
                    .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                    .build(),
            ).setTransferMode(AudioTrack.MODE_STREAM)
            // The default for a low-latency track may be 4 ms, which cuts most of every 20 ms packet.
            .setBufferSizeInBytes(bufferBytes)
            .setPerformanceMode(AudioTrack.PERFORMANCE_MODE_LOW_LATENCY)
            .build()
    // A stream otherwise waits for a full buffer before it starts.
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) track.setStartThresholdInFrames(1)
    track.play()
    val silence = ByteArray(AudioJitter.MAX_CUSHION_MS * BYTES_PER_MS)
    val jitter = AudioJitter()
    var writtenFrames = 0L
    var lastHead = 0L
    var headWrap = 0L
    var heard = false
    try {
        for (packet in packets) {
            val input = codec.dequeueInputBuffer(INPUT_WAIT_US)
            if (input >= 0) {
                codec.getInputBuffer(input)?.apply {
                    clear()
                    put(packet.data)
                }
                codec.queueInputBuffer(input, 0, packet.data.size, packet.ptsUs, 0)
            }
            val info = MediaCodec.BufferInfo()
            var output = codec.dequeueOutputBuffer(info, 0)
            while (output >= 0 || output == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                if (output >= 0) {
                    codec.getOutputBuffer(output)?.let { pcm ->
                        if (!heard) Log.i(TAG, "playing the desktop's sound")
                        heard = true
                        val headRaw = track.playbackHeadPosition.toLong() and 0xffffffffL
                        if (headRaw < lastHead) headWrap += 1L shl 32
                        lastHead = headRaw
                        val playedFrames = headWrap + headRaw
                        val bufferedFrames = (writtenFrames - playedFrames).coerceAtLeast(0L)
                        val bufferedMs = (bufferedFrames * 1000L / RATE).toInt()
                        val primeMs = jitter.onPacket(track.underrunCount, SystemClock.elapsedRealtime())
                        if (primeMs > 0) {
                            val needMs = (primeMs - bufferedMs).coerceAtLeast(0)
                            val bytes = (needMs * BYTES_PER_MS).coerceAtMost(silence.size)
                            if (bytes > 0) {
                                val wrote = track.write(silence, 0, bytes, AudioTrack.WRITE_NON_BLOCKING)
                                if (wrote > 0) writtenFrames += wrote / FRAME_BYTES
                            }
                        }
                        val packetFrames = info.size / FRAME_BYTES
                        val queuedNow = (writtenFrames - playedFrames).coerceAtLeast(0L)
                        val queuedMs = (queuedNow * 1000L / RATE).toInt()
                        if (!jitter.shouldDrop(queuedMs) && bufferFrames - queuedNow >= packetFrames) {
                            val wrote = track.write(pcm, info.size, AudioTrack.WRITE_NON_BLOCKING)
                            if (wrote > 0) writtenFrames += wrote / FRAME_BYTES
                        }
                    }
                    codec.releaseOutputBuffer(output, false)
                }
                output = codec.dequeueOutputBuffer(info, 0)
            }
        }
    } finally {
        track.stop()
        track.release()
        codec.stop()
        codec.release()
    }
}

/** RFC 7845's identification header for 48 kHz stereo with no pre-skip, which Android's Opus decoder wants. */
private fun opusHead(): ByteBuffer =
    ByteBuffer.allocate(OPUS_HEAD_SIZE).order(ByteOrder.LITTLE_ENDIAN).apply {
        put("OpusHead".toByteArray())
        put(1)
        put(2)
        putShort(0)
        putInt(RATE)
        putShort(0)
        put(0)
        flip()
    }

private fun nanos(value: Long): ByteBuffer =
    ByteBuffer.allocate(Long.SIZE_BYTES).order(ByteOrder.nativeOrder()).apply {
        putLong(value)
        flip()
    }

private const val TAG = "SoundPlayer"
private const val RATE = 48_000
private const val FRAME_BYTES = 4
private const val BYTES_PER_MS = RATE / 1000 * FRAME_BYTES
private const val BUFFER_MS = 240
private const val OPUS_HEAD_SIZE = 19
private const val SEEK_PREROLL_NS = 80_000_000L
private const val INPUT_WAIT_US = 10_000L
