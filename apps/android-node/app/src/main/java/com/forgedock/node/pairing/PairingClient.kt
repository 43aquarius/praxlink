package com.forgedock.node.pairing

import android.net.Uri
import android.os.Build
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import org.json.JSONObject
import java.util.concurrent.TimeUnit

data class PairingUriData(
    val hubWsUrl: String,
    val hubHttpBase: String,
    val code: String,
    val presetNodeId: String?
)

data class PairingClaimResult(
    val hubWsUrl: String,
    val nodeToken: String,
    val nodeId: String,
    val trusted: Boolean
)

object PairingClient {
    private val jsonMediaType = "application/json; charset=utf-8".toMediaType()
    private val httpClient = OkHttpClient.Builder()
        .connectTimeout(12, TimeUnit.SECONDS)
        .readTimeout(15, TimeUnit.SECONDS)
        .writeTimeout(12, TimeUnit.SECONDS)
        .build()

    fun isPairingUri(raw: String?): Boolean {
        val s = raw?.trim() ?: return false
        return s.startsWith("praxlink://pair", ignoreCase = true)
    }

    fun parsePairingUri(raw: String): PairingUriData? {
        val trimmed = raw.trim()
        if (!isPairingUri(trimmed)) return null
        val uri = runCatching { Uri.parse(trimmed) }.getOrNull() ?: return null
        if (!"praxlink".equals(uri.scheme, ignoreCase = true)) return null
        if (!"pair".equals(uri.host, ignoreCase = true)) return null

        val rawHub = uri.getQueryParameter("hub")?.trim().orEmpty()
        val code = uri.getQueryParameter("code")?.trim().orEmpty()
        if (rawHub.isEmpty() || code.isEmpty()) return null

        val hubWs = normalizeHubWsUrl(rawHub) ?: return null
        val hubHttp = wsToHttpBase(hubWs)
        val presetId = uri.getQueryParameter("id")?.trim()?.takeIf { it.isNotEmpty() }
        return PairingUriData(
            hubWsUrl = hubWs,
            hubHttpBase = hubHttp,
            code = code,
            presetNodeId = presetId
        )
    }

    private fun normalizeHubWsUrl(raw: String): String? {
        val trimmed = raw.trim().trimEnd('/')
        val withWs = when {
            trimmed.startsWith("https://", ignoreCase = true) -> "wss://" + trimmed.substring(8)
            trimmed.startsWith("http://", ignoreCase = true) -> "ws://" + trimmed.substring(7)
            trimmed.startsWith("wss://", ignoreCase = true) -> "wss://" + trimmed.substring(6)
            trimmed.startsWith("ws://", ignoreCase = true) -> "ws://" + trimmed.substring(5)
            else -> return null
        }
        val base = withWs.substringBefore('?').substringBefore('#').trimEnd('/')
        return if (base.endsWith("/ws/node")) base else "$base/ws/node"
    }

    private fun wsToHttpBase(wsUrl: String): String {
        val http = when {
            wsUrl.startsWith("wss://", ignoreCase = true) -> "https://" + wsUrl.substring(6)
            wsUrl.startsWith("ws://", ignoreCase = true) -> "http://" + wsUrl.substring(5)
            else -> wsUrl
        }
        return http.trimEnd('/').removeSuffix("/ws/node")
    }

    fun claim(rawUri: String, currentNodeId: String? = null): Result<PairingClaimResult> {
        val parsed = parsePairingUri(rawUri)
            ?: return Result.failure(IllegalArgumentException("Invalid pairing QR URI"))

        val payload = JSONObject().apply {
            put("code", parsed.code)
            put("device_model", Build.MODEL ?: "Android")
            val candidateId = parsed.presetNodeId ?: currentNodeId?.trim()?.takeIf { it.isNotEmpty() }
            if (candidateId != null) {
                put("node_id", candidateId)
            }
        }

        val url = "${parsed.hubHttpBase}/api/pairing/claim"
        val req = Request.Builder()
            .url(url)
            .post(payload.toString().toRequestBody(jsonMediaType))
            .build()

        return runCatching {
            httpClient.newCall(req).execute().use { resp ->
                val body = resp.body?.string().orEmpty()
                val json = runCatching { JSONObject(body) }.getOrNull()
                if (!resp.isSuccessful || json == null || !json.optBoolean("ok", false)) {
                    val msg = json?.optString("error")?.takeIf { it.isNotBlank() }
                        ?: "HTTP ${resp.code}"
                    throw IllegalStateException(msg)
                }
                val hubWsUrl = json.optString("hub_ws_url", parsed.hubWsUrl).ifBlank { parsed.hubWsUrl }
                val nodeToken = json.optString("node_token", "").trim()
                val nodeId = json.optString("node_id", parsed.presetNodeId ?: "").trim()
                val trusted = json.optBoolean("trusted", false)
                if (nodeToken.isEmpty()) {
                    throw IllegalStateException("Empty node_token returned by Hub")
                }
                PairingClaimResult(
                    hubWsUrl = hubWsUrl,
                    nodeToken = nodeToken,
                    nodeId = nodeId,
                    trusted = trusted
                )
            }
        }
    }
}
