package com.forgedock.node.exec

import java.util.ArrayDeque

/**
 * Lightweight, bounded in-memory ring buffer for Android notifications.
 *
 * Pure Kotlin (zero Android SDK dependency) so it runs directly inside
 * PureUnitTestRunner on JVM. Stores only truncated text metadata — never
 * icons, bitmaps, or PendingIntents — keeping peak footprint well under 100 KB.
 */
data class NotificationEntry(
    val id: Int,
    val key: String,
    val packageName: String,
    val title: String,
    val text: String,
    val postTimeMs: Long,
    val ongoing: Boolean = false,
    val active: Boolean = true,
    val category: String = "",
    val sensitive: Boolean = false,
)

class NotificationRingBuffer(
    private val capacity: Int = MAX_ENTRIES,
) {
    companion object {
        const val MAX_ENTRIES = 100
        const val MAX_TITLE_LEN = 128
        const val MAX_TEXT_LEN = 256
        const val MAX_CATEGORY_LEN = 48
        const val SENSITIVE_MASK = "[SENSITIVE_CONTENT_HIDDEN]"

        private val SENSITIVE_PACKAGE_EXACT = setOf(
            "com.eg.android.AlipayGphone",
            "com.unionpay",
            "com.icbc",
            "com.chinamworld.main",
            "com.chinamworld.bocmbci",
            "com.android.bankabc",
            "cmb.pb",
            "com.pingan.paces.ccms",
            "com.spdbccc.app",
            "com.cib.cibmb",
            "com.cebbank.mobile.cemb",
            "com.google.android.apps.authenticator2",
            "com.azure.authenticator",
            "com.authy.authy",
            "com.bitwarden.authenticator",
            "com.xiaomi.jr",
            "com.huawei.wallet",
        )

        private val SENSITIVE_PACKAGE_REGEX = Regex(
            "(?i)(pay|bank|wallet|alipay|unionpay|authenticator|keychain|credential|securitycenter)"
        )

        private val SENSITIVE_CONTENT_REGEX = Regex(
            "(?i)(验证码|校验码|动态码|安全码|支付密码|确认支付|扣款|付款成功|转账|余额变动|银行卡|信用卡|" +
                "verification\\s*code|security\\s*code|passcode|one[- ]time|" +
                "(?<![a-zA-Z0-9])otp(?![a-zA-Z0-9])|2fa|payment\\s*(confirmed|received|deducted)|password\\s*reset)"
        )

        private val WS_COLLAPSE = Regex("\\s+")

        fun sanitizeField(raw: String?, maxLen: Int): String {
            if (raw.isNullOrBlank()) return ""
            val collapsed = WS_COLLAPSE.replace(raw, " ").trim()
            if (collapsed.isEmpty()) return ""
            val truncated = if (collapsed.length > maxLen) {
                collapsed.substring(0, maxLen)
            } else {
                collapsed
            }
            return SecretRedactor.redact(truncated)
        }

        fun isSensitiveNotification(packageName: String, title: String, text: String): Boolean {
            val pkg = packageName.trim()
            if (pkg.isNotEmpty() && (pkg in SENSITIVE_PACKAGE_EXACT || SENSITIVE_PACKAGE_REGEX.containsMatchIn(pkg))) {
                return true
            }
            if (title.isNotEmpty() && SENSITIVE_CONTENT_REGEX.containsMatchIn(title)) {
                return true
            }
            if (text.isNotEmpty() && SENSITIVE_CONTENT_REGEX.containsMatchIn(text)) {
                return true
            }
            return false
        }
    }

    private val boundedCap = capacity.coerceIn(1, MAX_ENTRIES)
    private val lock = Any()
    private val entries = ArrayDeque<NotificationEntry>(boundedCap)

    fun push(
        id: Int,
        key: String,
        packageName: String,
        title: String?,
        text: String?,
        postTimeMs: Long,
        ongoing: Boolean = false,
        active: Boolean = true,
        category: String? = null,
    ): NotificationEntry {
        val cleanPkg = packageName.trim().take(128)
        val cleanKey = key.trim().take(192)
        val cleanTitle = sanitizeField(title, MAX_TITLE_LEN)
        val cleanText = sanitizeField(text, MAX_TEXT_LEN)
        val cleanCat = sanitizeField(category, MAX_CATEGORY_LEN)
        val sensitive = isSensitiveNotification(cleanPkg, cleanTitle, cleanText)
        val entry = NotificationEntry(
            id = id,
            key = cleanKey,
            packageName = cleanPkg,
            title = cleanTitle,
            text = cleanText,
            postTimeMs = postTimeMs,
            ongoing = ongoing,
            active = active,
            category = cleanCat,
            sensitive = sensitive,
        )
        synchronized(lock) {
            if (cleanKey.isNotEmpty()) {
                val iter = entries.iterator()
                while (iter.hasNext()) {
                    if (iter.next().key == cleanKey) {
                        iter.remove()
                        break
                    }
                }
            }
            entries.addLast(entry)
            while (entries.size > boundedCap) {
                entries.removeFirst()
            }
        }
        return entry
    }

    fun markRemoved(key: String): Boolean {
        if (key.isBlank()) return false
        synchronized(lock) {
            val snapshot = ArrayList<NotificationEntry>(entries.size)
            var found = false
            for (item in entries) {
                if (item.key == key && item.active) {
                    snapshot.add(item.copy(active = false))
                    found = true
                } else {
                    snapshot.add(item)
                }
            }
            if (found) {
                entries.clear()
                entries.addAll(snapshot)
            }
            return found
        }
    }

    fun markAllRemoved(packageFilter: String? = null): Int {
        val pkgNeedle = packageFilter?.trim()?.lowercase().orEmpty()
        synchronized(lock) {
            val snapshot = ArrayList<NotificationEntry>(entries.size)
            var changed = 0
            for (item in entries) {
                val matchesPkg = pkgNeedle.isEmpty() || item.packageName.lowercase().contains(pkgNeedle)
                if (item.active && !item.ongoing && matchesPkg) {
                    snapshot.add(item.copy(active = false))
                    changed++
                } else {
                    snapshot.add(item)
                }
            }
            if (changed > 0) {
                entries.clear()
                entries.addAll(snapshot)
            }
            return changed
        }
    }

    fun query(
        packageName: String? = null,
        textQuery: String? = null,
        sinceMs: Long? = null,
        limit: Int = 50,
        privacyMode: Boolean = false,
        activeOnly: Boolean = false,
    ): List<NotificationEntry> {
        val clampedLimit = limit.coerceIn(1, boundedCap)
        val pkgNeedle = packageName?.trim()?.lowercase().orEmpty()
        val txtNeedle = textQuery?.trim()?.lowercase().orEmpty()
        val minTime = sinceMs ?: 0L

        val ordered: List<NotificationEntry> = synchronized(lock) {
            entries.toList().asReversed()
        }

        val out = ArrayList<NotificationEntry>(minOf(clampedLimit, ordered.size))
        for (raw in ordered) {
            if (activeOnly && !raw.active) continue
            if (minTime > 0L && raw.postTimeMs < minTime) continue
            if (pkgNeedle.isNotEmpty() && !raw.packageName.lowercase().contains(pkgNeedle)) continue

            val redactedTitle = SecretRedactor.redact(raw.title)
            val redactedText = if (privacyMode && raw.sensitive) {
                SENSITIVE_MASK
            } else {
                SecretRedactor.redact(raw.text)
            }
            val item = raw.copy(title = redactedTitle, text = redactedText)

            if (txtNeedle.isNotEmpty()) {
                val hit = item.title.lowercase().contains(txtNeedle) ||
                    item.text.lowercase().contains(txtNeedle) ||
                    item.packageName.lowercase().contains(txtNeedle)
                if (!hit) continue
            }

            out.add(item)
            if (out.size >= clampedLimit) break
        }
        return out
    }

    fun findByKey(key: String): NotificationEntry? {
        if (key.isBlank()) return null
        synchronized(lock) {
            for (item in entries) {
                if (item.key == key) return item
            }
            return null
        }
    }

    fun size(): Int = synchronized(lock) { entries.size }

    fun clear() {
        synchronized(lock) {
            entries.clear()
        }
    }
}
