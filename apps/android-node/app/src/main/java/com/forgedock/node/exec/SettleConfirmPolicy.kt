package com.forgedock.node.exec

/**
 * Pure-Kotlin window diff & small-popup detection policy for post-action settle.
 *
 * Detects newly appearing dialogs, popup menus, bottom sheets, and permission overlays
 * whose bounds are smaller than the full display, while ignoring transient SystemUI
 * status/navigation bars and soft keyboards (IME).
 */
object SettleConfirmPolicy {
    const val TYPE_APPLICATION = 1
    const val TYPE_INPUT_METHOD = 2
    const val TYPE_SYSTEM = 3
    const val TYPE_ACCESSIBILITY_OVERLAY = 4

    private const val SYSTEM_UI_PACKAGE = "com.android.systemui"
    private const val MIN_POPUP_EDGE_PX = 40
    private const val MIN_POPUP_AREA_RATIO = 0.004
    private const val MAX_POPUP_AREA_RATIO = 0.85

    data class WindowSnapshot(
        val id: Int,
        val type: Int,
        val packageName: String,
        val left: Int,
        val top: Int,
        val right: Int,
        val bottom: Int,
        val layer: Int,
        val active: Boolean
    ) {
        val width: Int get() = (right - left).coerceAtLeast(0)
        val height: Int get() = (bottom - top).coerceAtLeast(0)
    }

    data class PopupDetection(
        val detected: Boolean,
        val window: WindowSnapshot? = null,
        val areaRatio: Double = 0.0
    )

    fun isSystemBar(win: WindowSnapshot, screenW: Int, screenH: Int): Boolean {
        if (win.type == TYPE_INPUT_METHOD || win.type == TYPE_ACCESSIBILITY_OVERLAY) return true
        if (win.type == TYPE_SYSTEM && win.packageName == SYSTEM_UI_PACKAGE) {
            val h = win.height
            val w = win.width
            // Status bar or navigation bar strip
            if (h <= (screenH * 0.14).toInt().coerceAtLeast(90)) return true
            if (w <= (screenW * 0.14).toInt().coerceAtLeast(90)) return true
        }
        return false
    }

    fun filterRelevantWindows(
        windows: List<WindowSnapshot>,
        screenW: Int,
        screenH: Int
    ): List<WindowSnapshot> {
        return windows
            .filter { win ->
                win.width > 1 && win.height > 1 && !isSystemBar(win, screenW, screenH)
            }
            .sortedWith(compareByDescending<WindowSnapshot> { it.layer }.thenByDescending { if (it.active) 1 else 0 })
    }

    fun computeWindowSignature(
        windows: List<WindowSnapshot>,
        screenW: Int,
        screenH: Int
    ): String {
        val rel = filterRelevantWindows(windows, screenW, screenH)
        if (rel.isEmpty()) return ""
        return rel.take(4).joinToString(";") { w ->
            "${w.id}:${w.type}:${w.packageName}:${w.left},${w.top},${w.right},${w.bottom}:${if (w.active) 1 else 0}"
        }
    }

    fun isSmallPopupWindow(win: WindowSnapshot, screenW: Int, screenH: Int): Boolean {
        if (screenW <= 0 || screenH <= 0) return false
        if (win.width < MIN_POPUP_EDGE_PX || win.height < MIN_POPUP_EDGE_PX) return false
        val screenArea = screenW.toDouble() * screenH.toDouble()
        val winArea = win.width.toDouble() * win.height.toDouble()
        val ratio = winArea / screenArea
        if (ratio < MIN_POPUP_AREA_RATIO) return false
        if (ratio <= MAX_POPUP_AREA_RATIO) return true
        // Also treat clearly inset modal sheets/dialogs as popups
        val insetBoth = win.width < (screenW * 0.96) && win.height < (screenH * 0.92)
        val insetVert = win.height < (screenH * 0.82)
        return insetBoth || insetVert
    }

    fun detectNewPopup(
        before: List<WindowSnapshot>,
        after: List<WindowSnapshot>,
        screenW: Int,
        screenH: Int
    ): PopupDetection {
        if (screenW <= 0 || screenH <= 0) return PopupDetection(false)
        val beforeRel = filterRelevantWindows(before, screenW, screenH)
        val afterRel = filterRelevantWindows(after, screenW, screenH)
        if (afterRel.isEmpty()) return PopupDetection(false)

        val beforeIds = beforeRel.map { it.id }.toHashSet()
        val beforeKeys = beforeRel.map { "${it.packageName}:${it.left},${it.top},${it.right},${it.bottom}" }.toHashSet()
        val screenArea = screenW.toDouble() * screenH.toDouble()

        for (win in afterRel) {
            val isNewId = win.id !in beforeIds
            val geomKey = "${win.packageName}:${win.left},${win.top},${win.right},${win.bottom}"
            val isNewGeom = geomKey !in beforeKeys
            if ((isNewId || isNewGeom) && isSmallPopupWindow(win, screenW, screenH)) {
                val ratio = (win.width.toDouble() * win.height.toDouble()) / screenArea
                return PopupDetection(detected = true, window = win, areaRatio = ratio)
            }
        }
        return PopupDetection(false)
    }
}
