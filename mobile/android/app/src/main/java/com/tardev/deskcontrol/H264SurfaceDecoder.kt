package com.tardev.deskcontrol

import android.media.MediaCodec
import android.media.MediaFormat
import android.view.Surface

class H264SurfaceDecoder(private val surface: Surface) {
    private var codec: MediaCodec? = null
    private var configuredW = 0
    private var configuredH = 0
    private var sawKeyframe = false

    fun decodeAnnexB(width: Int, height: Int, isKeyframe: Boolean, timestampMs: Long, data: ByteArray) {
        if (codec == null || configuredW != width || configuredH != height) {
            release()
            val fmt = MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_AVC, width, height)
            val mc = MediaCodec.createDecoderByType(MediaFormat.MIMETYPE_VIDEO_AVC)
            mc.configure(fmt, surface, null, 0)
            mc.start()
            codec = mc
            configuredW = width
            configuredH = height
            sawKeyframe = false
        }
        if (!sawKeyframe) {
            if (!isKeyframe) return
            sawKeyframe = true
        }
        val mc = codec ?: return
        val inIdx = mc.dequeueInputBuffer(10_000)
        if (inIdx >= 0) {
            val buf = mc.getInputBuffer(inIdx)
            buf?.clear()
            buf?.put(data)
            mc.queueInputBuffer(
                inIdx, 0, data.size, timestampMs * 1000L,
                if (isKeyframe) MediaCodec.BUFFER_FLAG_KEY_FRAME else 0
            )
        }
        val info = MediaCodec.BufferInfo()
        var outIdx = mc.dequeueOutputBuffer(info, 0)
        while (outIdx >= 0) {
            mc.releaseOutputBuffer(outIdx, true)
            outIdx = mc.dequeueOutputBuffer(info, 0)
        }
    }

    fun release() {
        try {
            codec?.stop()
            codec?.release()
        } catch (_: Throwable) {}
        codec = null
        sawKeyframe = false
    }
}
