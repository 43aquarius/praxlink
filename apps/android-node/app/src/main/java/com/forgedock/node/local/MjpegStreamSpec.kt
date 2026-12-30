package com.forgedock.node.local

import java.net.URLDecoder

/**
 * Pure-Kotlin parameter clamping, HTTP header framing, and thermal threshold
 * helpers for on-demand low-power MJPEG /stream preview.
 */
data class MjpegStreamOptions(
    val fps: Int = MjpegStreamSpec.DEFAULT_FPS,
    val maxEdge: Int = MjpegStreamSpec.DEFAULT_MAX_EDGE,
    val quality: Int = MjpegStreamSpec.DEFAULT_QUALITY,
    val displayId: Int = 0,
    val maxDurationSec: Int = MjpegStreamSpec.DEFAULT_MAX_DURATION_SEC,
) {
    val frameIntervalMs: Long
        get() = (1000L / fps.coerceIn(MjpegStreamSpec.MIN_FPS, MjpegStreamSpec.MAX_FPS))
            .coerceAtLeast(1000L / MjpegStreamSpec.MAX_FPS)
}

object MjpegStreamSpec {
    const val DEFAULT_FPS = 2
    const val MIN_FPS = 1
    const val MAX_FPS = 5

    const val DEFAULT_MAX_EDGE = 640
    const val MIN_MAX_EDGE = 240
    const val MAX_MAX_EDGE = 1080

    const val DEFAULT_QUALITY = 60
    const val MIN_QUALITY = 35
    const val MAX_QUALITY = 80

    const val DEFAULT_MAX_DURATION_SEC = 600
    const val MIN_DURATION_SEC = 5
    const val MAX_DURATION_SEC = 600

    const val MAX_CONCURRENT_CLIENTS = 2
    const val BOUNDARY = "frame"

    // Matches android.os.PowerManager.THERMAL_STATUS_SEVERE (API 29+)
    const val THERMAL_STATUS_SEVERE_CODE = 3

    fun parseQuery(query: String): MjpegStreamOptions {
        var fps = DEFAULT_FPS
        var maxEdge = DEFAULT_MAX_EDGE
        var quality = DEFAULT_QUALITY
        var displayId = 0
        var maxDurationSec = DEFAULT_MAX_DURATION_SEC

        if (query.isNotBlank()) {
            for (pair in query.split('&')) {
                if (pair.isEmpty()) continue
                val eq = pair.indexOf('=')
                if (eq <= 0) continue
                val k = decodeParam(pair.substring(0, eq)).trim().lowercase()
                val v = decodeParam(pair.substring(eq + 1)).trim()
                if (v.isEmpty()) continue
                when (k) {
                    "fps" -> v.toIntOrNull()?.let { fps = it }
                    "max_edge", "maxedge" -> v.toIntOrNull()?.let { maxEdge = it }
                    "quality", "jpeg_quality" -> v.toIntOrNull()?.let { quality = it }
                    "display_id", "screen" -> v.toIntOrNull()?.let { displayId = it }
                    "virtual_display" -> {
                        if (v == "1" || v.equals("true", ignoreCase = true)) {
                            displayId = 1
                        }
                    }
                    "max_duration_sec", "duration" -> v.toIntOrNull()?.let { maxDurationSec = it }
                }
            }
        }

        return MjpegStreamOptions(
            fps = fps.coerceIn(MIN_FPS, MAX_FPS),
            maxEdge = maxEdge.coerceIn(MIN_MAX_EDGE, MAX_MAX_EDGE),
            quality = quality.coerceIn(MIN_QUALITY, MAX_QUALITY),
            displayId = displayId.coerceAtLeast(0),
            maxDurationSec = maxDurationSec.coerceIn(MIN_DURATION_SEC, MAX_DURATION_SEC),
        )
    }

    fun isThermalThrottled(thermalStatusCode: Int): Boolean {
        return thermalStatusCode >= THERMAL_STATUS_SEVERE_CODE
    }

    fun buildResponseHeader(): ByteArray {
        val sb = StringBuilder(256)
        sb.append("HTTP/1.1 200 OK\r\n")
        sb.append("Content-Type: multipart/x-mixed-replace; boundary=").append(BOUNDARY).append("\r\n")
        sb.append("Cache-Control: no-store, no-cache, must-revalidate, max-age=0\r\n")
        sb.append("Pragma: no-cache\r\n")
        sb.append("Access-Control-Allow-Origin: *\r\n")
        sb.append("Connection: close\r\n\r\n")
        return sb.toString().toByteArray(Charsets.US_ASCII)
    }

    fun buildFrameHeader(jpegLength: Int): ByteArray {
        val sb = StringBuilder(96)
        sb.append("--").append(BOUNDARY).append("\r\n")
        sb.append("Content-Type: image/jpeg\r\n")
        sb.append("Content-Length: ").append(jpegLength.coerceAtLeast(0)).append("\r\n\r\n")
        return sb.toString().toByteArray(Charsets.US_ASCII)
    }

    private fun decodeParam(raw: String): String {
        return runCatching { URLDecoder.decode(raw, "UTF-8") }.getOrDefault(raw)
    }
}
