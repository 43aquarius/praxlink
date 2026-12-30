package com.forgedock.node.shizuku

import android.accessibilityservice.AccessibilityServiceInfo
import android.app.UiAutomation
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.hardware.input.InputManager
import android.os.Build
import android.os.Handler
import android.os.HandlerThread
import android.os.Looper
import android.os.SystemClock
import android.view.InputDevice
import android.view.InputEvent
import android.view.KeyCharacterMap
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.accessibility.AccessibilityEvent
import android.view.accessibility.AccessibilityNodeInfo
import android.view.accessibility.AccessibilityWindowInfo
import com.forgedock.node.a11y.AccessibilityTreeEngine
import com.forgedock.node.exec.HeldDragPlanner
import org.json.JSONArray
import org.json.JSONObject
import java.io.ByteArrayOutputStream
import java.lang.reflect.Method
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicLong
import kotlin.math.PI
import kotlin.math.hypot
import kotlin.math.max
import kotlin.math.sin
import kotlin.system.exitProcess

/**
 * Privileged Shizuku UserService running as UID 2000 (`shell`).
 *
 * - Hardware-level input injection via InputManagerGlobal (Android 14+) / InputManager reflection
 * - Zero-inertia HeldDrag trajectory injection (touchSlop break + terminal hold heartbeats)
 * - Privileged UiAutomation accessibility tree inspection without enabling System Accessibility,
 *   using FLAG_DONT_SUPPRESS_ACCESSIBILITY_SERVICES, 60s idle auto-disconnect, strict node
 *   recycling, and 384 KiB Binder payload capping.
 */
class ShizukuUserService : IShizukuControl.Stub() {

    companion object {
        private const val UI_AUTO_IDLE_DISCONNECT_MS = 60_000L
        private const val MAX_BINDER_JSON_BYTES = 384 * 1024
    }

    private data class InputInjector(val instance: Any, val injectMethod: Method)

    private val inputInjector: InputInjector? by lazy {
        resolveInputInjector("android.hardware.input.InputManagerGlobal")
            ?: resolveInputInjector(InputManager::class.java.name)
    }

    private fun resolveInputInjector(className: String): InputInjector? {
        return runCatching {
            val cls = Class.forName(className)
            val inst = cls.getMethod("getInstance").invoke(null) ?: return null
            val method = cls.getMethod(
                "injectInputEvent",
                InputEvent::class.java,
                Int::class.javaPrimitiveType
            )
            InputInjector(inst, method)
        }.getOrNull()
    }

    private val setDisplayIdMethod: Method? by lazy {
        runCatching {
            InputEvent::class.java.getMethod("setDisplayId", Int::class.javaPrimitiveType)
        }.getOrNull()
    }

    // ---- UiAutomation lifecycle (UID 2000) ----
    private val uiAutoLock = Any()
    private val treeEngine = AccessibilityTreeEngine()
    private val lastAnyEventUptimeMs = AtomicLong(0L)
    private val lastContentEventUptimeMs = AtomicLong(0L)

    @Volatile
    private var uiAutoThread: HandlerThread? = null

    @Volatile
    private var uiAutoHandler: Handler? = null

    @Volatile
    private var uiAutomation: UiAutomation? = null

    private val idleDisconnectRunnable = Runnable {
        synchronized(uiAutoLock) {
            disconnectUiAutomationLocked()
        }
    }

    private fun ensureUiAutomationLocked(): UiAutomation {
        uiAutomation?.let { return it }

        var thread = uiAutoThread
        if (thread == null || !thread.isAlive) {
            thread = HandlerThread("PraxLinkUiAuto").apply {
                isDaemon = true
                start()
            }
            uiAutoThread = thread
            uiAutoHandler = Handler(thread.looper)
        }
        val looper = thread.looper

        val connCls = Class.forName("android.app.UiAutomationConnection")
        val connIface = Class.forName("android.app.IUiAutomationConnection")
        val conn = connCls.getDeclaredConstructor().newInstance()

        val uaCtor = UiAutomation::class.java.getDeclaredConstructor(Looper::class.java, connIface)
        uaCtor.isAccessible = true
        val ua = uaCtor.newInstance(looper, conn)

        // Prefer FLAG_DONT_SUPPRESS_ACCESSIBILITY_SERVICES so existing user services keep working
        val connectWithFlags = runCatching {
            UiAutomation::class.java.getDeclaredMethod("connect", Int::class.javaPrimitiveType).apply {
                isAccessible = true
            }
        }.getOrNull()
        if (connectWithFlags != null) {
            connectWithFlags.invoke(ua, UiAutomation.FLAG_DONT_SUPPRESS_ACCESSIBILITY_SERVICES)
        } else {
            val connectNoArg = UiAutomation::class.java.getDeclaredMethod("connect").apply {
                isAccessible = true
            }
            connectNoArg.invoke(ua)
        }

        runCatching {
            val info = ua.serviceInfo
            if (info != null) {
                info.eventTypes = AccessibilityEvent.TYPE_WINDOW_STATE_CHANGED or
                    AccessibilityEvent.TYPE_WINDOW_CONTENT_CHANGED
                info.flags = info.flags or
                    AccessibilityServiceInfo.FLAG_RETRIEVE_INTERACTIVE_WINDOWS or
                    AccessibilityServiceInfo.FLAG_REPORT_VIEW_IDS or
                    AccessibilityServiceInfo.FLAG_INCLUDE_NOT_IMPORTANT_VIEWS
                ua.serviceInfo = info
            }
        }

        runCatching {
            ua.setOnAccessibilityEventListener { event ->
                val now = SystemClock.uptimeMillis()
                lastAnyEventUptimeMs.set(now)
                val pkg = event?.packageName?.toString().orEmpty()
                if (pkg != "com.android.systemui") {
                    lastContentEventUptimeMs.set(now)
                }
            }
        }

        uiAutomation = ua
        return ua
    }

    private fun disconnectUiAutomationLocked() {
        uiAutoHandler?.removeCallbacks(idleDisconnectRunnable)
        val ua = uiAutomation ?: return
        uiAutomation = null
        runCatching { ua.setOnAccessibilityEventListener(null) }
        runCatching {
            val m = UiAutomation::class.java.getDeclaredMethod("disconnect").apply {
                isAccessible = true
            }
            m.invoke(ua)
        }
    }

    private fun makeProvider(ua: UiAutomation): AccessibilityTreeEngine.WindowProvider {
        return object : AccessibilityTreeEngine.WindowProvider {
            override fun rootInActiveWindow(): AccessibilityNodeInfo? {
                return runCatching { ua.rootInActiveWindow }.getOrNull()
            }

            override fun windows(): List<AccessibilityWindowInfo> {
                return runCatching { ua.windows ?: emptyList() }.getOrDefault(emptyList())
            }

            override fun windowsOnDisplay(displayId: Int): List<AccessibilityWindowInfo> {
                if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) return emptyList()
                return runCatching { ua.windowsOnAllDisplays.get(displayId) ?: emptyList() }.getOrDefault(emptyList())
            }
        }
    }

    private fun <T> withUiAutomation(block: (AccessibilityTreeEngine.WindowProvider) -> T): T {
        synchronized(uiAutoLock) {
            uiAutoHandler?.removeCallbacks(idleDisconnectRunnable)
            var attempt = 0
            while (true) {
                try {
                    val ua = ensureUiAutomationLocked()
                    return block(makeProvider(ua))
                } catch (e: Throwable) {
                    val msg = e.message.orEmpty().lowercase()
                    val disconnected = msg.contains("not connected") || msg.contains("disconnected")
                    if (attempt == 0 && disconnected) {
                        attempt++
                        disconnectUiAutomationLocked()
                        continue
                    }
                    throw e
                } finally {
                    if (uiAutomation != null) {
                        uiAutoHandler?.postDelayed(idleDisconnectRunnable, UI_AUTO_IDLE_DISCONNECT_MS)
                    }
                }
            }
        }
    }

    private fun applyDisplayId(event: InputEvent, displayId: Int) {
        if (displayId > 0) {
            runCatching { setDisplayIdMethod?.invoke(event, displayId) }
        }
    }

    private fun injectEvent(event: InputEvent, displayId: Int = 0): Boolean {
        val inj = inputInjector ?: return false
        applyDisplayId(event, displayId)
        return runCatching {
            // INJECT_INPUT_EVENT_MODE_WAIT_FOR_FINISH = 2
            (inj.injectMethod.invoke(inj.instance, event, 2) as? Boolean) ?: true
        }.getOrDefault(false)
    }

    override fun destroy() {
        synchronized(uiAutoLock) {
            disconnectUiAutomationLocked()
            runCatching { uiAutoThread?.quitSafely() }
            uiAutoThread = null
            uiAutoHandler = null
        }
        exitProcess(0)
    }

    override fun ping(): Boolean = true

    override fun injectTap(x: Float, y: Float, count: Int): Boolean {
        return injectTapDisplay(x, y, count, 0)
    }

    override fun injectTapDisplay(x: Float, y: Float, count: Int, displayId: Int): Boolean {
        val taps = count.coerceIn(1, 3)
        var ok = true
        for (i in 0 until taps) {
            val downTime = SystemClock.uptimeMillis()
            val down = MotionEvent.obtain(downTime, downTime, MotionEvent.ACTION_DOWN, x, y, 0).apply {
                source = InputDevice.SOURCE_TOUCHSCREEN
            }
            val up = MotionEvent.obtain(downTime, downTime + 25L, MotionEvent.ACTION_UP, x, y, 0).apply {
                source = InputDevice.SOURCE_TOUCHSCREEN
            }
            val injected = injectEvent(down, displayId) && injectEvent(up, displayId)
            down.recycle()
            up.recycle()
            if (!injected) {
                val dispFlag = if (displayId > 0) "-d $displayId " else ""
                ok = runShell("input ${dispFlag}tap ${x.toInt()} ${y.toInt()}", 5).first == 0
            }
            if (i + 1 < taps) Thread.sleep(60)
        }
        return ok
    }

    override fun injectLongPress(x: Float, y: Float, durationMs: Int, displayId: Int): Boolean {
        val dur = durationMs.coerceIn(250, 5000).toLong()
        val downTime = SystemClock.uptimeMillis()
        val down = MotionEvent.obtain(downTime, downTime, MotionEvent.ACTION_DOWN, x, y, 0).apply {
            source = InputDevice.SOURCE_TOUCHSCREEN
        }
        val firstOk = injectEvent(down, displayId)
        down.recycle()
        if (!firstOk) {
            val dispFlag = if (displayId > 0) "-d $displayId " else ""
            return runShell("input ${dispFlag}swipe ${x.toInt()} ${y.toInt()} ${x.toInt()} ${y.toInt()} $dur", 8).first == 0
        }
        Thread.sleep(dur)
        val up = MotionEvent.obtain(downTime, SystemClock.uptimeMillis(), MotionEvent.ACTION_UP, x, y, 0).apply {
            source = InputDevice.SOURCE_TOUCHSCREEN
        }
        val upOk = injectEvent(up, displayId)
        up.recycle()
        return upOk
    }

    override fun injectSwipe(x1: Float, y1: Float, x2: Float, y2: Float, durationMs: Int): Boolean {
        return injectSwipeHuman(x1, y1, x2, y2, durationMs, 0, 0)
    }

    override fun injectSwipeHuman(
        x1: Float,
        y1: Float,
        x2: Float,
        y2: Float,
        durationMs: Int,
        holdMs: Int,
        displayId: Int
    ): Boolean {
        val dur = durationMs.coerceIn(50, 4500)
        val hold = holdMs.coerceIn(0, 2000)
        val steps = max(8, dur / 14)
        val downTime = SystemClock.uptimeMillis()

        val down = MotionEvent.obtain(downTime, downTime, MotionEvent.ACTION_DOWN, x1, y1, 0).apply {
            source = InputDevice.SOURCE_TOUCHSCREEN
        }
        val firstOk = injectEvent(down, displayId)
        down.recycle()
        if (!firstOk) {
            val dispFlag = if (displayId > 0) "-d $displayId " else ""
            return runShell("input ${dispFlag}swipe ${x1.toInt()} ${y1.toInt()} ${x2.toInt()} ${y2.toInt()} $dur", 8).first == 0
        }

        if (hold > 0) {
            Thread.sleep(hold.toLong())
        }

        val dx = x2 - x1
        val dy = y2 - y1
        val dist = hypot(dx.toDouble(), dy.toDouble()).toFloat().coerceAtLeast(1f)
        val perpX = -dy / dist
        val perpY = dx / dist
        val jitterAmp = if (dist > 60f) 1.4f else 0f

        val stepDelay = (dur.toLong() / steps).coerceAtLeast(8L)
        for (i in 1..steps) {
            val t = i.toFloat() / steps.toFloat()
            val inv = 1f - t
            val eased = 1f - inv * inv * inv
            val wobble = (sin(t * PI) * jitterAmp).toFloat()
            val cx = x1 + dx * eased + perpX * wobble
            val cy = y1 + dy * eased + perpY * wobble
            val now = SystemClock.uptimeMillis()
            val move = MotionEvent.obtain(downTime, now, MotionEvent.ACTION_MOVE, cx, cy, 0).apply {
                source = InputDevice.SOURCE_TOUCHSCREEN
            }
            injectEvent(move, displayId)
            move.recycle()
            Thread.sleep(stepDelay)
        }

        val up = MotionEvent.obtain(downTime, SystemClock.uptimeMillis(), MotionEvent.ACTION_UP, x2, y2, 0).apply {
            source = InputDevice.SOURCE_TOUCHSCREEN
        }
        val upOk = injectEvent(up, displayId)
        up.recycle()
        return upOk
    }

    override fun injectHeldDrag(
        x1: Float,
        y1: Float,
        x2: Float,
        y2: Float,
        durationMs: Int,
        holdEndMs: Int,
        dpi: Int,
        displayId: Int
    ): Boolean {
        val plan = HeldDragPlanner.plan(
            x1 = x1,
            y1 = y1,
            x2 = x2,
            y2 = y2,
            durationMs = durationMs,
            holdEndMs = holdEndMs,
            dpi = dpi
        )
        val downTime = SystemClock.uptimeMillis()
        for (step in plan) {
            val action = when (step.kind) {
                HeldDragPlanner.StepKind.DOWN -> MotionEvent.ACTION_DOWN
                HeldDragPlanner.StepKind.UP -> MotionEvent.ACTION_UP
                HeldDragPlanner.StepKind.SLOP_BREAK,
                HeldDragPlanner.StepKind.MOVE,
                HeldDragPlanner.StepKind.HOLD_HEARTBEAT -> MotionEvent.ACTION_MOVE
            }
            val eventTime = if (step.kind == HeldDragPlanner.StepKind.DOWN) downTime else SystemClock.uptimeMillis()
            val ev = MotionEvent.obtain(downTime, eventTime, action, step.x, step.y, 0).apply {
                source = InputDevice.SOURCE_TOUCHSCREEN
            }
            val ok = injectEvent(ev, displayId)
            ev.recycle()
            if (!ok) {
                if (step.kind == HeldDragPlanner.StepKind.DOWN) {
                    val dispFlag = if (displayId > 0) "-d $displayId " else ""
                    val totalDur = durationMs.coerceIn(80, 4500) + HeldDragPlanner.clampHoldEndMs(holdEndMs)
                    return runShell(
                        "input ${dispFlag}swipe ${x1.toInt()} ${y1.toInt()} ${x2.toInt()} ${y2.toInt()} $totalDur",
                        8
                    ).first == 0
                }
                return false
            }
            if (step.delayAfterMs > 0L) {
                Thread.sleep(step.delayAfterMs)
            }
        }
        return true
    }

    override fun injectPinch(
        cx: Float,
        cy: Float,
        startDist: Float,
        endDist: Float,
        durationMs: Int,
        displayId: Int
    ): Boolean {
        val dur = durationMs.coerceIn(100, 3000)
        val steps = max(8, dur / 16)
        val halfStart = (startDist / 2f).coerceAtLeast(10f)
        val halfEnd = (endDist / 2f).coerceAtLeast(10f)
        val downTime = SystemClock.uptimeMillis()

        val props = arrayOf(
            MotionEvent.PointerProperties().apply {
                id = 0
                toolType = MotionEvent.TOOL_TYPE_FINGER
            },
            MotionEvent.PointerProperties().apply {
                id = 1
                toolType = MotionEvent.TOOL_TYPE_FINGER
            }
        )
        val coords = arrayOf(
            MotionEvent.PointerCoords().apply {
                x = cx - halfStart
                y = cy
                pressure = 1f
                size = 1f
            },
            MotionEvent.PointerCoords().apply {
                x = cx + halfStart
                y = cy
                pressure = 1f
                size = 1f
            }
        )

        fun obtainMulti(eventTime: Long, action: Int, count: Int): MotionEvent {
            return MotionEvent.obtain(
                downTime, eventTime, action, count, props, coords,
                0, 0, 1f, 1f, 0, 0, InputDevice.SOURCE_TOUCHSCREEN, 0
            )
        }

        val p0Down = obtainMulti(downTime, MotionEvent.ACTION_DOWN, 1)
        val ok0 = injectEvent(p0Down, displayId)
        p0Down.recycle()
        if (!ok0) return false

        val p1DownAction = MotionEvent.ACTION_POINTER_DOWN or (1 shl MotionEvent.ACTION_POINTER_INDEX_SHIFT)
        val p1Down = obtainMulti(SystemClock.uptimeMillis(), p1DownAction, 2)
        injectEvent(p1Down, displayId)
        p1Down.recycle()

        val stepDelay = (dur.toLong() / steps).coerceAtLeast(10L)
        for (i in 1..steps) {
            val t = i.toFloat() / steps.toFloat()
            val inv = 1f - t
            val eased = 1f - inv * inv * inv
            val half = halfStart + (halfEnd - halfStart) * eased
            coords[0].x = cx - half
            coords[1].x = cx + half
            val move = obtainMulti(SystemClock.uptimeMillis(), MotionEvent.ACTION_MOVE, 2)
            injectEvent(move, displayId)
            move.recycle()
            Thread.sleep(stepDelay)
        }

        val p1UpAction = MotionEvent.ACTION_POINTER_UP or (1 shl MotionEvent.ACTION_POINTER_INDEX_SHIFT)
        val p1Up = obtainMulti(SystemClock.uptimeMillis(), p1UpAction, 2)
        injectEvent(p1Up, displayId)
        p1Up.recycle()

        val p0Up = obtainMulti(SystemClock.uptimeMillis(), MotionEvent.ACTION_UP, 1)
        val okUp = injectEvent(p0Up, displayId)
        p0Up.recycle()
        return okUp
    }

    override fun injectKeyEvent(keyCode: Int): Boolean {
        return injectKeyEventDisplay(keyCode, 0)
    }

    override fun injectKeyEventDisplay(keyCode: Int, displayId: Int): Boolean {
        val now = SystemClock.uptimeMillis()
        val down = KeyEvent(
            now, now, KeyEvent.ACTION_DOWN, keyCode, 0, 0,
            KeyCharacterMap.VIRTUAL_KEYBOARD, 0, 0, InputDevice.SOURCE_KEYBOARD
        )
        val up = KeyEvent(
            now, now + 15L, KeyEvent.ACTION_UP, keyCode, 0, 0,
            KeyCharacterMap.VIRTUAL_KEYBOARD, 0, 0, InputDevice.SOURCE_KEYBOARD
        )
        if (injectEvent(down, displayId) && injectEvent(up, displayId)) {
            return true
        }
        val dispFlag = if (displayId > 0) "-d $displayId " else ""
        return runShell("input ${dispFlag}keyevent $keyCode", 5).first == 0
    }

    override fun getTopPackage(displayId: Int): String {
        val dispRegex = Regex("mDisplayId=(\\d+)")
        val pkgRegex = Regex("u\\d+\\s+([a-zA-Z0-9._]+)/")
        val (_, winOut) = runShell(
            "dumpsys window displays 2>/dev/null | grep -E 'mDisplayId=|mCurrentFocus=|mFocusedApp='",
            3
        )
        var curDisplay = -1
        var focusedAppPkg = ""
        for (rawLine in winOut.lineSequence()) {
            val line = rawLine.trim()
            val dispMatch = dispRegex.find(line)
            if (dispMatch != null) {
                curDisplay = dispMatch.groupValues[1].toIntOrNull() ?: -1
                continue
            }
            val matchesDisplay = (curDisplay == displayId) || (displayId <= 0 && curDisplay < 0)
            if (!matchesDisplay) continue
            if (line.contains("mCurrentFocus=")) {
                val pkg = pkgRegex.find(line)?.groupValues?.getOrNull(1).orEmpty()
                if (pkg.isNotEmpty()) return pkg
            } else if (line.contains("mFocusedApp=") && focusedAppPkg.isEmpty()) {
                val pkg = pkgRegex.find(line)?.groupValues?.getOrNull(1).orEmpty()
                if (pkg.isNotEmpty()) focusedAppPkg = pkg
            }
        }
        if (focusedAppPkg.isNotEmpty()) return focusedAppPkg
        if (displayId <= 0) {
            val (_, actOut) = runShell(
                "dumpsys activity activities 2>/dev/null | grep -E 'topResumedActivity|mResumedActivity' | head -n 4",
                3
            )
            for (line in actOut.lineSequence()) {
                val pkg = pkgRegex.find(line)?.groupValues?.getOrNull(1).orEmpty()
                if (pkg.isNotEmpty()) return pkg
            }
        }
        return ""
    }

    override fun inputText(text: String): Boolean {
        val escaped = text
            .replace("\\", "\\\\")
            .replace("'", "'\\''")
        return runShell("input text '$escaped'", 8).first == 0
    }

    override fun unlockWithPin(pin: String): Boolean {
        if (pin.isEmpty()) return false
        val allDigits = pin.all { it in '0'..'9' }
        if (allDigits) {
            for (ch in pin) {
                val kc = KeyEvent.KEYCODE_0 + (ch - '0')
                if (!injectKeyEvent(kc)) return false
                Thread.sleep(90)
            }
            Thread.sleep(120)
        } else {
            if (!inputText(pin)) return false
            Thread.sleep(120)
        }
        injectKeyEvent(KeyEvent.KEYCODE_ENTER)
        return true
    }

    override fun launchApp(packageOrUri: String, displayId: Int): Boolean {
        val target = packageOrUri.trim()
        if (target.isEmpty()) return false
        val dispFlag = if (displayId > 0) "--display $displayId " else ""
        if (target.contains("://")) {
            val escaped = target.replace("'", "'\\''")
            val cmd = "am start ${dispFlag}-a android.intent.action.VIEW -d '$escaped' </dev/null >/dev/null 2>&1"
            return runShell(cmd, 6).first == 0
        }
        val safePkg = target.replace(Regex("[^a-zA-Z0-9._]"), "")
        if (safePkg.isEmpty()) return false
        val (_, resolved) = runShell(
            "cmd package resolve-activity --brief -c android.intent.category.LAUNCHER $safePkg 2>/dev/null | tail -n 1",
            4
        )
        val comp = resolved.trim()
        if (comp.contains("/") && !comp.contains(" ")) {
            val res = runShell(
                "am start ${dispFlag}-a android.intent.action.MAIN -c android.intent.category.LAUNCHER -f 0x10200000 -n $comp </dev/null >/dev/null 2>&1",
                6
            )
            if (res.first == 0) return true
        }
        // `monkey` cannot target secondary/virtual displays; fail closed instead of launching onto display 0.
        if (displayId > 0) return false
        val monkeyCmd = "monkey -p $safePkg -c android.intent.category.LAUNCHER 1 </dev/null >/dev/null 2>&1"
        return runShell(monkeyCmd, 6).first == 0
    }

    // ---- Privileged UiAutomation IPC methods (AIDL 20..31) ----

    override fun isUiAutomationReady(): Boolean {
        return runCatching {
            withUiAutomation { provider ->
                provider.rootInActiveWindow() != null || provider.windows().isNotEmpty()
            }
        }.getOrDefault(false)
    }

    override fun uiCaptureSnapshot(
        screenW: Int,
        screenH: Int,
        maxDepth: Int,
        interactiveOnly: Boolean,
        compact: Boolean,
        rootRef: String?,
        previousFrame: String?,
        visibleOnly: Boolean,
        displayId: Int,
        textLimit: Int,
        maxTreeNodes: Int
    ): String {
        return withUiAutomation { provider ->
            var curMaxNodes = maxTreeNodes.coerceIn(10, 2000)
            var curTextLimit = textLimit.coerceIn(16, 4000)
            var capped = false
            var serialized = ""
            for (pass in 0 until 4) {
                val obj = treeEngine.captureSnapshot(
                    provider = provider,
                    screenW = screenW,
                    screenH = screenH,
                    maxDepth = maxDepth,
                    interactiveOnly = interactiveOnly,
                    compact = compact,
                    rootRef = rootRef?.ifBlank { null },
                    previousFrame = previousFrame?.ifBlank { null },
                    visibleOnly = visibleOnly,
                    displayId = displayId,
                    textLimit = curTextLimit,
                    maxTreeNodes = curMaxNodes
                )
                if (capped) {
                    obj.put("truncated", true)
                    obj.put("binder_capped", true)
                }
                serialized = obj.toString()
                if (serialized.toByteArray(Charsets.UTF_8).size <= MAX_BINDER_JSON_BYTES || pass == 3) {
                    break
                }
                capped = true
                curMaxNodes = (curMaxNodes / 2).coerceAtLeast(25)
                curTextLimit = (curTextLimit / 2).coerceAtLeast(64)
            }
            serialized
        }
    }

    override fun uiFindElements(
        screenW: Int,
        screenH: Int,
        text: String?,
        name: String?,
        description: String?,
        role: String?,
        nativeId: String?,
        exact: Boolean,
        rootRef: String?,
        limit: Int,
        first: Boolean,
        countOnly: Boolean,
        visibleOnly: Boolean,
        includeContext: Boolean,
        nearText: String?,
        displayId: Int
    ): String {
        return withUiAutomation { provider ->
            val obj = treeEngine.findElements(
                provider = provider,
                screenW = screenW,
                screenH = screenH,
                text = text?.ifBlank { null },
                name = name?.ifBlank { null },
                description = description?.ifBlank { null },
                role = role?.ifBlank { null },
                nativeId = nativeId?.ifBlank { null },
                exact = exact,
                rootRef = rootRef?.ifBlank { null },
                limit = limit,
                first = first,
                countOnly = countOnly,
                visibleOnly = visibleOnly,
                includeContext = includeContext,
                nearText = nearText?.ifBlank { null },
                displayId = displayId
            )
            var serialized = obj.toString()
            if (serialized.toByteArray(Charsets.UTF_8).size > MAX_BINDER_JSON_BYTES) {
                val arr = obj.optJSONArray("matches")
                if (arr != null && arr.length() > 1) {
                    var keep = arr.length()
                    while (keep > 1 && serialized.toByteArray(Charsets.UTF_8).size > MAX_BINDER_JSON_BYTES) {
                        keep = (keep * 2 / 3).coerceAtLeast(1)
                        val trimmed = JSONArray()
                        for (i in 0 until keep) trimmed.put(arr.get(i))
                        obj.put("matches", trimmed)
                        obj.put("count", trimmed.length())
                        obj.put("truncated", true)
                        obj.put("binder_capped", true)
                        serialized = obj.toString()
                    }
                }
            }
            serialized
        }
    }

    override fun uiInspectPage(
        screenW: Int,
        screenH: Int,
        pageRegex: String?,
        displayId: Int
    ): String {
        return withUiAutomation { provider ->
            val regex = pageRegex?.ifBlank { null }?.let { Regex(it) }
            treeEngine.inspectPageSensitivity(provider, screenW, screenH, regex, displayId)
                .toJson()
                .toString()
        }
    }

    override fun uiHitTest(
        px: Float,
        py: Float,
        screenW: Int,
        screenH: Int,
        displayId: Int
    ): String {
        return withUiAutomation { provider ->
            val hit = treeEngine.hitTestNode(provider, px, py, screenW, screenH, displayId)
            hit?.toJson()?.toString() ?: ""
        }
    }

    override fun uiInspectRef(refId: String, screenW: Int, screenH: Int): String {
        return withUiAutomation { provider ->
            treeEngine.inspectRef(provider, refId, screenW, screenH).toJson().toString()
        }
    }

    override fun uiPerformActionClickRef(refId: String): Boolean {
        return withUiAutomation { provider ->
            treeEngine.performActionClickRef(provider, refId)
        }
    }

    override fun uiSetTextOnFocusedOrRef(refId: String?, text: String, displayId: Int): Boolean {
        return withUiAutomation { provider ->
            treeEngine.setTextOnFocusedOrRef(provider, refId?.ifBlank { null }, text, displayId)
        }
    }

    override fun uiListWindows(displayId: Int): String {
        return withUiAutomation { provider ->
            treeEngine.listWindowsJson(provider, displayId).toString()
        }
    }

    override fun uiLastEventUptimeMs(contentOnly: Boolean): Long {
        return if (contentOnly) lastContentEventUptimeMs.get() else lastAnyEventUptimeMs.get()
    }

    override fun uiDisconnect() {
        synchronized(uiAutoLock) {
            disconnectUiAutomationLocked()
        }
    }

    override fun uiIsFocusedPassword(displayId: Int): Boolean {
        return withUiAutomation { provider ->
            treeEngine.isFocusedNodePassword(provider, displayId)
        }
    }

    override fun takeScreenshotPng(): ByteArray {
        return takeScreenshotPngDisplay(0)
    }

    private fun takeScreenshotPngDisplay(displayId: Int): ByteArray {
        val cmd = if (displayId > 0) arrayOf("screencap", "-d", displayId.toString(), "-p")
        else arrayOf("screencap", "-p")
        val proc = ProcessBuilder(*cmd).start()
        val out = ByteArrayOutputStream()
        proc.inputStream.use { it.copyTo(out) }
        proc.waitFor(10, TimeUnit.SECONDS)
        return out.toByteArray()
    }

    override fun takeScreenshotJpeg(maxEdge: Int, quality: Int): ByteArray {
        return takeScreenshotJpegDisplay(maxEdge, quality, 0)
    }

    override fun takeScreenshotJpegDisplay(maxEdge: Int, quality: Int, displayId: Int): ByteArray {
        val png = takeScreenshotPngDisplay(displayId)
        if (png.isEmpty()) return ByteArray(0)
        val bmp = BitmapFactory.decodeByteArray(png, 0, png.size) ?: return ByteArray(0)
        return try {
            val origW = bmp.width
            val origH = bmp.height
            val longEdge = maxOf(origW, origH)
            val capped = maxEdge.coerceIn(320, 2048)
            val scaled = if (longEdge > capped && longEdge > 0) {
                val ratio = capped.toFloat() / longEdge.toFloat()
                val nw = (origW * ratio).toInt().coerceAtLeast(1)
                val nh = (origH * ratio).toInt().coerceAtLeast(1)
                Bitmap.createScaledBitmap(bmp, nw, nh, true)
            } else {
                bmp
            }
            val jpegOut = ByteArrayOutputStream()
            scaled.compress(Bitmap.CompressFormat.JPEG, quality.coerceIn(30, 92), jpegOut)
            if (scaled !== bmp) scaled.recycle()
            jpegOut.toByteArray()
        } finally {
            bmp.recycle()
        }
    }

    override fun execShell(command: String, timeoutSec: Int): String {
        val (code, output) = runShell(command, timeoutSec.coerceIn(1, 30))
        return "EXIT_CODE:$code\n$output"
    }

    override fun dumpUiXml(): String {
        val (_, out) = runShell("uiautomator dump /dev/tty 2>/dev/null", 8)
        val xmlStart = out.indexOf("<?xml")
        return if (xmlStart >= 0) out.substring(xmlStart) else out
    }

    private fun runShell(command: String, timeoutSec: Int): Pair<Int, String> {
        return try {
            val proc = ProcessBuilder("sh", "-c", command)
                .redirectErrorStream(true)
                .start()
            val out = ByteArrayOutputStream()
            val reader = Thread {
                runCatching { proc.inputStream.use { it.copyTo(out) } }
            }
            reader.start()
            val finished = proc.waitFor(timeoutSec.toLong(), TimeUnit.SECONDS)
            if (!finished) {
                proc.destroyForcibly()
                reader.join(500)
                return Pair(-1, out.toString("UTF-8") + "\n[timed out]")
            }
            reader.join(1000)
            Pair(proc.exitValue(), out.toString("UTF-8"))
        } catch (e: Exception) {
            Pair(-1, "shell error: ${e.message}")
        }
    }
}
