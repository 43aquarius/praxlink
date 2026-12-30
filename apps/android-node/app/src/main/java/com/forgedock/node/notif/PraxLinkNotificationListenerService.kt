package com.forgedock.node.notif

import android.app.Notification
import android.content.ComponentName
import android.content.Context
import android.provider.Settings
import android.service.notification.NotificationListenerService
import android.service.notification.StatusBarNotification
import com.forgedock.node.exec.NotificationRingBuffer
import com.forgedock.node.mesh.MeshClientService

/**
 * Optional Android NotificationListenerService backed by a bounded 100-entry ring buffer.
 *
 * When Notification Access is not granted by the user, Android never binds this service
 * (zero background memory/CPU overhead). When granted, only compact text metadata is
 * cached — no icons, bitmaps, or PendingIntents are ever retained.
 */
class PraxLinkNotificationListenerService : NotificationListenerService() {

    companion object {
        @Volatile
        var instance: PraxLinkNotificationListenerService? = null
            private set

        val buffer = NotificationRingBuffer(NotificationRingBuffer.MAX_ENTRIES)

        fun isPermissionGranted(context: Context): Boolean {
            val enabled = runCatching {
                Settings.Secure.getString(
                    context.contentResolver,
                    "enabled_notification_listeners"
                )
            }.getOrNull().orEmpty()
            if (enabled.isBlank()) return false
            val cn = ComponentName(context, PraxLinkNotificationListenerService::class.java)
            val full = cn.flattenToString()
            val shortName = cn.flattenToShortString()
            return enabled.split(':').any { token ->
                val t = token.trim()
                t.equals(full, ignoreCase = true) ||
                    t.equals(shortName, ignoreCase = true) ||
                    t.startsWith("${context.packageName}/")
            }
        }

        fun isConnected(): Boolean = instance != null
    }

    override fun onListenerConnected() {
        super.onListenerConnected()
        instance = this
        seedFromActiveNotifications()
        MeshClientService.appendLog("Notification listener connected (cached=${buffer.size()})")
    }

    override fun onListenerDisconnected() {
        if (instance === this) {
            instance = null
        }
        MeshClientService.appendLog("Notification listener disconnected")
        super.onListenerDisconnected()
    }

    override fun onDestroy() {
        if (instance === this) {
            instance = null
        }
        super.onDestroy()
    }

    override fun onNotificationPosted(sbn: StatusBarNotification?) {
        if (sbn == null) return
        ingestStatusBarNotification(sbn)
    }

    override fun onNotificationRemoved(sbn: StatusBarNotification?) {
        val key = sbn?.key ?: return
        buffer.markRemoved(key)
    }

    fun dismissByKey(key: String): Boolean {
        if (key.isBlank()) return false
        val ok = runCatching {
            cancelNotification(key)
            true
        }.getOrDefault(false)
        if (ok) {
            buffer.markRemoved(key)
        }
        return ok
    }

    fun dismissAll(packageFilter: String? = null): Int {
        val pkgNeedle = packageFilter?.trim()?.lowercase().orEmpty()
        val activeList = runCatching { activeNotifications }.getOrNull()
        if (pkgNeedle.isEmpty()) {
            val cancelableCount = activeList?.count { !it.isOngoing } ?: 0
            val ok = runCatching {
                cancelAllNotifications()
                true
            }.getOrDefault(false)
            if (ok) {
                buffer.markAllRemoved(null)
                return cancelableCount
            }
            return 0
        }
        if (activeList.isNullOrEmpty()) return 0
        var dismissed = 0
        for (sbn in activeList) {
            if (sbn.isOngoing) continue
            val pkg = sbn.packageName?.lowercase().orEmpty()
            if (!pkg.contains(pkgNeedle)) continue
            val ok = runCatching {
                cancelNotification(sbn.key)
                true
            }.getOrDefault(false)
            if (ok) {
                buffer.markRemoved(sbn.key)
                dismissed++
            }
        }
        return dismissed
    }

    private fun seedFromActiveNotifications() {
        val activeList = runCatching { activeNotifications }.getOrNull() ?: return
        val sorted = activeList.sortedBy { it.postTime }
        val startIdx = (sorted.size - NotificationRingBuffer.MAX_ENTRIES).coerceAtLeast(0)
        for (i in startIdx until sorted.size) {
            ingestStatusBarNotification(sorted[i])
        }
    }

    private fun ingestStatusBarNotification(sbn: StatusBarNotification) {
        val notif = sbn.notification ?: return
        val extras = notif.extras
        val title = extras?.getCharSequence(Notification.EXTRA_TITLE)?.toString()
            ?: extras?.getCharSequence(Notification.EXTRA_TITLE_BIG)?.toString()
            ?: ""
        val bigText = extras?.getCharSequence(Notification.EXTRA_BIG_TEXT)?.toString()
        val baseText = extras?.getCharSequence(Notification.EXTRA_TEXT)?.toString()
        val subText = extras?.getCharSequence(Notification.EXTRA_SUB_TEXT)?.toString()
        val ticker = notif.tickerText?.toString()
        val body = when {
            !bigText.isNullOrBlank() -> bigText
            !baseText.isNullOrBlank() -> baseText
            !subText.isNullOrBlank() -> subText
            !ticker.isNullOrBlank() -> ticker
            else -> ""
        }
        val isGroupSummary = (notif.flags and Notification.FLAG_GROUP_SUMMARY) != 0
        if (isGroupSummary && title.isBlank() && body.isBlank()) return

        buffer.push(
            id = sbn.id,
            key = sbn.key ?: "${sbn.packageName}:${sbn.id}",
            packageName = sbn.packageName ?: "",
            title = title,
            text = body,
            postTimeMs = sbn.postTime,
            ongoing = sbn.isOngoing,
            active = true,
            category = notif.category ?: "",
        )
    }
}
