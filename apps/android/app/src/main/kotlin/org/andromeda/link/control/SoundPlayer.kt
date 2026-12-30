package org.andromeda.link.control

import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioTrack
import android.media.MediaCodec
import android.media.MediaFormat
import android.os.Build
import android.util.Log
import kotlinx.coroutines.channels.ReceiveChannel
import org.andromeda.link.core.domain.RemoteUnit
import java.nio.ByteBuffer
import java.nio.ByteOrder

/**
 * Decodes 48 kHz stereo Opus [packets] into a low-latency [AudioTrack] until the channel closes. [CUSHION_MS]
 * of silence before the sound, and again after a gap, absorbs the network's jitter; what does not fit in [BUFFER_MS]
 * is dropped, so the sound never falls further behind.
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
            .setBufferSizeInBytes(BUFFER_MS * BYTES_PER_MS)
            .setPerformanceMode(AudioTrack.PERFORMANCE_MODE_LOW_LATENCY)
            .build()
    // A stream otherwise waits for a full buffer before it starts.
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) track.setStartThresholdInFrames(1)
    track.play()
    val cushion = ByteArray(CUSHION_MS * BYTES_PER_MS)
    var gaps = -1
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
                        if (track.underrunCount != gaps) {
                            gaps = track.underrunCount
                            track.write(cushion, 0, cushion.size, AudioTrack.WRITE_NON_BLOCKING)
                        }
                        track.write(pcm, info.size, AudioTrack.WRITE_NON_BLOCKING)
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
private const val BYTES_PER_MS = RATE / 1000 * 4
private const val BUFFER_MS = 240
private const val CUSHION_MS = 80
private const val OPUS_HEAD_SIZE = 19
private const val SEEK_PREROLL_NS = 80_000_000L
private const val INPUT_WAIT_US = 10_000L
