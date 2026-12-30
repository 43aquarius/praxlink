package com.forgedock.node.exec

/**
 * Thread-safe in-memory secret redactor (zero external dependencies).
 *
 * Records sensitive values typed into password fields or used for lockscreen PIN unlock
 * in an LRU-bounded set, then scrubs them from tool responses, error messages, and logs.
 */
object SecretRedactor {
    const val PLACEHOLDER = "[REDACTED]"
    const val MIN_SECRET_LENGTH = 3
    private const val MAX_ENTRIES = 96

    private val lock = Any()
    private val secrets = object : LinkedHashMap<String, Boolean>(MAX_ENTRIES, 0.75f, true) {
        override fun removeEldestEntry(eldest: MutableMap.MutableEntry<String, Boolean>?): Boolean {
            return size > MAX_ENTRIES
        }
    }

    fun register(secret: String?) {
        if (secret.isNullOrEmpty() || secret.length < MIN_SECRET_LENGTH) return
        synchronized(lock) {
            secrets[secret] = true
            val trimmed = secret.trim()
            if (trimmed.length >= MIN_SECRET_LENGTH && trimmed != secret) {
                secrets[trimmed] = true
            }
            val jsonEscaped = escapeForJson(secret)
            if (jsonEscaped != secret && jsonEscaped.length >= MIN_SECRET_LENGTH) {
                secrets[jsonEscaped] = true
            }
        }
    }

    fun redact(text: String): String {
        if (text.isEmpty()) return text
        val snapshot: List<String> = synchronized(lock) {
            if (secrets.isEmpty()) return text
            secrets.keys.sortedByDescending { it.length }
        }
        var out = text
        for (secret in snapshot) {
            if (out.contains(secret)) {
                out = out.replace(secret, PLACEHOLDER)
            }
        }
        return out
    }

    fun count(): Int = synchronized(lock) { secrets.size }

    fun clear() {
        synchronized(lock) {
            secrets.clear()
        }
    }

    private fun escapeForJson(raw: String): String {
        val sb = StringBuilder(raw.length + 8)
        for (ch in raw) {
            when (ch) {
                '\\' -> sb.append("\\\\")
                '"' -> sb.append("\\\"")
                '\n' -> sb.append("\\n")
                '\r' -> sb.append("\\r")
                '\t' -> sb.append("\\t")
                else -> sb.append(ch)
            }
        }
        return sb.toString()
    }
}
