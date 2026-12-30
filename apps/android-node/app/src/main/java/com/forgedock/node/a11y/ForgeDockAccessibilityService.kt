package com.forgedock.node.a11y

import android.accessibilityservice.AccessibilityService
import android.accessibilityservice.GestureDescription
import android.graphics.Bitmap
import android.graphics.Path
import android.os.Build
import android.os.SystemClock
import android.view.Display
import android.view.accessibility.AccessibilityEvent
import android.view.accessibility.AccessibilityNodeInfo
import android.view.accessibility.AccessibilityWindowInfo
import com.forgedock.node.exec.HeldDragPlanner
import com.forgedock.node.exec.SettleConfirmPolicy
import com.forgedock.node.mesh.MeshClientService
import org.json.JSONArray
import org.json.JSONObject
import java.io.ByteArrayOutputStream
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicLong

class ForgeDockAccessibilityService : AccessibilityService() {

    companion object {
        @Volatile
        var instance: ForgeDockAccessibilityService? = null
            private set

        private val sharedEngine = AccessibilityTreeEngine()
        private val lastEventUptimeMs = AtomicLong(0L)
        private val lastContentEventUptimeMs = AtomicLong(0L)

        fun lastA11yEventUptimeMs(contentOnly: Boolean = false): Long {
            return if (contentOnly) lastContentEventUptimeMs.get() else lastEventUptimeMs.get()
        }
    }

    private val windowProvider = object : AccessibilityTreeEngine.WindowProvider {
        override fun rootInActiveWindow(): AccessibilityNodeInfo? =
            this@ForgeDockAccessibilityService.rootInActiveWindow

        override fun windows(): List<AccessibilityWindowInfo> {
            return runCatching { this@ForgeDockAccessibilityService.windows ?: emptyList() }.getOrDefault(emptyList())
        }

        override fun windowsOnDisplay(displayId: Int): List<AccessibilityWindowInfo> {
            if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) return emptyList()
            return runCatching {
                this@ForgeDockAccessibilityService.windowsOnAllDisplays.get(displayId) ?: emptyList()
            }.getOrDefault(emptyList())
        }
    }

    override fun onServiceConnected() {
        super.onServiceConnected()
        instance = this
        val now = SystemClock.uptimeMillis()
        lastEventUptimeMs.set(now)
        lastContentEventUptimeMs.set(now)
        MeshClientService.onA11yConnected()
    }

    override fun onAccessibilityEvent(event: AccessibilityEvent?) {
        // Zero-traversal atomic timestamps for settleAfterAction.
        val now = SystemClock.uptimeMillis()
        lastEventUptimeMs.set(now)
        val pkg = event?.packageName?.toString().orEmpty()
        if (pkg != "com.android.systemui") {
            lastContentEventUptimeMs.set(now)
        }
    }

    override fun onInterrupt() {}

    override fun onDestroy() {
        if (instance === this) {
            instance = null
            MeshClientService.onA11yDisconnected()
        }
        super.onDestroy()
    }

    fun getCachedRef(refId: String): AccessibilityTreeEngine.CachedRef? = sharedEngine.getCachedRef(refId)

    fun collectWindowSnapshots(displayId: Int = 0): List<SettleConfirmPolicy.WindowSnapshot> {
        return sharedEngine.collectWindowSnapshots(windowProvider, displayId)
    }

    fun listWindowsJson(displayId: Int = 0): JSONArray {
        return sharedEngine.listWindowsJson(windowProvider, displayId)
    }

    fun captureSnapshot(
        screenW: Int,
        screenH: Int,
        maxDepth: Int,
        interactiveOnly: Boolean,
        compact: Boolean = true,
        rootRef: String? = null,
        previousFrame: String? = null,
        visibleOnly: Boolean = true,
        displayId: Int = 0,
        textLimit: Int = 256,
        maxTreeNodes: Int = 250
    ): JSONObject {
        return sharedEngine.captureSnapshot(
            provider = windowProvider,
            screenW = screenW,
            screenH = screenH,
            maxDepth = maxDepth,
            interactiveOnly = interactiveOnly,
            compact = compact,
            rootRef = rootRef,
            previousFrame = previousFrame,
            visibleOnly = visibleOnly,
            displayId = displayId,
            textLimit = textLimit,
            maxTreeNodes = maxTreeNodes
        )
    }

    fun findElements(
        screenW: Int,
        screenH: Int,
        text: String? = null,
        name: String? = null,
        description: String? = null,
        role: String? = null,
        nativeId: String? = null,
        exact: Boolean = false,
        rootRef: String? = null,
        limit: Int = 20,
        first: Boolean = false,
        countOnly: Boolean = false,
        visibleOnly: Boolean = true,
        includeContext: Boolean = true,
        nearText: String? = null,
        displayId: Int = 0
    ): JSONObject {
        return sharedEngine.findElements(
            provider = windowProvider,
            screenW = screenW,
            screenH = screenH,
            text = text,
            name = name,
            description = description,
            role = role,
            nativeId = nativeId,
            exact = exact,
            rootRef = rootRef,
            limit = limit,
            first = first,
            countOnly = countOnly,
            visibleOnly = visibleOnly,
            includeContext = includeContext,
            nearText = nearText,
            displayId = displayId
        )
    }

    fun resolveTextTarget(
        screenW: Int,
        screenH: Int,
        text: String? = null,
        nearText: String? = null,
        role: String? = null,
        nativeId: String? = null,
        exact: Boolean = false,
        rootRef: String? = null,
        nth: Int = 0,
        visibleOnly: Boolean = true,
        displayId: Int = 0
    ): AccessibilityTreeEngine.ResolvedTextTarget? {
        return sharedEngine.resolveTextTarget(
            provider = windowProvider,
            screenW = screenW,
            screenH = screenH,
            text = text,
            nearText = nearText,
            role = role,
            nativeId = nativeId,
            exact = exact,
            rootRef = rootRef,
            nth = nth,
            visibleOnly = visibleOnly,
            displayId = displayId
        )
    }

    fun computeStableFrameHash(screenW: Int, screenH: Int, displayId: Int = 0): String {
        return inspectPageSensitivity(screenW, screenH, null, displayId).frameHash
    }

    fun inspectPageSensitivity(
        screenW: Int,
        screenH: Int,
        pageRegex: Regex?,
        displayId: Int = 0
    ): AccessibilityTreeEngine.PageSensitivity {
        return sharedEngine.inspectPageSensitivity(windowProvider, screenW, screenH, pageRegex, displayId)
    }

    fun hitTestNode(
        px: Float,
        py: Float,
        screenW: Int,
        screenH: Int,
        displayId: Int = 0
    ): AccessibilityTreeEngine.HitTestInfo? {
        return sharedEngine.hitTestNode(windowProvider, px, py, screenW, screenH, displayId)
    }

    fun inspectRef(refId: String, screenW: Int, screenH: Int): AccessibilityTreeEngine.HitTestInfo {
        return sharedEngine.inspectRef(windowProvider, refId, screenW, screenH)
    }

    fun performActionClickRef(refId: String): Boolean {
        return sharedEngine.performActionClickRef(windowProvider, refId)
    }

    fun isFocusedNodePassword(displayId: Int = 0): Boolean {
        return sharedEngine.isFocusedNodePassword(windowProvider, displayId)
    }

    fun setTextOnFocusedOrRef(refId: String?, text: String, displayId: Int = 0): Boolean {
        return sharedEngine.setTextOnFocusedOrRef(windowProvider, refId, text, displayId)
    }

    fun clickAtPixel(x: Float, y: Float, count: Int = 1): Boolean {
        val taps = count.coerceIn(1, 3)
        for (i in 0 until taps) {
            val path = Path().apply { moveTo(x, y) }
            val stroke = GestureDescription.StrokeDescription(path, 0L, 45L)
            val gesture = GestureDescription.Builder().addStroke(stroke).build()
            if (!dispatchGestureBlocking(gesture)) return false
            if (i + 1 < taps) Thread.sleep(70)
        }
        return true
    }

    fun swipePixel(x1: Float, y1: Float, x2: Float, y2: Float, durationMs: Int): Boolean {
        val path = Path().apply {
            moveTo(x1, y1)
            lineTo(x2, y2)
        }
        val stroke = GestureDescription.StrokeDescription(path, 0L, durationMs.coerceIn(60, 4000).toLong())
        val gesture = GestureDescription.Builder().addStroke(stroke).build()
        return dispatchGestureBlocking(gesture)
    }

    /**
     * Zero-inertia held drag via API 26+ continued StrokeDescription:
     * drags smoothly to (x2, y2) with willContinue=true, then holds stationary for holdEndMs
     * before lifting so VelocityTracker velocity decays to zero.
     */
    fun heldDragPixel(
        x1: Float,
        y1: Float,
        x2: Float,
        y2: Float,
        durationMs: Int,
        holdEndMs: Int = HeldDragPlanner.DEFAULT_HOLD_END_MS
    ): Boolean {
        val dur = durationMs.coerceIn(80, 4000).toLong()
        val holdEnd = HeldDragPlanner.clampHoldEndMs(holdEndMs).toLong()
        val movePath = Path().apply {
            moveTo(x1, y1)
            lineTo(x2, y2)
        }
        val moveStroke = GestureDescription.StrokeDescription(movePath, 0L, dur, true)
        val moveGesture = GestureDescription.Builder().addStroke(moveStroke).build()
        if (!dispatchGestureBlocking(moveGesture)) return false

        val holdPath = Path().apply { moveTo(x2, y2) }
        val holdStroke = moveStroke.continueStroke(holdPath, 0L, holdEnd, false)
        val holdGesture = GestureDescription.Builder().addStroke(holdStroke).build()
        return dispatchGestureBlocking(holdGesture)
    }

    fun takeScreenshotJpeg(maxEdge: Int, quality: Int): Triple<ByteArray, Int, Int>? {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) return null
        val latch = CountDownLatch(1)
        var bitmap: Bitmap? = null

        takeScreenshot(
            Display.DEFAULT_DISPLAY,
            mainExecutor,
            object : TakeScreenshotCallback {
                override fun onSuccess(result: ScreenshotResult) {
                    runCatching {
                        val hw = Bitmap.wrapHardwareBuffer(result.hardwareBuffer, result.colorSpace)
                        bitmap = hw?.copy(Bitmap.Config.ARGB_8888, false)
                        hw?.recycle()
                        result.hardwareBuffer.close()
                    }
                    latch.countDown()
                }

                override fun onFailure(errorCode: Int) {
                    latch.countDown()
                }
            }
        )
        latch.await(5, TimeUnit.SECONDS)
        val bmp = bitmap ?: return null
        return try {
            compressBitmapToJpeg(bmp, maxEdge, quality)
        } finally {
            bmp.recycle()
        }
    }

    private fun dispatchGestureBlocking(gesture: GestureDescription): Boolean {
        val latch = CountDownLatch(1)
        var ok = false
        val dispatched = dispatchGesture(gesture, object : GestureResultCallback() {
            override fun onCompleted(gestureDescription: GestureDescription?) {
                ok = true
                latch.countDown()
            }

            override fun onCancelled(gestureDescription: GestureDescription?) {
                ok = false
                latch.countDown()
            }
        }, null)
        if (!dispatched) return false
        latch.await(5, TimeUnit.SECONDS)
        return ok
    }
}

fun compressBitmapToJpeg(bmp: Bitmap, maxEdge: Int, quality: Int): Triple<ByteArray, Int, Int> {
    val origW = bmp.width
    val origH = bmp.height
    val longEdge = maxOf(origW, origH)
    val capped = maxEdge.coerceIn(320, 4096)
    val scaled = if (longEdge > capped && longEdge > 0) {
        val ratio = capped.toFloat() / longEdge.toFloat()
        val nw = (origW * ratio).toInt().coerceAtLeast(1)
        val nh = (origH * ratio).toInt().coerceAtLeast(1)
        Bitmap.createScaledBitmap(bmp, nw, nh, true)
    } else {
        bmp
    }
    val out = ByteArrayOutputStream()
    scaled.compress(Bitmap.CompressFormat.JPEG, quality.coerceIn(30, 95), out)
    val w = scaled.width
    val h = scaled.height
    if (scaled !== bmp) scaled.recycle()
    return Triple(out.toByteArray(), w, h)
}
