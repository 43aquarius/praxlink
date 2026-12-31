package com.forgedock.node.exec

import android.accessibilityservice.AccessibilityService
import android.app.ActivityManager
import android.app.KeyguardManager
import android.app.NotificationChannel
import android.app.NotificationManager
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.PackageManager
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.PixelFormat
import android.graphics.Rect
import android.hardware.display.DisplayManager
import android.hardware.display.VirtualDisplay
import android.media.ImageReader
import android.net.Uri
import android.os.BatteryManager
import android.os.Build
import android.os.DeadObjectException
import android.os.Handler
import android.os.Looper
import android.os.PowerManager
import android.os.RemoteException
import android.os.StatFs
import android.os.SystemClock
import android.util.Base64
import android.util.DisplayMetrics
import android.view.KeyEvent
import android.view.WindowManager
import androidx.core.app.NotificationCompat
import com.forgedock.node.BuildConfig
import com.forgedock.node.EngineMode
import com.forgedock.node.NodeConfig
import com.forgedock.node.a11y.AccessibilityTreeEngine
import com.forgedock.node.a11y.ForgeDockAccessibilityService
import com.forgedock.node.a11y.compressBitmapToJpeg
import com.forgedock.node.local.MjpegStreamSpec
import com.forgedock.node.mesh.MeshClientService
import com.forgedock.node.notif.PraxLinkNotificationListenerService
import com.forgedock.node.shizuku.IShizukuControl
import com.forgedock.node.shizuku.ShizukuManager
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.util.Collections
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean

class AndroidToolExecutor(private val context: Context) {

    companion object {
        private val unlockFailedLockout = AtomicBoolean(false)
        private const val VIRTUAL_DISPLAY_FLAG_SUPPORTS_TOUCH = 1 shl 6
        private const val VIRTUAL_DISPLAY_FLAG_DESTROY_CONTENT_ON_REMOVAL = 1 shl 8
        private const val VIRTUAL_DISPLAY_FLAG_TRUSTED = 1 shl 10
        private const val ENGINE_SHIZUKU_UIAUTO = "shizuku_uiautomation"
        private const val ENGINE_ACCESSIBILITY = "accessibility"

        fun resetUnlockLockout() {
            unlockFailedLockout.set(false)
        }
    }

    @Volatile
    private var virtualDisplay: VirtualDisplay? = null
    @Volatile
    private var virtualReader: ImageReader? = null
    @Volatile
    private var virtualDisplayId: Int = -1
    @Volatile
    private var virtualDisplayWidth: Int = 0
    @Volatile
    private var virtualDisplayHeight: Int = 0
    @Volatile
    private var virtualDisplayFlagsUsed: Int = 0
    @Volatile
    private var lastVirtualJpeg: Triple<ByteArray, Int, Int>? = null
    private val mutedVirtualPackages = Collections.synchronizedSet(LinkedHashSet<String>())
    private val genGuard = SnapshotGenerationGuard()

    private data class UiTreeBackend(
        val engine: String,
        val shizuku: IShizukuControl?,
        val a11y: ForgeDockAccessibilityService?
    )

    private fun screenSize(): Pair<Int, Int> {
        val wm = context.getSystemService(Context.WINDOW_SERVICE) as WindowManager
        return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            val b = wm.currentWindowMetrics.bounds
            Pair(b.width(), b.height())
        } else {
            @Suppress("DEPRECATION")
            val dm = DisplayMetrics().also { wm.defaultDisplay.getRealMetrics(it) }
            Pair(dm.widthPixels, dm.heightPixels)
        }
    }

    private fun screenDpi(): Int {
        return context.resources.displayMetrics.densityDpi.coerceIn(160, 640)
    }

    private fun mode(): EngineMode = NodeConfig.load(context).engineMode

    private fun shizuku(): IShizukuControl? {
        if (mode() == EngineMode.ACCESSIBILITY_ONLY) return null
        return ShizukuManager.ensureBound(context)
    }

    private fun a11y(enableOnDemand: Boolean = false): ForgeDockAccessibilityService? {
        val cfg = NodeConfig.load(context)
        if (cfg.engineMode == EngineMode.SHIZUKU_ONLY) return null
        ForgeDockAccessibilityService.instance?.let {
            MeshClientService.markA11yUsed()
            return it
        }
        if (enableOnDemand && cfg.onDemandA11y && !MeshClientService.isA11yManualDisabled()) {
            if (MeshClientService.setAccessibilityEnabled(context, true)) {
                MeshClientService.appendLog("On-demand Accessibility -> ON")
                val deadline = SystemClock.uptimeMillis() + 1600L
                while (SystemClock.uptimeMillis() < deadline) {
                    ForgeDockAccessibilityService.instance?.let { svc ->
                        MeshClientService.markA11yUsed()
                        return svc
                    }
                    Thread.sleep(100)
                }
            }
        }
        return ForgeDockAccessibilityService.instance
    }

    private fun isEngineDisconnectError(t: Throwable?): Boolean {
        var cur = t
        var hops = 0
        while (cur != null && hops < 6) {
            if (cur is DeadObjectException || cur is RemoteException) return true
            val msg = cur.message.orEmpty().lowercase()
            if (
                msg.contains("deadobject") ||
                msg.contains("binder") ||
                msg.contains("remote exception") ||
                msg.contains("service disconnected")
            ) {
                return true
            }
            cur = cur.cause
            hops++
        }
        return false
    }

    private fun buildOutcomeUnknown(
        action: String,
        engine: String,
        displayId: Int,
        detail: String
    ): String {
        return JSONObject().apply {
            put("ok", false)
            put("outcome_unknown", true)
            put("error", "engine_disconnected_after_dispatch")
            put("replay_suppressed", true)
            put("action", action)
            put("engine", engine)
            put("display_id", displayId)
            put("detail", SecretRedactor.redact(detail))
        }.toString()
    }

    private fun buildStaleRefJson(
        refId: String,
        stale: SnapshotGenerationGuard.ValidationResult.Stale
    ): String {
        return JSONObject().apply {
            put("ok", false)
            put("error", "stale_ref")
            put("reason", stale.reason)
            put("ref_id", refId)
            if (stale.refSeq != null) put("ref_seq", stale.refSeq)
            put("current_seq", stale.currentSeq)
            if (!stale.expectedPackage.isNullOrEmpty()) put("expected_package", stale.expectedPackage)
            if (!stale.currentPackage.isNullOrEmpty()) put("current_package", stale.currentPackage)
        }.toString()
    }

    private fun resolveTreeBackend(
        preferredEngine: String? = null,
        allowWakeA11y: Boolean = true
    ): UiTreeBackend? {
        if (preferredEngine == ENGINE_SHIZUKU_UIAUTO) {
            return shizuku()?.let { UiTreeBackend(ENGINE_SHIZUKU_UIAUTO, it, null) }
        }
        if (preferredEngine == ENGINE_ACCESSIBILITY) {
            return a11y(enableOnDemand = allowWakeA11y)?.let { UiTreeBackend(ENGINE_ACCESSIBILITY, null, it) }
        }
        return when (mode()) {
            EngineMode.ACCESSIBILITY_ONLY -> {
                a11y(enableOnDemand = allowWakeA11y)?.let { UiTreeBackend(ENGINE_ACCESSIBILITY, null, it) }
            }
            EngineMode.SHIZUKU_ONLY -> {
                shizuku()?.let { UiTreeBackend(ENGINE_SHIZUKU_UIAUTO, it, null) }
            }
            EngineMode.AUTO -> {
                shizuku()?.let { UiTreeBackend(ENGINE_SHIZUKU_UIAUTO, it, null) }
                    ?: a11y(enableOnDemand = allowWakeA11y)?.let { UiTreeBackend(ENGINE_ACCESSIBILITY, null, it) }
            }
        }
    }

    private fun parseWindowsJson(raw: String): List<SettleConfirmPolicy.WindowSnapshot> {
        if (raw.isBlank()) return emptyList()
        val arr = runCatching { JSONArray(raw) }.getOrNull() ?: return emptyList()
        val out = ArrayList<SettleConfirmPolicy.WindowSnapshot>(arr.length())
        for (i in 0 until arr.length()) {
            val o = arr.optJSONObject(i) ?: continue
            val b = o.optJSONArray("bounds")
            val l = b?.optInt(0, 0) ?: 0
            val t = b?.optInt(1, 0) ?: 0
            val r = b?.optInt(2, 0) ?: 0
            val bt = b?.optInt(3, 0) ?: 0
            out.add(
                SettleConfirmPolicy.WindowSnapshot(
                    id = o.optInt("id", o.optString("window_id", "0").toIntOrNull() ?: 0),
                    type = o.optInt("type", SettleConfirmPolicy.TYPE_APPLICATION),
                    packageName = o.optString("package", o.optString("process", "")),
                    left = l,
                    top = t,
                    right = r,
                    bottom = bt,
                    layer = o.optInt("layer", 0),
                    active = o.optBoolean("active", false)
                )
            )
        }
        return out
    }

    private fun collectWindows(backend: UiTreeBackend?, displayId: Int): List<SettleConfirmPolicy.WindowSnapshot> {
        if (backend == null) return emptyList()
        return if (backend.engine == ENGINE_SHIZUKU_UIAUTO && backend.shizuku != null) {
            try {
                parseWindowsJson(backend.shizuku.uiListWindows(displayId))
            } catch (e: Throwable) {
                if (isEngineDisconnectError(e)) ShizukuManager.invalidate()
                emptyList()
            }
        } else {
            runCatching { backend.a11y?.collectWindowSnapshots(displayId) ?: emptyList() }.getOrDefault(emptyList())
        }
    }

    private fun lastEventUptime(backend: UiTreeBackend?, contentOnly: Boolean): Long {
        if (backend == null) return 0L
        return if (backend.engine == ENGINE_SHIZUKU_UIAUTO && backend.shizuku != null) {
            try {
                backend.shizuku.uiLastEventUptimeMs(contentOnly)
            } catch (e: Throwable) {
                if (isEngineDisconnectError(e)) ShizukuManager.invalidate()
                0L
            }
        } else {
            ForgeDockAccessibilityService.lastA11yEventUptimeMs(contentOnly)
        }
    }

    private fun inspectPageWithBackend(
        backend: UiTreeBackend?,
        screenW: Int,
        screenH: Int,
        pageRegex: Regex?,
        displayId: Int
    ): AccessibilityTreeEngine.PageSensitivity? {
        if (backend == null) return null
        return if (backend.engine == ENGINE_SHIZUKU_UIAUTO && backend.shizuku != null) {
            try {
                val raw = backend.shizuku.uiInspectPage(screenW, screenH, pageRegex?.pattern ?: "", displayId)
                AccessibilityTreeEngine.PageSensitivity.fromJson(runCatching { JSONObject(raw) }.getOrNull())
            } catch (e: Throwable) {
                if (isEngineDisconnectError(e)) ShizukuManager.invalidate()
                null
            }
        } else {
            runCatching { backend.a11y?.inspectPageSensitivity(screenW, screenH, pageRegex, displayId) }.getOrNull()
        }
    }

    private fun hitTestWithBackend(
        backend: UiTreeBackend?,
        px: Float,
        py: Float,
        screenW: Int,
        screenH: Int,
        displayId: Int
    ): AccessibilityTreeEngine.HitTestInfo? {
        if (backend == null) return null
        return if (backend.engine == ENGINE_SHIZUKU_UIAUTO && backend.shizuku != null) {
            try {
                val raw = backend.shizuku.uiHitTest(px, py, screenW, screenH, displayId)
                if (raw.isBlank()) null else AccessibilityTreeEngine.HitTestInfo.fromJson(runCatching { JSONObject(raw) }.getOrNull())
            } catch (e: Throwable) {
                if (isEngineDisconnectError(e)) ShizukuManager.invalidate()
                null
            }
        } else {
            runCatching { backend.a11y?.hitTestNode(px, py, screenW, screenH, displayId) }.getOrNull()
        }
    }

    private fun inspectRefWithBackend(
        backend: UiTreeBackend?,
        refId: String,
        screenW: Int,
        screenH: Int
    ): AccessibilityTreeEngine.HitTestInfo {
        if (backend == null) {
            return AccessibilityTreeEngine.HitTestInfo(found = false, staleReason = "tree_engine_unavailable")
        }
        return if (backend.engine == ENGINE_SHIZUKU_UIAUTO && backend.shizuku != null) {
            try {
                val raw = backend.shizuku.uiInspectRef(refId, screenW, screenH)
                AccessibilityTreeEngine.HitTestInfo.fromJson(runCatching { JSONObject(raw) }.getOrNull())
                    ?: AccessibilityTreeEngine.HitTestInfo(found = false, staleReason = "inspect_ref_parse_error")
            } catch (e: Throwable) {
                if (isEngineDisconnectError(e)) ShizukuManager.invalidate()
                AccessibilityTreeEngine.HitTestInfo(found = false, staleReason = "engine_disconnected")
            }
        } else {
            val svc = backend.a11y
                ?: return AccessibilityTreeEngine.HitTestInfo(found = false, staleReason = "a11y_unavailable")
            runCatching { svc.inspectRef(refId, screenW, screenH) }
                .getOrElse { AccessibilityTreeEngine.HitTestInfo(found = false, staleReason = "a11y_inspect_error") }
        }
    }

    private fun isFocusedPasswordWithBackend(backend: UiTreeBackend?, displayId: Int): Boolean {
        if (backend == null) return false
        return if (backend.engine == ENGINE_SHIZUKU_UIAUTO && backend.shizuku != null) {
            try {
                backend.shizuku.uiIsFocusedPassword(displayId)
            } catch (e: Throwable) {
                if (isEngineDisconnectError(e)) ShizukuManager.invalidate()
                false
            }
        } else {
            runCatching { backend.a11y?.isFocusedNodePassword(displayId) ?: false }.getOrDefault(false)
        }
    }

    private fun collectRefsFromTree(node: JSONObject?, out: MutableList<String>) {
        if (node == null) return
        val r = node.optString("ref_id", "")
        if (r.isNotEmpty()) out.add(r)
        val children = node.optJSONArray("children") ?: return
        for (i in 0 until children.length()) {
            collectRefsFromTree(children.optJSONObject(i), out)
        }
    }

    private fun collectRefsFromFind(findJson: JSONObject, out: MutableList<String>) {
        val matches = findJson.optJSONArray("matches") ?: return
        for (i in 0 until matches.length()) {
            val m = matches.optJSONObject(i) ?: continue
            val ref = m.optString("ref_id", "")
            if (ref.isNotEmpty()) out.add(ref)
            val pRef = m.optString("parent_ref", "")
            if (pRef.isNotEmpty()) out.add(pRef)
            val nearby = m.optJSONArray("nearby_actions")
            if (nearby != null) {
                for (j in 0 until nearby.length()) {
                    val aRef = nearby.optJSONObject(j)?.optString("ref_id", "").orEmpty()
                    if (aRef.isNotEmpty()) out.add(aRef)
                }
            }
        }
    }

    private fun screenSizeForDisplay(displayId: Int): Pair<Int, Int> {
        if (displayId <= 0) return screenSize()
        if (displayId == virtualDisplayId && virtualDisplayWidth > 0 && virtualDisplayHeight > 0) {
            return Pair(virtualDisplayWidth, virtualDisplayHeight)
        }
        val dm = context.getSystemService(Context.DISPLAY_SERVICE) as DisplayManager
        val disp = dm.getDisplay(displayId)
        if (disp != null) {
            val mode = disp.mode
            if (mode != null && mode.physicalWidth > 0 && mode.physicalHeight > 0) {
                return Pair(mode.physicalWidth, mode.physicalHeight)
            }
            @Suppress("DEPRECATION")
            val metrics = DisplayMetrics().also { disp.getRealMetrics(it) }
            if (metrics.widthPixels > 0 && metrics.heightPixels > 0) {
                return Pair(metrics.widthPixels, metrics.heightPixels)
            }
        }
        return screenSize()
    }

    private fun toPixel(normX: Double, normY: Double, displayId: Int = 0): Pair<Float, Float> {
        val (w, h) = screenSizeForDisplay(displayId)
        val px = ((normX.coerceIn(0.0, 1000.0) / 1000.0) * w).toFloat()
        val py = ((normY.coerceIn(0.0, 1000.0) / 1000.0) * h).toFloat()
        return Pair(px, py)
    }

    @Synchronized
    private fun ensureVirtualDisplay(shortEdgeTarget: Int = 720): Int {
        if (virtualDisplay != null && virtualDisplayId > 0) {
            return virtualDisplayId
        }
        val (physW, physH) = screenSize()
        val physDpi = screenDpi()
        val shortEdge = minOf(physW, physH)
        val (vw, vh, vdpi) = if (shortEdge > shortEdgeTarget && shortEdgeTarget >= 360) {
            val scale = shortEdgeTarget.toFloat() / shortEdge.toFloat()
            val nw = ((physW * scale).toInt().coerceAtLeast(360) and 0x7FFFFFFE)
            val nh = ((physH * scale).toInt().coerceAtLeast(360) and 0x7FFFFFFE)
            val ndpi = (physDpi * scale).toInt().coerceIn(160, 480)
            Triple(nw, nh, ndpi)
        } else {
            Triple(physW, physH, physDpi)
        }

        val dm = context.getSystemService(Context.DISPLAY_SERVICE) as DisplayManager
        val reader = ImageReader.newInstance(vw, vh, PixelFormat.RGBA_8888, 2)
        val baseFlags = DisplayManager.VIRTUAL_DISPLAY_FLAG_PUBLIC or
            DisplayManager.VIRTUAL_DISPLAY_FLAG_OWN_CONTENT_ONLY
        val candidateFlags = intArrayOf(
            baseFlags or VIRTUAL_DISPLAY_FLAG_SUPPORTS_TOUCH or VIRTUAL_DISPLAY_FLAG_TRUSTED or VIRTUAL_DISPLAY_FLAG_DESTROY_CONTENT_ON_REMOVAL,
            baseFlags or VIRTUAL_DISPLAY_FLAG_SUPPORTS_TOUCH or VIRTUAL_DISPLAY_FLAG_DESTROY_CONTENT_ON_REMOVAL,
            baseFlags or VIRTUAL_DISPLAY_FLAG_SUPPORTS_TOUCH or VIRTUAL_DISPLAY_FLAG_TRUSTED,
            baseFlags or VIRTUAL_DISPLAY_FLAG_SUPPORTS_TOUCH,
            baseFlags
        )

        var created: VirtualDisplay? = null
        var usedFlags = 0
        var lastError: Throwable? = null
        for (flags in candidateFlags) {
            val attempt = runCatching {
                dm.createVirtualDisplay("PraxLinkVirtual", vw, vh, vdpi, reader.surface, flags)
            }
            val vd = attempt.getOrNull()
            if (vd != null) {
                created = vd
                usedFlags = flags
                break
            }
            lastError = attempt.exceptionOrNull()
        }

        if (created == null) {
            runCatching { reader.close() }
            throw IllegalStateException("Failed to create VirtualDisplay: ${lastError?.message ?: "null"}")
        }

        virtualReader = reader
        virtualDisplay = created
        virtualDisplayId = created.display.displayId
        virtualDisplayWidth = vw
        virtualDisplayHeight = vh
        virtualDisplayFlagsUsed = usedFlags
        lastVirtualJpeg = null
        MeshClientService.appendLog(
            "Created VirtualDisplay #$virtualDisplayId (${vw}x${vh} @${vdpi}dpi, flags=0x${usedFlags.toString(16)})"
        )
        return virtualDisplayId
    }

    @Synchronized
    private fun captureVirtualDisplayJpeg(maxEdge: Int, quality: Int): Triple<ByteArray, Int, Int>? {
        val reader = virtualReader ?: return null
        val image = runCatching { reader.acquireLatestImage() }.getOrNull()
            ?: return lastVirtualJpeg
        val result = try {
            val plane = image.planes.firstOrNull() ?: return lastVirtualJpeg
            val buffer = plane.buffer
            val pixelStride = plane.pixelStride
            val rowStride = plane.rowStride
            val rowPadding = rowStride - pixelStride * image.width
            val paddedW = image.width + (if (pixelStride > 0 && rowPadding > 0) rowPadding / pixelStride else 0)
            val fullBmp = Bitmap.createBitmap(paddedW, image.height, Bitmap.Config.ARGB_8888)
            fullBmp.copyPixelsFromBuffer(buffer)
            val cropped = if (paddedW != image.width) {
                val c = Bitmap.createBitmap(fullBmp, 0, 0, image.width, image.height)
                fullBmp.recycle()
                c
            } else {
                fullBmp
            }
            try {
                compressBitmapToJpeg(cropped, maxEdge, quality)
            } finally {
                cropped.recycle()
            }
        } catch (_: Throwable) {
            lastVirtualJpeg
        } finally {
            runCatching { image.close() }
        }
        if (result != null) {
            lastVirtualJpeg = result
        }
        return result
    }

    private fun muteVirtualPackage(sz: IShizukuControl, pkg: String): Boolean {
        val safePkg = pkg.replace(Regex("[^a-zA-Z0-9._]"), "")
        if (safePkg.isEmpty()) return false
        val out = runCatching {
            sz.execShell("appops set $safePkg PLAY_AUDIO ignore </dev/null >/dev/null 2>&1", 4)
        }.getOrDefault("")
        val ok = out.startsWith("EXIT_CODE:0")
        if (ok) mutedVirtualPackages.add(safePkg)
        return ok
    }

    private fun restoreMutedVirtualPackages(onlyPkg: String? = null): Int {
        val sz = shizuku() ?: return 0
        val safeOnly = onlyPkg?.replace(Regex("[^a-zA-Z0-9._]"), "")?.ifEmpty { null }
        val targets = synchronized(mutedVirtualPackages) {
            if (onlyPkg != null) {
                if (safeOnly != null && safeOnly in mutedVirtualPackages) listOf(safeOnly) else emptyList()
            } else {
                mutedVirtualPackages.toList()
            }
        }
        if (targets.isEmpty()) return 0
        var restored = 0
        for (pkg in targets) {
            val out = runCatching {
                sz.execShell("appops set $pkg PLAY_AUDIO allow </dev/null >/dev/null 2>&1", 4)
            }.getOrDefault("")
            if (out.startsWith("EXIT_CODE:0")) {
                mutedVirtualPackages.remove(pkg)
                restored++
            }
        }
        if (restored > 0) {
            MeshClientService.appendLog("Restored PLAY_AUDIO for $restored virtual-display package(s)")
        }
        return restored
    }

    @Synchronized
    fun releaseVirtualDisplay(): VirtualDisplayReleaseResult {
        val had = virtualDisplay != null
        val targetDisplayId = virtualDisplayId
        var removedTasks = 0
        var remainingTasks = 0
        val fallbackStopped = ArrayList<String>()

        // Layer 2: Drain all RootTasks on the virtual display BEFORE releasing the surface
        // so Android WindowManager never reparents background Activities onto Display 0.
        if (had && targetDisplayId > 0) {
            shizuku()?.let { sz ->
                val initialOut = runCatching { sz.execShell("am stack list", 4) }.getOrDefault("")
                if (initialOut.startsWith("EXIT_CODE:0")) {
                    val tasks = VirtualDisplayTaskParser.parseTasksOnDisplay(initialOut, targetDisplayId)
                    val removeCmd = VirtualDisplayTaskParser.buildRemoveCommand(tasks.map { it.rootTaskId })
                    if (removeCmd != null) {
                        val removeOut = runCatching { sz.execShell(removeCmd, 5) }.getOrDefault("")
                        runCatching { Thread.sleep(120) }

                        val verifyOut = runCatching { sz.execShell("am stack list", 4) }.getOrDefault("")
                        if (verifyOut.startsWith("EXIT_CODE:0")) {
                            val leftovers = VirtualDisplayTaskParser.parseTasksOnDisplay(verifyOut, targetDisplayId)
                            removedTasks = (tasks.size - leftovers.size).coerceAtLeast(0)
                            if (leftovers.isNotEmpty()) {
                                val primaryVisible = VirtualDisplayTaskParser.parseVisiblePackagesOnDisplay(verifyOut, 0)
                                val excluded = primaryVisible + context.packageName
                                val stopTargets = VirtualDisplayTaskParser.selectFallbackStopPackages(leftovers, excluded)
                                for (pkg in stopTargets) {
                                    val stopOut = runCatching {
                                        sz.execShell("am force-stop $pkg </dev/null >/dev/null 2>&1", 4)
                                    }.getOrDefault("")
                                    if (stopOut.startsWith("EXIT_CODE:0")) {
                                        fallbackStopped.add(pkg)
                                    }
                                }
                                if (fallbackStopped.isNotEmpty()) {
                                    runCatching { Thread.sleep(80) }
                                    val finalOut = runCatching { sz.execShell("am stack list", 4) }.getOrDefault("")
                                    remainingTasks = if (finalOut.startsWith("EXIT_CODE:0")) {
                                        VirtualDisplayTaskParser.parseTasksOnDisplay(finalOut, targetDisplayId).size
                                    } else {
                                        leftovers.size
                                    }
                                } else {
                                    remainingTasks = leftovers.size
                                }
                            }
                        } else if (removeOut.startsWith("EXIT_CODE:0")) {
                            removedTasks = tasks.size
                        }
                    }
                }
            }
        }

        runCatching { virtualDisplay?.release() }
        runCatching { virtualReader?.close() }
        virtualDisplay = null
        virtualReader = null
        virtualDisplayId = -1
        virtualDisplayWidth = 0
        virtualDisplayHeight = 0
        virtualDisplayFlagsUsed = 0
        lastVirtualJpeg = null

        // Restore PLAY_AUDIO after the display is released so background apps cannot leak audio.
        val restoredAudio = restoreMutedVirtualPackages()
        if (had) {
            MeshClientService.appendLog(
                "Released VirtualDisplay #$targetDisplayId (removedTasks=$removedTasks, remainingTasks=$remainingTasks, fallbackStopped=${fallbackStopped.size})"
            )
        }
        return VirtualDisplayReleaseResult(
            released = had,
            displayId = targetDisplayId,
            removedTasks = removedTasks,
            remainingTasks = remainingTasks,
            fallbackStopped = fallbackStopped,
            restoredAudioPackages = restoredAudio,
        )
    }

    private fun resolveDisplayId(args: JSONObject): Int {
        if (args.optBoolean("virtual_display", false)) {
            return ensureVirtualDisplay()
        }
        val screen = args.optInt("screen", 0)
        return when {
            screen <= 0 -> 0
            screen == 1 -> ensureVirtualDisplay()
            else -> screen
        }
    }

    private fun ensureScreenReady(displayId: Int, allowUnlock: Boolean = true): Boolean {
        if (displayId > 0) return true
        val pm = context.getSystemService(Context.POWER_SERVICE) as PowerManager
        val km = context.getSystemService(Context.KEYGUARD_SERVICE) as KeyguardManager

        if (!km.isKeyguardLocked) {
            unlockFailedLockout.set(false)
        }

        val sz = shizuku() ?: return pm.isInteractive && !km.isKeyguardLocked

        if (!pm.isInteractive) {
            sz.injectKeyEvent(KeyEvent.KEYCODE_WAKEUP)
            for (step in 0 until 15) {
                Thread.sleep(100)
                if (pm.isInteractive) break
            }
            // Extra settle so OEM lockscreens (e.g. HyperOS/MIUI) finish drawing before swipe
            Thread.sleep(650)
        }

        if (allowUnlock && km.isKeyguardLocked) {
            val cfg = NodeConfig.load(context)
            if (cfg.autoUnlock && !unlockFailedLockout.get()) {
                val pin = NodeConfig.loadUnlockPin(context)
                if (!pin.isNullOrEmpty()) {
                    SecretRedactor.register(pin)
                    val (sx1, sy1) = toPixel(500.0, 780.0)
                    val (sx2, sy2) = toPixel(500.0, 220.0)
                    sz.injectSwipeHuman(sx1, sy1, sx2, sy2, 380, 0, 0)
                    Thread.sleep(650)
                    sz.unlockWithPin(pin)
                    // Poll up to 2000ms to accommodate slower OEM unlock animations (e.g. HyperOS/MIUI)
                    for (step in 0 until 20) {
                        Thread.sleep(100)
                        if (!km.isKeyguardLocked) break
                    }
                    if (km.isKeyguardLocked) {
                        unlockFailedLockout.set(true)
                        MeshClientService.appendLog("Auto-unlock failed; paused to prevent PIN lockout")
                        return false
                    }
                    MeshClientService.appendLog("Auto-unlocked screen")
                }
            }
        }
        return !km.isKeyguardLocked
    }

    fun execute(tool: String, args: JSONObject): String {
        val raw = try {
            when (tool) {
                "ops_sys_info" -> execSysInfo(args)
                "pc_window_list" -> execWindowList()
                "desktop_screenshot", "pc_screenshot" -> execScreenshot(args).toString()
                "desktop_snapshot" -> execSnapshot(args)
                "desktop_find" -> execFind(args)
                "desktop_wait_for" -> execWaitFor(args)
                "desktop_focus_window" -> execFocusWindow(args)
                "desktop_click_at" -> execClickAt(args)
                "desktop_click" -> execClickRef(args)
                "desktop_scroll_at" -> execScrollAt(args)
                "desktop_drag" -> execDrag(args)
                "desktop_type", "desktop_input_paste" -> execInputText(args)
                "desktop_press" -> execPress(args)
                "desktop_batch" -> execBatch(args)
                "desktop_list_apps" -> execListApps(args)
                "desktop_close_app" -> execCloseApp(args)
                "desktop_notifications" -> execNotifications(args)
                "pc_open" -> execOpen(args)
                "pc_notify" -> execNotify(args)
                "pc_clipboard" -> execClipboard(args)
                "shell_exec" -> execShell(args)
                else -> throw IllegalArgumentException("Unsupported tool on Android node: $tool")
            }
        } catch (e: IllegalStateException) {
            val redactedMsg = SecretRedactor.redact(e.message ?: e.javaClass.simpleName)
            if (redactedMsg != e.message) throw IllegalStateException(redactedMsg)
            throw e
        } catch (e: IllegalArgumentException) {
            val redactedMsg = SecretRedactor.redact(e.message ?: e.javaClass.simpleName)
            if (redactedMsg != e.message) throw IllegalArgumentException(redactedMsg)
            throw e
        }
        return SecretRedactor.redact(raw)
    }

    private fun thermalStatusName(status: Int): String {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) return "UNSUPPORTED"
        return when (status) {
            PowerManager.THERMAL_STATUS_NONE -> "NONE"
            PowerManager.THERMAL_STATUS_LIGHT -> "LIGHT"
            PowerManager.THERMAL_STATUS_MODERATE -> "MODERATE"
            PowerManager.THERMAL_STATUS_SEVERE -> "SEVERE"
            PowerManager.THERMAL_STATUS_CRITICAL -> "CRITICAL"
            PowerManager.THERMAL_STATUS_EMERGENCY -> "EMERGENCY"
            PowerManager.THERMAL_STATUS_SHUTDOWN -> "SHUTDOWN"
            else -> "UNKNOWN($status)"
        }
    }

    private fun currentThermalInfo(): Pair<Int, String> {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) return Pair(-1, "UNSUPPORTED")
        val pm = context.getSystemService(Context.POWER_SERVICE) as PowerManager
        val code = runCatching { pm.currentThermalStatus }.getOrDefault(-1)
        return Pair(code, thermalStatusName(code))
    }

    fun isThermalSevere(): Pair<Boolean, String> {
        val (code, name) = currentThermalInfo()
        return Pair(MjpegStreamSpec.isThermalThrottled(code), name)
    }

    fun captureStreamJpegFrame(displayIdArg: Int, maxEdge: Int, quality: Int): ByteArray? {
        val clampedEdge = maxEdge.coerceIn(MjpegStreamSpec.MIN_MAX_EDGE, MjpegStreamSpec.MAX_MAX_EDGE)
        val clampedQuality = quality.coerceIn(MjpegStreamSpec.MIN_QUALITY, MjpegStreamSpec.MAX_QUALITY)
        val displayId = when {
            displayIdArg <= 0 -> 0
            displayIdArg == 1 -> ensureVirtualDisplay()
            else -> displayIdArg
        }

        // 1. Prefer Shizuku direct JPEG capture (zero Base64, Bitmap recycled in ShizukuUserService)
        shizuku()?.let { sz ->
            val jpegBytes = try {
                sz.takeScreenshotJpegDisplay(clampedEdge, clampedQuality, displayId)
            } catch (e: Throwable) {
                if (isEngineDisconnectError(e)) ShizukuManager.invalidate()
                null
            }
            if (jpegBytes != null && jpegBytes.isNotEmpty()) {
                return jpegBytes
            }
        }

        // 2. VirtualDisplay ImageReader fallback
        if (displayId > 0 && displayId == virtualDisplayId) {
            captureVirtualDisplayJpeg(clampedEdge, clampedQuality)?.let { (jpeg, _, _) ->
                if (jpeg.isNotEmpty()) return jpeg
            }
        }

        // 3. AccessibilityService fallback (Android 11+)
        if (displayId <= 0) {
            a11y(enableOnDemand = true)?.takeScreenshotJpeg(clampedEdge, clampedQuality)?.let { (jpeg, _, _) ->
                if (jpeg.isNotEmpty()) return jpeg
            }
        }
        return null
    }

    private fun readBatteryTempC(battIntent: Intent?): Double? {
        val raw = battIntent?.getIntExtra(BatteryManager.EXTRA_TEMPERATURE, Int.MIN_VALUE) ?: Int.MIN_VALUE
        if (raw == Int.MIN_VALUE || raw <= -500 || raw >= 2000) return null
        return Math.round(raw.toDouble()) / 10.0
    }

    private fun execSysInfo(args: JSONObject = JSONObject()): String {
        val am = context.getSystemService(Context.ACTIVITY_SERVICE) as ActivityManager
        val mi = ActivityManager.MemoryInfo().also { am.getMemoryInfo(it) }
        val totalMb = mi.totalMem / (1024 * 1024)
        val availMb = mi.availMem / (1024 * 1024)
        val usedMb = (totalMb - availMb).coerceAtLeast(0)
        val stat = StatFs(context.filesDir.path)
        val totalGb = stat.totalBytes / (1024.0 * 1024.0 * 1024.0)
        val availGb = stat.availableBytes / (1024.0 * 1024.0 * 1024.0)
        val (w, h) = screenSize()
        val pm = context.getSystemService(Context.POWER_SERVICE) as PowerManager
        val km = context.getSystemService(Context.KEYGUARD_SERVICE) as KeyguardManager
        val cfg = NodeConfig.load(context)

        val battIntent = context.registerReceiver(null, IntentFilter(Intent.ACTION_BATTERY_CHANGED))
        val level = battIntent?.getIntExtra(BatteryManager.EXTRA_LEVEL, -1) ?: -1
        val scale = battIntent?.getIntExtra(BatteryManager.EXTRA_SCALE, 100) ?: 100
        val batteryPct = if (level >= 0 && scale > 0) (level * 100 / scale) else -1
        val batteryTempC = readBatteryTempC(battIntent)
        val (thermalCode, thermalName) = currentThermalInfo()
        val sz = shizuku()
        val uiAutoReady = if (sz != null) {
            runCatching { sz.isUiAutomationReady() }.getOrDefault(false)
        } else false

        return JSONObject().apply {
            put("hostname", "${Build.MANUFACTURER} ${Build.MODEL}")
            put("os_name", "Android")
            put("os_version", "${Build.VERSION.RELEASE} (API ${Build.VERSION.SDK_INT})")
            put("app_version", BuildConfig.VERSION_NAME)
            put("arch", Build.SUPPORTED_ABIS.firstOrNull() ?: "arm64-v8a")
            put("uptime_sec", SystemClock.elapsedRealtime() / 1000L)
            put("screen", "${w}x${h}")
            put("screen_interactive", pm.isInteractive)
            put("screen_locked", km.isKeyguardLocked)
            put("battery_pct", batteryPct)
            if (batteryTempC != null) put("battery_temp_c", batteryTempC)
            put("thermal_status", thermalName)
            put("thermal_status_code", thermalCode)
            put("engine_mode", cfg.engineMode.name)
            put("shizuku_ready", sz != null)
            put("ui_automation_ready", uiAutoReady)
            put("accessibility_ready", ForgeDockAccessibilityService.instance != null)
            put("a11y_manual_disabled", MeshClientService.isA11yManualDisabled())
            put("notification_listener_granted", PraxLinkNotificationListenerService.isPermissionGranted(context))
            put("notification_listener_ready", PraxLinkNotificationListenerService.isConnected())
            put("notification_buffer_count", PraxLinkNotificationListenerService.buffer.size())
            put("on_demand_a11y", cfg.onDemandA11y)
            put("auto_unlock_ready", cfg.autoUnlock && cfg.hasUnlockPin && !unlockFailedLockout.get())
            put("keep_connected", NodeConfig.shouldKeepConnected(context))
            put("last_inbound_age_ms", MeshClientService.lastInboundAgeMs())
            put("snapshot_seq", genGuard.currentSeq(0))
            put("virtual_display_id", virtualDisplayId)
            if (virtualDisplayId > 0) {
                put("virtual_display_size", "${virtualDisplayWidth}x${virtualDisplayHeight}")
                put("virtual_display_flags", "0x${virtualDisplayFlagsUsed.toString(16)}")
            }
            put("virtual_display_muted_packages", JSONArray().apply {
                synchronized(mutedVirtualPackages) { mutedVirtualPackages.forEach { put(it) } }
            })
            put("cpu", JSONObject().apply {
                put("cores", Runtime.getRuntime().availableProcessors())
                put("global_usage_pct", 0.0)
                put("load_avg", JSONArray().put(0).put(0).put(0))
            })
            put("memory", JSONObject().apply {
                put("total_mb", totalMb)
                put("used_mb", usedMb)
                put("available_mb", availMb)
                put("usage_pct", if (totalMb > 0) (usedMb * 100.0 / totalMb) else 0.0)
                put("swap_total_mb", 0)
                put("swap_used_mb", 0)
            })
            put("disks", JSONArray().put(JSONObject().apply {
                put("name", "internal")
                put("mount_point", "/data")
                put("fs", "f2fs/ext4")
                put("total_gb", Math.round(totalGb * 10.0) / 10.0)
                put("available_gb", Math.round(availGb * 10.0) / 10.0)
                put("usage_pct", if (totalGb > 0) Math.round(((totalGb - availGb) / totalGb) * 1000.0) / 10.0 else 0.0)
            }))
            val topReq = args.optInt("top_processes", 5).coerceIn(0, 2000)
            val (totalProcs, procArr) = collectAndroidProcesses(topReq)
            put("total_processes", totalProcs)
            put("top_processes", procArr)
        }.toString()
    }

    private fun collectAndroidProcesses(limit: Int): Pair<Int, JSONArray> {
        val out = JSONArray()
        val sz = shizuku() ?: return 0 to out
        val raw = runCatching { sz.execShell("ps -A -o PID,RSS,%CPU,NAME", 5) }.getOrNull().orEmpty()
        if (raw.isBlank()) return 0 to out
        val list = mutableListOf<Triple<Int, Double, JSONObject>>()
        for (line in raw.lineSequence()) {
            val cols = line.trim().split(Regex("\\s+"))
            if (cols.size < 4) continue
            val pid = cols[0].toIntOrNull() ?: continue
            val rssKb = cols[1].toDoubleOrNull() ?: 0.0
            val cpuPct = cols[2].toDoubleOrNull() ?: 0.0
            val name = cols.subList(3, cols.size).joinToString(" ")
            val memMb = Math.round((rssKb / 1024.0) * 10.0) / 10.0
            val obj = JSONObject().apply {
                put("pid", pid)
                put("name", name)
                put("cpu_pct", Math.round(cpuPct * 10.0) / 10.0)
                put("mem_mb", memMb)
            }
            list.add(Triple(pid, memMb, obj))
        }
        list.sortByDescending { it.second }
        val takeN = if (limit == 0) list.size.coerceAtMost(2000) else limit.coerceAtMost(list.size)
        for (i in 0 until takeN) {
            out.put(list[i].third)
        }
        return list.size to out
    }

    private fun execWindowList(): String {
        // 1. Prefer Shizuku UiAutomation window list (zero system Accessibility required)
        if (mode() != EngineMode.ACCESSIBILITY_ONLY) {
            shizuku()?.let { sz ->
                try {
                    val raw = sz.uiListWindows(0)
                    val arr = JSONArray(raw)
                    if (arr.length() > 0) return arr.toString()
                } catch (e: Throwable) {
                    if (isEngineDisconnectError(e)) {
                        ShizukuManager.invalidate()
                        MeshClientService.appendLog("Shizuku disconnected during window_list; falling back")
                    }
                }
            }
        }

        // 2. Fallback to live Accessibility windows if connected
        ForgeDockAccessibilityService.instance?.let { svc ->
            val arr = runCatching { svc.listWindowsJson(0) }.getOrNull()
            if (arr != null && arr.length() > 0) return arr.toString()
        }

        // 3. Fallback to Shizuku dumpsys window visible-apps
        val arr = JSONArray()
        val seen = HashSet<String>()
        shizuku()?.let { sz ->
            val raw = runCatching { sz.execShell("dumpsys window visible-apps", 5) }.getOrNull().orEmpty()
            val regex = Regex("""u0\s+([a-zA-Z0-9._]+)/([a-zA-Z0-9._$]+)""")
            for (m in regex.findAll(raw)) {
                val pkg = m.groupValues[1]
                val act = m.groupValues[2]
                val key = "$pkg/$act"
                if (seen.add(key)) {
                    arr.put(JSONObject().apply {
                        put("pid", 0)
                        put("process", pkg)
                        put("title", act)
                    })
                }
            }
        }
        return arr.toString()
    }

    private fun saveScreenshotIfRequested(jpegBytes: ByteArray, outputPath: String, out: JSONObject) {
        if (outputPath.isEmpty()) return
        val target = File(outputPath)
        val directOk = runCatching {
            target.parentFile?.mkdirs()
            target.writeBytes(jpegBytes)
            true
        }.getOrDefault(false)
        if (directOk) {
            out.put("saved_path", target.absolutePath)
            return
        }
        val tmpDir = context.externalCacheDir ?: context.cacheDir
        val tmp = File(tmpDir, "fd_shot_${System.currentTimeMillis()}.jpg")
        runCatching {
            tmp.writeBytes(jpegBytes)
            val qTmp = "'" + tmp.absolutePath.replace("'", "'\\''") + "'"
            val qDst = "'" + outputPath.replace("'", "'\\''") + "'"
            val parentDir = target.parent
            val mkdirCmd = if (!parentDir.isNullOrEmpty()) {
                "mkdir -p '" + parentDir.replace("'", "'\\''") + "' && "
            } else ""
            val sz = shizuku() ?: throw IllegalStateException("Shizuku unavailable for output_path fallback")
            sz.execShell("${mkdirCmd}cp $qTmp $qDst && chmod 644 $qDst", 5)
            out.put("saved_path", outputPath)
        }.onFailure { e ->
            out.put("save_error", e.message ?: "write failed")
        }
        runCatching { tmp.delete() }
    }

    private fun execScreenshot(args: JSONObject): JSONObject {
        val reqMaxEdge = args.optInt("max_edge", 1280).coerceIn(240, 4096)
        val reqQuality = args.optInt("jpeg_quality", 72).coerceIn(20, 95)
        val hasCrop = args.optJSONArray("crop")?.length() == 4
        val maxEdge = if (hasCrop) maxOf(reqMaxEdge, 1280) else reqMaxEdge
        val quality = if (hasCrop) maxOf(reqQuality, 80) else reqQuality
        val outputPath = args.optString("output_path", "").trim()
        val displayId = resolveDisplayId(args)
        ensureScreenReady(displayId, allowUnlock = true)

        // 1. Prefer Shizuku in-process JPEG screencap
        shizuku()?.let { sz ->
            val jpegBytes = try {
                sz.takeScreenshotJpegDisplay(maxEdge, quality, displayId)
            } catch (e: Throwable) {
                if (isEngineDisconnectError(e)) ShizukuManager.invalidate()
                null
            }
            if (jpegBytes != null && jpegBytes.isNotEmpty()) {
                val opts = BitmapFactory.Options().apply { inJustDecodeBounds = true }
                BitmapFactory.decodeByteArray(jpegBytes, 0, jpegBytes.size, opts)
                val w = opts.outWidth.coerceAtLeast(1)
                val h = opts.outHeight.coerceAtLeast(1)
                return JSONObject().apply {
                    put("status", "ok")
                    put("engine", "shizuku")
                    put("display_id", displayId)
                    put("coord_space", "0..1000")
                    put("width", w)
                    put("height", h)
                    put("base64", Base64.encodeToString(jpegBytes, Base64.NO_WRAP))
                    saveScreenshotIfRequested(jpegBytes, outputPath, this)
                }
            }
        }

        // 2. VirtualDisplay ImageReader fallback
        if (displayId > 0 && displayId == virtualDisplayId) {
            captureVirtualDisplayJpeg(maxEdge, quality)?.let { (jpeg, w, h) ->
                return JSONObject().apply {
                    put("status", "ok")
                    put("engine", "virtual_image_reader")
                    put("display_id", displayId)
                    put("coord_space", "0..1000")
                    put("width", w)
                    put("height", h)
                    put("base64", Base64.encodeToString(jpeg, Base64.NO_WRAP))
                    saveScreenshotIfRequested(jpeg, outputPath, this)
                }
            }
        }

        // 3. Fallback to Android 11+ AccessibilityService.takeScreenshot
        if (displayId <= 0) {
            a11y(enableOnDemand = true)?.takeScreenshotJpeg(maxEdge, quality)?.let { (jpeg, w, h) ->
                return JSONObject().apply {
                    put("status", "ok")
                    put("engine", "accessibility")
                    put("display_id", 0)
                    put("coord_space", "0..1000")
                    put("width", w)
                    put("height", h)
                    put("base64", Base64.encodeToString(jpeg, Base64.NO_WRAP))
                    saveScreenshotIfRequested(jpeg, outputPath, this)
                }
            }
        }

        throw IllegalStateException(
            if (displayId > 0) "Screenshot unavailable for virtual display #$displayId (no rendered frame yet and screencap returned empty)"
            else "Screenshot unavailable: authorize Shizuku (recommended) or enable Accessibility Service (Android 11+)"
        )
    }

    private fun maybeAttachPostScreenshot(
        result: JSONObject,
        args: JSONObject,
        defaultWaitMs: Int,
        overrideDisplayId: Int? = null
    ): String {
        val wantShot = args.optBoolean("return_screenshot", false)
        val wantSnap = args.optBoolean("return_snapshot", false)
        if (wantShot || wantSnap) {
            val obsArgs = if (
                overrideDisplayId != null &&
                overrideDisplayId > 0 &&
                !args.has("screen") &&
                !args.optBoolean("virtual_display", false)
            ) {
                JSONObject(args.toString()).apply { put("screen", overrideDisplayId) }
            } else {
                args
            }
            val waitMs = obsArgs.optInt("post_action_wait_ms", defaultWaitMs).coerceIn(0, 5000)
            if (waitMs > 0) Thread.sleep(waitMs.toLong())
            if (wantShot) {
                runCatching { execScreenshot(obsArgs) }.onSuccess { shot ->
                    result.put("post_action_screenshot", shot)
                }
            }
            if (wantSnap) {
                runCatching { JSONObject(execSnapshot(obsArgs)) }.onSuccess { snap ->
                    result.put("post_action_snapshot", snap)
                }
            }
        }
        return result.toString()
    }

    private fun finalizeSnapshotResponse(
        snap: JSONObject,
        backend: UiTreeBackend,
        effDisplayId: Int,
        effW: Int,
        effH: Int
    ): String {
        val seq = genGuard.nextSeq()
        val refs = ArrayList<String>(64)
        collectRefsFromTree(snap.optJSONObject("tree"), refs)
        val windows = collectWindows(backend, effDisplayId)
        val winSig = SettleConfirmPolicy.computeWindowSignature(windows, effW, effH)
        genGuard.recordGeneration(
            displayId = effDisplayId,
            seq = seq,
            packageName = snap.optString("package", "unknown"),
            frameHash = snap.optString("frame_hash", ""),
            windowSignature = winSig,
            engine = backend.engine,
            refIds = refs
        )
        snap.put("seq", seq)
        snap.put("engine", backend.engine)
        return snap.toString()
    }

    private fun execSnapshot(args: JSONObject): String {
        val displayId = resolveDisplayId(args)
        val maxDepth = args.optInt("max_depth", 10).coerceIn(1, 25)
        val interactiveOnly = args.optBoolean("interactive_only", true)
        val compact = args.optBoolean("compact", true)
        val rootRef = args.optString("root_ref", "").ifBlank { null }
        val previousFrame = args.optString("previous_frame", "").ifBlank { null }
        val visibleOnly = args.optBoolean("visible_only", true)
        val textLimit = args.optInt("text_limit", 256).coerceIn(16, 4000)
        val rawMaxNodes = if (args.has("max_tree_nodes")) {
            args.optInt("max_tree_nodes", 250)
        } else {
            args.optInt("max_elements", 250)
        }
        val maxTreeNodes = rawMaxNodes.coerceIn(10, 2000)

        val rootMeta = rootRef?.let { genGuard.getRef(it) }
        val preferredEngine = rootMeta?.engine
        val effDisplayIdFromMeta = rootMeta?.displayId ?: displayId

        // 1. Prefer Shizuku UiAutomation (zero System Accessibility required) in AUTO / SHIZUKU_ONLY
        if (mode() != EngineMode.ACCESSIBILITY_ONLY && preferredEngine != ENGINE_ACCESSIBILITY) {
            shizuku()?.let { sz ->
                val effDisplayId = effDisplayIdFromMeta
                ensureScreenReady(effDisplayId, allowUnlock = true)
                val (effW, effH) = screenSizeForDisplay(effDisplayId)
                try {
                    val raw = sz.uiCaptureSnapshot(
                        effW, effH, maxDepth, interactiveOnly, compact,
                        rootRef ?: "", previousFrame ?: "", visibleOnly,
                        effDisplayId, textLimit, maxTreeNodes
                    )
                    val snap = JSONObject(raw)
                    val emptyVirtual = effDisplayId > 0 && snap.optInt("element_count", 0) == 0 && mode() == EngineMode.AUTO
                    if (!emptyVirtual) {
                        val backend = UiTreeBackend(ENGINE_SHIZUKU_UIAUTO, sz, null)
                        return finalizeSnapshotResponse(snap, backend, effDisplayId, effW, effH)
                    }
                    MeshClientService.appendLog("UiAutomation virtual display #$effDisplayId empty; falling back to A11y")
                } catch (e: Throwable) {
                    if (isEngineDisconnectError(e)) {
                        ShizukuManager.invalidate()
                        MeshClientService.appendLog("Shizuku disconnected during snapshot; falling back")
                    } else if (preferredEngine == ENGINE_SHIZUKU_UIAUTO) {
                        throw e
                    } else {
                        MeshClientService.appendLog("UiAutomation snapshot fallback: ${e.message}")
                    }
                }
            }
        }

        // 2. AccessibilityService path (AUTO fallback or ACCESSIBILITY_ONLY)
        if (mode() != EngineMode.SHIZUKU_ONLY) {
            a11y(enableOnDemand = true)?.let { svc ->
                val effDisplayId = rootRef?.let { svc.getCachedRef(it)?.displayId } ?: effDisplayIdFromMeta
                ensureScreenReady(effDisplayId, allowUnlock = true)
                val (effW, effH) = screenSizeForDisplay(effDisplayId)
                val snap = svc.captureSnapshot(
                    effW, effH, maxDepth, interactiveOnly, compact,
                    rootRef, previousFrame, visibleOnly, effDisplayId, textLimit, maxTreeNodes
                )
                val backend = UiTreeBackend(ENGINE_ACCESSIBILITY, null, svc)
                return finalizeSnapshotResponse(snap, backend, effDisplayId, effW, effH)
            }
        }

        // 3. Shizuku Stealth XML fallback (display 0 only)
        if (displayId > 0) {
            throw IllegalStateException("Virtual display #$displayId snapshot requires Shizuku UiAutomation or Accessibility Service (Android 11+)")
        }
        ensureScreenReady(0, allowUnlock = true)
        shizuku()?.let { sz ->
            val xml = sz.dumpUiXml()
            val xmlCharLimit = (textLimit * maxTreeNodes.coerceAtMost(200)).coerceAtMost(24000)
            val truncated = xml.length > xmlCharLimit
            val seq = genGuard.nextSeq()
            return JSONObject().apply {
                put("engine", "shizuku_uiautomator")
                put("display_id", 0)
                put("seq", seq)
                put("tree_status", if (xml.contains("<node")) "rich" else "empty")
                put("coord_space", "0..1000")
                put("truncated", truncated)
                put("limits", JSONObject().apply {
                    put("text_limit", textLimit)
                    put("max_tree_nodes", maxTreeNodes)
                })
                put("xml", xml.take(xmlCharLimit))
            }.toString()
        }

        throw IllegalStateException("Neither Shizuku UiAutomation nor Accessibility Service is active")
    }

    private fun finalizeFindResponse(
        findJson: JSONObject,
        backend: UiTreeBackend,
        effDisplayId: Int,
        effW: Int,
        effH: Int
    ): JSONObject {
        val seq = genGuard.nextSeq()
        val refs = ArrayList<String>(32)
        collectRefsFromFind(findJson, refs)
        val windows = collectWindows(backend, effDisplayId)
        val winSig = SettleConfirmPolicy.computeWindowSignature(windows, effW, effH)
        genGuard.recordGeneration(
            displayId = effDisplayId,
            seq = seq,
            packageName = findJson.optString("package", "unknown"),
            frameHash = "",
            windowSignature = winSig,
            engine = backend.engine,
            refIds = refs
        )
        findJson.put("seq", seq)
        findJson.put("engine", backend.engine)
        return findJson
    }

    private fun execFindJson(args: JSONObject): Pair<JSONObject, UiTreeBackend> {
        val displayId = resolveDisplayId(args)
        val text = args.optString("text", "").ifBlank { null }
        val name = args.optString("name", "").ifBlank { null }
        val description = args.optString("description", "").ifBlank { null }
        val role = args.optString("role", "").ifBlank { null }
        val nativeId = args.optString("native_id", "").ifBlank { null }
        val exact = args.optBoolean("exact", false)
        val rootRef = args.optString("root_ref", "").ifBlank { null }
        val limit = args.optInt("limit", 20).coerceIn(1, 100)
        val first = args.optBoolean("first", false)
        val countOnly = args.optBoolean("count", false)
        val visibleOnly = args.optBoolean("visible_only", true)
        val includeContext = args.optBoolean("include_context", true)
        val nearText = args.optString("near_text", "").ifBlank { null }

        val rootMeta = rootRef?.let { genGuard.getRef(it) }
        val preferredEngine = rootMeta?.engine
        val effDisplayIdFromMeta = rootMeta?.displayId ?: displayId

        // 1. Prefer Shizuku UiAutomation
        if (mode() != EngineMode.ACCESSIBILITY_ONLY && preferredEngine != ENGINE_ACCESSIBILITY) {
            shizuku()?.let { sz ->
                val effDisplayId = effDisplayIdFromMeta
                ensureScreenReady(effDisplayId, allowUnlock = true)
                val (effW, effH) = screenSizeForDisplay(effDisplayId)
                try {
                    val raw = sz.uiFindElements(
                        effW, effH,
                        text ?: "", name ?: "", description ?: "", role ?: "", nativeId ?: "",
                        exact, rootRef ?: "", limit, first, countOnly, visibleOnly, includeContext,
                        nearText ?: "", effDisplayId
                    )
                    val obj = JSONObject(raw)
                    val backend = UiTreeBackend(ENGINE_SHIZUKU_UIAUTO, sz, null)
                    val finalized = if (countOnly) {
                        obj.put("engine", backend.engine)
                        obj
                    } else {
                        finalizeFindResponse(obj, backend, effDisplayId, effW, effH)
                    }
                    return finalized to backend
                } catch (e: Throwable) {
                    if (isEngineDisconnectError(e)) {
                        ShizukuManager.invalidate()
                        MeshClientService.appendLog("Shizuku disconnected during desktop_find; falling back")
                    } else if (preferredEngine == ENGINE_SHIZUKU_UIAUTO) {
                        throw e
                    } else {
                        MeshClientService.appendLog("UiAutomation find fallback: ${e.message}")
                    }
                }
            }
        }

        // 2. AccessibilityService fallback
        val svc = a11y(enableOnDemand = true)
            ?: throw IllegalStateException("desktop_find requires Shizuku UiAutomation or Accessibility Service")
        val effDisplayId = rootRef?.let { svc.getCachedRef(it)?.displayId } ?: effDisplayIdFromMeta
        ensureScreenReady(effDisplayId, allowUnlock = true)
        val (effW, effH) = screenSizeForDisplay(effDisplayId)
        val obj = svc.findElements(
            screenW = effW,
            screenH = effH,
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
            displayId = effDisplayId
        )
        val backend = UiTreeBackend(ENGINE_ACCESSIBILITY, null, svc)
        val finalized = if (countOnly) {
            obj.put("engine", backend.engine)
            obj
        } else {
            finalizeFindResponse(obj, backend, effDisplayId, effW, effH)
        }
        return finalized to backend
    }

    private fun execFind(args: JSONObject): String = execFindJson(args).first.toString()

    private fun waitForCondition(
        untilText: String?,
        untilGone: String?,
        untilFrameChanged: String?,
        timeoutMs: Int,
        maxDepth: Int,
        returnSnapshot: Boolean,
        displayId: Int = 0
    ): JSONObject {
        ensureScreenReady(displayId, allowUnlock = true)
        val started = SystemClock.uptimeMillis()
        val deadline = started + timeoutMs.coerceIn(100, 15000).toLong()
        var delayMs = 150L
        var lastHash = ""

        while (true) {
            var matchedSnap: JSONObject? = null
            val matched = if (!untilText.isNullOrBlank()) {
                val findArgs = JSONObject().apply {
                    put("text", untilText)
                    put("first", true)
                    put("count", true)
                    if (displayId > 0) put("screen", displayId)
                }
                val res = execFindJson(findArgs).first
                res.optInt("total_matches", 0) > 0
            } else if (!untilGone.isNullOrBlank()) {
                val findArgs = JSONObject().apply {
                    put("text", untilGone)
                    put("first", true)
                    put("count", true)
                    if (displayId > 0) put("screen", displayId)
                }
                val res = execFindJson(findArgs).first
                res.optInt("total_matches", 0) == 0
            } else if (!untilFrameChanged.isNullOrBlank()) {
                val snapArgs = JSONObject().apply {
                    put("max_depth", maxDepth)
                    put("interactive_only", false)
                    put("compact", true)
                    if (displayId > 0) put("screen", displayId)
                }
                val snap = JSONObject(execSnapshot(snapArgs))
                lastHash = snap.optString("frame_hash", "")
                val changed = lastHash.isNotEmpty() && lastHash != untilFrameChanged
                if (changed && returnSnapshot) matchedSnap = snap
                changed
            } else {
                throw IllegalArgumentException("desktop_wait_for requires until_text, until_gone, or until_frame_changed")
            }

            if (matched) {
                val out = JSONObject().apply {
                    put("ok", true)
                    put("matched", true)
                    put("display_id", displayId)
                    put("elapsed_ms", SystemClock.uptimeMillis() - started)
                    if (lastHash.isNotEmpty()) put("frame_hash", lastHash)
                }
                if (returnSnapshot) {
                    val snap = matchedSnap ?: JSONObject(
                        execSnapshot(JSONObject().apply {
                            put("max_depth", maxDepth)
                            put("interactive_only", false)
                            put("compact", true)
                            if (displayId > 0) put("screen", displayId)
                        })
                    )
                    out.put("snapshot", snap)
                }
                return out
            }

            val remaining = deadline - SystemClock.uptimeMillis()
            if (remaining <= 0L) {
                return JSONObject().apply {
                    put("ok", false)
                    put("matched", false)
                    put("timed_out", true)
                    put("elapsed_ms", SystemClock.uptimeMillis() - started)
                    if (lastHash.isNotEmpty()) put("frame_hash", lastHash)
                }
            }
            Thread.sleep(minOf(delayMs, remaining))
            delayMs = (delayMs * 2L).coerceAtMost(500L)
        }
    }

    private fun execWaitFor(args: JSONObject): String {
        val untilText = args.optString("until_text", "").ifBlank { null }
        val untilGone = args.optString("until_gone", "").ifBlank { null }
        val untilFrameChanged = args.optString("until_frame_changed", "").ifBlank { null }
        val timeoutMs = args.optInt("timeout_ms", 3000)
        val maxDepth = args.optInt("max_depth", 10).coerceIn(1, 25)
        val returnSnapshot = args.optBoolean("return_snapshot", false)
        val displayId = resolveDisplayId(args)
        return waitForCondition(untilText, untilGone, untilFrameChanged, timeoutMs, maxDepth, returnSnapshot, displayId).toString()
    }

    private fun execFocusWindow(args: JSONObject): String {
        val target = args.optString("app", "").ifBlank {
            args.optString("target", "").ifBlank { args.optString("window_id", "") }
        }.trim()
        if (target.isEmpty()) throw IllegalArgumentException("Missing 'app' or 'target' for desktop_focus_window")
        val openArgs = JSONObject().put("target", target)
        if (args.has("screen")) openArgs.put("screen", args.optInt("screen"))
        if (args.has("virtual_display")) openArgs.put("virtual_display", args.optBoolean("virtual_display"))
        if (args.has("mute_audio")) openArgs.put("mute_audio", args.optBoolean("mute_audio"))
        return execOpen(openArgs)
    }

    private data class SettleOutcome(
        val skipped: Boolean,
        val effectVerified: Boolean?,
        val frameHashChanged: Boolean?,
        val eventSeen: Boolean,
        val popupDetected: Boolean,
        val popupWindow: SettleConfirmPolicy.WindowSnapshot?,
        val popupAreaRatio: Double,
        val elapsedMs: Long
    )

    private fun isDeviceLocked(): Boolean {
        val km = context.getSystemService(Context.KEYGUARD_SERVICE) as KeyguardManager
        return km.isKeyguardLocked
    }

    private data class GuardBackendResolution(
        val backend: UiTreeBackend?,
        val guardBlind: Boolean,
        val topPackage: String?,
        val wokenForHighRisk: Boolean
    )

    private fun resolveGuardBackend(
        displayId: Int,
        forceWake: Boolean = false
    ): GuardBackendResolution {
        // 1. Prefer already-bound Shizuku UiAutomation (no system Accessibility wake needed)
        if (mode() != EngineMode.ACCESSIBILITY_ONLY) {
            shizuku()?.let { sz ->
                val ok = runCatching { sz.isUiAutomationReady() }.getOrDefault(false)
                if (ok) {
                    return GuardBackendResolution(
                        backend = UiTreeBackend(ENGINE_SHIZUKU_UIAUTO, sz, null),
                        guardBlind = false,
                        topPackage = null,
                        wokenForHighRisk = false
                    )
                }
            }
        }

        // 2. Existing live Accessibility Service
        val existingA11y = a11y(enableOnDemand = false)
        if (existingA11y != null) {
            return GuardBackendResolution(
                backend = UiTreeBackend(ENGINE_ACCESSIBILITY, null, existingA11y),
                guardBlind = false,
                topPackage = null,
                wokenForHighRisk = false
            )
        }

        if (forceWake) {
            val woken = a11y(enableOnDemand = true)
            return GuardBackendResolution(
                backend = woken?.let { UiTreeBackend(ENGINE_ACCESSIBILITY, null, it) },
                guardBlind = (woken == null),
                topPackage = null,
                wokenForHighRisk = false
            )
        }

        val topPkg = runCatching { shizuku()?.getTopPackage(displayId) }.getOrNull()?.ifBlank { null }
        if (SensitiveScreenGuard.isHighRiskPackage(topPkg)) {
            MeshClientService.appendLog(
                "Sensitive Guard: waking on-demand A11y for high-risk pkg=$topPkg (display=$displayId)"
            )
            val woken = a11y(enableOnDemand = true)
            return GuardBackendResolution(
                backend = woken?.let { UiTreeBackend(ENGINE_ACCESSIBILITY, null, it) },
                guardBlind = (woken == null),
                topPackage = topPkg,
                wokenForHighRisk = (woken != null)
            )
        }
        return GuardBackendResolution(null, guardBlind = true, topPackage = topPkg, wokenForHighRisk = false)
    }

    private fun attachGuardTelemetry(out: JSONObject, guardRes: GuardBackendResolution) {
        if (guardRes.guardBlind) {
            out.put("guard_blind", true)
            guardRes.topPackage?.let { out.put("top_package", it) }
        }
        if (guardRes.wokenForHighRisk) {
            out.put("guard_woken_a11y", true)
        }
    }

    private fun settleAfterAction(
        backend: UiTreeBackend?,
        beforeHash: String?,
        beforeWindows: List<SettleConfirmPolicy.WindowSnapshot>,
        actionUptimeMs: Long,
        settleMs: Int,
        skipSettle: Boolean,
        displayId: Int = 0
    ): SettleOutcome {
        if (skipSettle || settleMs <= 0 || backend == null || beforeHash.isNullOrEmpty() || beforeHash == "empty") {
            return SettleOutcome(
                skipped = true,
                effectVerified = null,
                frameHashChanged = null,
                eventSeen = false,
                popupDetected = false,
                popupWindow = null,
                popupAreaRatio = 0.0,
                elapsedMs = 0L
            )
        }
        val (w, h) = screenSizeForDisplay(displayId)
        val started = SystemClock.uptimeMillis()
        val deadline = started + settleMs.coerceIn(50, 1500).toLong()
        var eventSeen = false
        var hashChanged = false
        var popupDetected = false
        var popupWin: SettleConfirmPolicy.WindowSnapshot? = null
        var popupRatio = 0.0
        var delayMs = 70L

        while (true) {
            val remaining = deadline - SystemClock.uptimeMillis()
            if (remaining <= 0L) break
            Thread.sleep(minOf(delayMs, remaining))

            if (lastEventUptime(backend, contentOnly = true) >= actionUptimeMs) {
                eventSeen = true
            }

            // Detect newly appearing small popup / dialog / permission sheet
            val afterWindows = collectWindows(backend, displayId)
            val popup = SettleConfirmPolicy.detectNewPopup(beforeWindows, afterWindows, w, h)
            if (popup.detected) {
                popupDetected = true
                popupWin = popup.window
                popupRatio = popup.areaRatio
                val confirmWait = minOf(90L, (deadline - SystemClock.uptimeMillis()).coerceAtLeast(0L))
                if (confirmWait > 0L) Thread.sleep(confirmWait)
                val settledHash = inspectPageWithBackend(backend, w, h, null, displayId)?.frameHash ?: beforeHash
                if (settledHash != beforeHash) {
                    hashChanged = true
                }
                break
            }

            val curHash = inspectPageWithBackend(backend, w, h, null, displayId)?.frameHash ?: beforeHash
            if (curHash != beforeHash) {
                hashChanged = true
                break
            }
            if (eventSeen) {
                val extra = minOf(70L, (deadline - SystemClock.uptimeMillis()).coerceAtLeast(0L))
                if (extra > 0L) Thread.sleep(extra)
                val settledHash = inspectPageWithBackend(backend, w, h, null, displayId)?.frameHash ?: beforeHash
                if (settledHash != beforeHash) {
                    hashChanged = true
                }
                val finalPopup = SettleConfirmPolicy.detectNewPopup(
                    beforeWindows,
                    collectWindows(backend, displayId),
                    w,
                    h
                )
                if (finalPopup.detected) {
                    popupDetected = true
                    popupWin = finalPopup.window
                    popupRatio = finalPopup.areaRatio
                }
                break
            }
            delayMs = (delayMs + 40L).coerceAtMost(140L)
        }

        val elapsed = (SystemClock.uptimeMillis() - started).coerceAtLeast(0L)
        return SettleOutcome(
            skipped = false,
            effectVerified = hashChanged || eventSeen || popupDetected,
            frameHashChanged = hashChanged,
            eventSeen = eventSeen,
            popupDetected = popupDetected,
            popupWindow = popupWin,
            popupAreaRatio = popupRatio,
            elapsedMs = elapsed
        )
    }

    private fun attachSettleFields(out: JSONObject, settle: SettleOutcome) {
        if (!settle.skipped) {
            settle.effectVerified?.let { out.put("effect_verified", it) }
            settle.frameHashChanged?.let { out.put("frame_hash_changed", it) }
            out.put("settle_ms_elapsed", settle.elapsedMs)
            if (settle.popupDetected) {
                out.put("popup_detected", true)
                settle.popupWindow?.let { win ->
                    out.put("popup_window", JSONObject().apply {
                        put("id", win.id)
                        put("package", win.packageName)
                        put("bounds", JSONArray().put(win.left).put(win.top).put(win.right).put(win.bottom))
                        put("area_ratio", Math.round(settle.popupAreaRatio * 1000.0) / 1000.0)
                    })
                }
            }
        }
    }

    private fun execClickAt(args: JSONObject): String {
        val x = args.optDouble("x", -1.0)
        val y = args.optDouble("y", -1.0)
        if (x < 0 || y < 0) throw IllegalArgumentException("Missing x/y (0..1000)")
        val count = args.optInt("count", 1).coerceIn(1, 3)
        val button = args.optString("button", "left").lowercase()
        val durationMs = args.optInt("duration_ms", 0)
        val isLongPress = button == "right" || durationMs >= 300 || args.optBoolean("long_press", false)
        val holdMs = if (durationMs >= 300) durationMs else 600
        val displayId = resolveDisplayId(args)
        ensureScreenReady(displayId, allowUnlock = true)
        val (px, py) = toPixel(x, y, displayId)
        val (w, h) = screenSizeForDisplay(displayId)
        val szEngine = shizuku()
        val guardRes = resolveGuardBackend(displayId, forceWake = (szEngine == null))
        val guardBackend = guardRes.backend

        if (guardBackend != null) {
            val hit = hitTestWithBackend(guardBackend, px, py, w, h, displayId)
            val page = inspectPageWithBackend(guardBackend, w, h, SensitiveScreenGuard.PAGE_REGEX, displayId)
            val targetCtx = SensitiveScreenGuard.TargetContext(
                selfText = hit?.selfText.orEmpty(),
                selfDesc = hit?.selfDesc.orEmpty(),
                rowText = hit?.rowText.orEmpty(),
                isPassword = hit?.isPassword ?: false,
                targetSummary = hit?.selfText?.ifBlank { hit.selfDesc }.orEmpty().ifBlank { "click_at(${x.toInt()},${y.toInt()})" }
            )
            SensitiveScreenGuard.checkPageOrThrow(
                page = page,
                args = args,
                target = targetCtx,
                isLockscreen = (displayId == 0 && isDeviceLocked()),
                displayId = displayId
            )
        }

        val skipSettle = args.optBoolean("skip_settle", false) || isLongPress
        val settleMs = args.optInt("settle_ms", 450).coerceIn(0, 1500)
        val beforeHash = if (!skipSettle && settleMs > 0 && guardBackend != null) {
            inspectPageWithBackend(guardBackend, w, h, null, displayId)?.frameHash?.takeIf { it != "empty" }
        } else null
        val beforeWindows = if (!skipSettle && settleMs > 0 && guardBackend != null) {
            collectWindows(guardBackend, displayId)
        } else emptyList()
        val actionUptimeMs = SystemClock.uptimeMillis()

        val actionName = if (isLongPress) "long_press" else "click_at"
        val engine: String
        if (szEngine != null) {
            var dispatched = false
            try {
                dispatched = true
                val ok = if (isLongPress) {
                    szEngine.injectLongPress(px, py, holdMs, displayId)
                } else {
                    szEngine.injectTapDisplay(px, py, count, displayId)
                }
                if (!ok) throw IllegalStateException("Shizuku tap/long-press failed")
                engine = "shizuku"
            } catch (e: Throwable) {
                if (dispatched && isEngineDisconnectError(e)) {
                    ShizukuManager.invalidate()
                    return buildOutcomeUnknown(actionName, "shizuku", displayId, e.message ?: e.javaClass.simpleName)
                }
                throw e
            }
        } else {
            val svc = guardBackend?.a11y ?: a11y(enableOnDemand = true)
                ?: throw IllegalStateException("No control engine active")
            if (displayId > 0) {
                throw IllegalStateException("Virtual display #$displayId touch injection requires Shizuku engine")
            }
            val ok = if (isLongPress) {
                svc.swipePixel(px, py, px, py, holdMs)
            } else {
                svc.clickAtPixel(px, py, count)
            }
            if (!ok) throw IllegalStateException("Accessibility gesture tap failed")
            engine = "accessibility"
        }

        val settle = settleAfterAction(guardBackend, beforeHash, beforeWindows, actionUptimeMs, settleMs, skipSettle, displayId)

        val res = JSONObject().apply {
            put("ok", true)
            put("action", actionName)
            put("engine", engine)
            put("display_id", displayId)
            put("pixel", JSONArray().put(px.toInt()).put(py.toInt()))
            attachGuardTelemetry(this, guardRes)
            attachSettleFields(this, settle)
        }
        return maybeAttachPostScreenshot(res, args, 400, overrideDisplayId = displayId)
    }

    private fun execClickRef(args: JSONObject): String {
        val refId = args.optString("ref_id", "").ifBlank { args.optString("ref", "") }.trim()
        if (refId.isEmpty()) throw IllegalArgumentException("Missing 'ref_id'")
        val expectedSeq = if (args.has("seq")) args.optLong("seq", -1L).takeIf { it > 0L } else null

        val entry = genGuard.getRef(refId)
        val displayId = entry?.displayId ?: resolveDisplayId(args)
        val backend = resolveTreeBackend(preferredEngine = entry?.engine, allowWakeA11y = true)
            ?: throw IllegalStateException("desktop_click(ref_id) requires Shizuku UiAutomation or Accessibility snapshot")

        ensureScreenReady(displayId, allowUnlock = true)
        val (w, h) = screenSizeForDisplay(displayId)
        val liveWindows = collectWindows(backend, displayId)
        val liveWinSig = SettleConfirmPolicy.computeWindowSignature(liveWindows, w, h)
        val info = inspectRefWithBackend(backend, refId, w, h)
        val validation = genGuard.validateBeforeAction(
            refId = refId,
            expectedSeq = expectedSeq,
            livePackageName = info.packageName,
            liveWindowSignature = liveWinSig,
            liveNodeFound = info.found,
            liveNodeStaleReason = info.staleReason
        )
        if (validation is SnapshotGenerationGuard.ValidationResult.Stale) {
            return buildStaleRefJson(refId, validation)
        }

        val page = inspectPageWithBackend(backend, w, h, SensitiveScreenGuard.PAGE_REGEX, displayId)
        val targetCtx = SensitiveScreenGuard.TargetContext(
            selfText = info.selfText,
            selfDesc = info.selfDesc,
            rowText = info.rowText,
            isPassword = info.isPassword,
            targetSummary = info.selfText.ifBlank { info.selfDesc }.ifBlank { refId }
        )
        SensitiveScreenGuard.checkPageOrThrow(
            page = page,
            args = args,
            target = targetCtx,
            isLockscreen = (displayId == 0 && isDeviceLocked()),
            displayId = displayId
        )

        val bounds = info.bounds
        val px = bounds.centerX().toFloat()
        val py = bounds.centerY().toFloat()

        val skipSettle = args.optBoolean("skip_settle", false)
        val settleMs = args.optInt("settle_ms", 450).coerceIn(0, 1500)
        val beforeHash = if (!skipSettle && settleMs > 0) page?.frameHash ?: inspectPageWithBackend(backend, w, h, null, displayId)?.frameHash else null
        val actionUptimeMs = SystemClock.uptimeMillis()

        val szEngine = shizuku()
        val engine: String
        if (szEngine != null) {
            var dispatched = false
            try {
                dispatched = true
                if (!szEngine.injectTapDisplay(px, py, 1, displayId)) {
                    throw IllegalStateException("Shizuku tap on $refId (display=$displayId) failed")
                }
                engine = "shizuku"
            } catch (e: Throwable) {
                if (dispatched && isEngineDisconnectError(e)) {
                    ShizukuManager.invalidate()
                    return buildOutcomeUnknown("click", "shizuku", displayId, e.message ?: e.javaClass.simpleName)
                }
                throw e
            }
        } else {
            val svc = backend.a11y ?: a11y(enableOnDemand = true)
                ?: throw IllegalStateException("No control engine active")
            if (displayId > 0) {
                if (!svc.performActionClickRef(refId)) {
                    throw IllegalStateException("Virtual display #$displayId click on $refId requires Shizuku or clickable node")
                }
                engine = "accessibility_action"
            } else {
                if (!svc.clickAtPixel(px, py, 1)) throw IllegalStateException("Tap on $refId failed")
                engine = "accessibility"
            }
        }

        var settle = settleAfterAction(backend, beforeHash, liveWindows, actionUptimeMs, settleMs, skipSettle, displayId)
        var fallbackUsed: String? = null
        if (!settle.skipped && settle.effectVerified == false && !settle.eventSeen && !info.inWebView && engine != "accessibility_action") {
            val fbUptime = SystemClock.uptimeMillis()
            val clickedAction = if (backend.engine == ENGINE_SHIZUKU_UIAUTO && backend.shizuku != null) {
                runCatching { backend.shizuku.uiPerformActionClickRef(refId) }.getOrDefault(false)
            } else {
                backend.a11y?.performActionClickRef(refId) == true
            }
            if (clickedAction) {
                fallbackUsed = if (backend.engine == ENGINE_SHIZUKU_UIAUTO) "uiautomation_action_click" else "a11y_action_click"
                settle = settleAfterAction(backend, beforeHash, liveWindows, fbUptime, settleMs.coerceAtMost(350), false, displayId)
            }
        }

        val res = JSONObject().apply {
            put("ok", true)
            put("action", "click")
            put("ref_id", refId)
            entry?.let { put("ref_seq", it.seq) }
            put("display_id", displayId)
            put("engine", engine)
            if (fallbackUsed != null) put("fallback_used", fallbackUsed)
            attachSettleFields(this, settle)
        }
        return maybeAttachPostScreenshot(res, args, 350, overrideDisplayId = displayId)
    }

    private fun execScrollAt(args: JSONObject): String {
        val x = args.optDouble("x", 500.0)
        val y = args.optDouble("y", 500.0)
        val dir = args.optString("direction", "down").lowercase()
        val amount = args.optInt("amount", 3).coerceIn(1, 20)
        val distanceOverride = args.optDouble("distance", -1.0)
        val delta = if (distanceOverride > 0.0) {
            distanceOverride.coerceIn(40.0, 750.0)
        } else {
            (amount * 90.0).coerceAtMost(420.0)
        }

        val (x2, y2) = when (dir) {
            "down" -> Pair(x, (y - delta).coerceIn(50.0, 950.0))
            "up" -> Pair(x, (y + delta).coerceIn(50.0, 950.0))
            "right" -> Pair((x - delta).coerceIn(50.0, 950.0), y)
            "left" -> Pair((x + delta).coerceIn(50.0, 950.0), y)
            else -> Pair(x, (y - delta).coerceIn(50.0, 950.0))
        }
        val modeStr = args.optString("mode", "normal").lowercase()
        val defaultDur = if (modeStr == "held_drag") 380 else 260
        val dur = args.optInt("duration_ms", defaultDur).coerceIn(80, 4500)
        return performSwipe(x, y, x2, y2, dur, 0, args)
    }

    private fun execDrag(args: JSONObject): String {
        val x1 = args.optDouble("from_x", args.optDouble("x1", 500.0))
        val y1 = args.optDouble("from_y", args.optDouble("y1", 700.0))
        val x2 = args.optDouble("to_x", args.optDouble("x2", 500.0))
        val y2 = args.optDouble("to_y", args.optDouble("y2", 300.0))
        val dur = args.optInt("duration_ms", 360).coerceIn(60, 4500)
        val holdMs = args.optInt("hold_ms", 0).coerceIn(0, 2000)
        return performSwipe(x1, y1, x2, y2, dur, holdMs, args)
    }

    private fun execPinch(args: JSONObject): String {
        val cxNorm = args.optDouble("cx", args.optDouble("x", 500.0))
        val cyNorm = args.optDouble("cy", args.optDouble("y", 500.0))
        val startNorm = args.optDouble("start_dist", 200.0).coerceIn(20.0, 900.0)
        val endNorm = args.optDouble("end_dist", 500.0).coerceIn(20.0, 900.0)
        val dur = args.optInt("duration_ms", 420).coerceIn(100, 3000)
        val displayId = resolveDisplayId(args)
        ensureScreenReady(displayId, allowUnlock = true)

        val (w, _) = screenSizeForDisplay(displayId)
        val (cx, cy) = toPixel(cxNorm, cyNorm, displayId)
        val startPx = ((startNorm / 1000.0) * w).toFloat()
        val endPx = ((endNorm / 1000.0) * w).toFloat()

        val sz = shizuku() ?: throw IllegalStateException("Pinch gesture requires Shizuku engine")
        var dispatched = false
        try {
            dispatched = true
            if (!sz.injectPinch(cx, cy, startPx, endPx, dur, displayId)) {
                throw IllegalStateException("Shizuku pinch failed")
            }
        } catch (e: Throwable) {
            if (dispatched && isEngineDisconnectError(e)) {
                ShizukuManager.invalidate()
                return buildOutcomeUnknown("pinch", "shizuku", displayId, e.message ?: e.javaClass.simpleName)
            }
            throw e
        }
        val res = JSONObject().apply {
            put("ok", true)
            put("action", "pinch")
            put("engine", "shizuku")
            put("display_id", displayId)
        }
        return maybeAttachPostScreenshot(res, args, 350, overrideDisplayId = displayId)
    }

    private fun performSwipe(
        x1: Double,
        y1: Double,
        x2: Double,
        y2: Double,
        durationMs: Int,
        holdMs: Int,
        args: JSONObject
    ): String {
        val displayId = resolveDisplayId(args)
        ensureScreenReady(displayId, allowUnlock = true)
        val (px1, py1) = toPixel(x1, y1, displayId)
        val (px2, py2) = toPixel(x2, y2, displayId)
        val swipeMode = args.optString("mode", "normal").lowercase()
        val isHeldDrag = swipeMode == "held_drag" || args.has("hold_end_ms")
        val holdEndMs = HeldDragPlanner.clampHoldEndMs(
            args.optInt("hold_end_ms", HeldDragPlanner.DEFAULT_HOLD_END_MS)
        )
        val dpi = screenDpi()

        val szEngine = shizuku()
        val engine: String
        if (szEngine != null) {
            var dispatched = false
            try {
                dispatched = true
                val ok = if (isHeldDrag) {
                    szEngine.injectHeldDrag(px1, py1, px2, py2, durationMs, holdEndMs, dpi, displayId)
                } else {
                    szEngine.injectSwipeHuman(px1, py1, px2, py2, durationMs, holdMs, displayId)
                }
                if (!ok) throw IllegalStateException(if (isHeldDrag) "Shizuku held_drag failed" else "Shizuku swipe failed")
                engine = "shizuku"
            } catch (e: Throwable) {
                if (dispatched && isEngineDisconnectError(e)) {
                    ShizukuManager.invalidate()
                    return buildOutcomeUnknown(
                        if (isHeldDrag) "held_drag" else "swipe",
                        "shizuku",
                        displayId,
                        e.message ?: e.javaClass.simpleName
                    )
                }
                throw e
            }
        } else {
            val svc = a11y(enableOnDemand = true) ?: throw IllegalStateException("No control engine active")
            if (displayId > 0) {
                throw IllegalStateException("Virtual display #$displayId swipe requires Shizuku engine")
            }
            val ok = if (isHeldDrag) {
                svc.heldDragPixel(px1, py1, px2, py2, durationMs, holdEndMs)
            } else {
                svc.swipePixel(px1, py1, px2, py2, durationMs)
            }
            if (!ok) throw IllegalStateException(if (isHeldDrag) "Accessibility held_drag failed" else "Accessibility swipe failed")
            engine = "accessibility"
        }

        val res = JSONObject().apply {
            put("ok", true)
            put("action", if (isHeldDrag) "held_drag" else "swipe")
            put("mode", if (isHeldDrag) "held_drag" else "normal")
            if (isHeldDrag) put("hold_end_ms", holdEndMs)
            put("engine", engine)
            put("display_id", displayId)
        }
        return maybeAttachPostScreenshot(res, args, 350, overrideDisplayId = displayId)
    }

    private fun execInputText(args: JSONObject): String {
        val text = args.optString("text", "")
        val refId = args.optString("ref_id", "").ifBlank { args.optString("ref", "") }.ifBlank { null }
        val expectedSeq = if (args.has("seq")) args.optLong("seq", -1L).takeIf { it > 0L } else null
        val refEntry = refId?.let { genGuard.getRef(it) }
        var displayId = refEntry?.displayId ?: resolveDisplayId(args)
        val hasCoords = args.has("x") && args.has("y")
        val szEngine = shizuku()
        val guardRes = if (refEntry != null) {
            val b = resolveTreeBackend(preferredEngine = refEntry.engine, allowWakeA11y = true)
            GuardBackendResolution(b, guardBlind = (b == null), topPackage = null, wokenForHighRisk = false)
        } else {
            resolveGuardBackend(displayId, forceWake = (refId != null) || (szEngine == null))
        }
        val guardBackend = guardRes.backend

        ensureScreenReady(displayId, allowUnlock = true)

        var isPwd = args.optBoolean("sensitive", false)
        if (guardBackend != null) {
            val (gw, gh) = screenSizeForDisplay(displayId)
            val targetInfo = when {
                refId != null -> {
                    val liveWins = collectWindows(guardBackend, displayId)
                    val liveWinSig = SettleConfirmPolicy.computeWindowSignature(liveWins, gw, gh)
                    val inspected = inspectRefWithBackend(guardBackend, refId, gw, gh)
                    val validation = genGuard.validateBeforeAction(
                        refId = refId,
                        expectedSeq = expectedSeq,
                        livePackageName = inspected.packageName,
                        liveWindowSignature = liveWinSig,
                        liveNodeFound = inspected.found,
                        liveNodeStaleReason = inspected.staleReason
                    )
                    if (validation is SnapshotGenerationGuard.ValidationResult.Stale) {
                        return buildStaleRefJson(refId, validation)
                    }
                    inspected
                }
                hasCoords -> {
                    val (tx, ty) = toPixel(args.optDouble("x"), args.optDouble("y"), displayId)
                    hitTestWithBackend(guardBackend, tx, ty, gw, gh, displayId)
                }
                else -> null
            }
            val focusedPwd = isFocusedPasswordWithBackend(guardBackend, displayId)
            isPwd = isPwd || (targetInfo?.isPassword == true) || focusedPwd
            if (isPwd) {
                SecretRedactor.register(text)
            }
            val page = inspectPageWithBackend(guardBackend, gw, gh, SensitiveScreenGuard.PAGE_REGEX, displayId)
            val targetCtx = SensitiveScreenGuard.TargetContext(
                selfText = targetInfo?.selfText.orEmpty(),
                selfDesc = targetInfo?.selfDesc.orEmpty(),
                rowText = targetInfo?.rowText.orEmpty(),
                isPassword = isPwd,
                targetSummary = targetInfo?.selfText?.ifBlank { targetInfo.selfDesc }.orEmpty().ifBlank { "input_text" }
            )
            SensitiveScreenGuard.checkPageOrThrow(
                page = page,
                args = args,
                target = targetCtx,
                isLockscreen = (displayId == 0 && isDeviceLocked()),
                displayId = displayId
            )
        } else if (isPwd) {
            SecretRedactor.register(text)
        }

        if (hasCoords) {
            val (px, py) = toPixel(args.optDouble("x"), args.optDouble("y"), displayId)
            if (szEngine != null) {
                var dispatched = false
                try {
                    dispatched = true
                    szEngine.injectTapDisplay(px, py, 1, displayId)
                } catch (e: Throwable) {
                    if (dispatched && isEngineDisconnectError(e)) {
                        ShizukuManager.invalidate()
                        return buildOutcomeUnknown("input_text", "shizuku", displayId, e.message ?: e.javaClass.simpleName)
                    }
                    throw e
                }
            } else if (displayId == 0) {
                guardBackend?.a11y?.clickAtPixel(px, py, 1)
            }
            Thread.sleep(150)
        }

        // Prefer direct ACTION_SET_TEXT via UiAutomation or Accessibility (zero clipboard touch)
        if (guardBackend != null) {
            var directOk = false
            var dispatched = false
            try {
                if (guardBackend.engine == ENGINE_SHIZUKU_UIAUTO && guardBackend.shizuku != null) {
                    dispatched = true
                    directOk = guardBackend.shizuku.uiSetTextOnFocusedOrRef(refId ?: "", text, displayId)
                } else if (guardBackend.a11y != null) {
                    directOk = guardBackend.a11y.setTextOnFocusedOrRef(refId, text, displayId)
                }
            } catch (e: Throwable) {
                if (dispatched && isEngineDisconnectError(e)) {
                    ShizukuManager.invalidate()
                    return buildOutcomeUnknown("input_text", ENGINE_SHIZUKU_UIAUTO, displayId, e.message ?: e.javaClass.simpleName)
                }
            }
            if (directOk) {
                if (args.optBoolean("submit", false)) {
                    Thread.sleep(80)
                    runCatching { szEngine?.injectKeyEventDisplay(KeyEvent.KEYCODE_ENTER, displayId) }
                }
                val res = JSONObject().apply {
                    put("ok", true)
                    put("action", "input_text")
                    put("display_id", displayId)
                    put("engine", if (guardBackend.engine == ENGINE_SHIZUKU_UIAUTO) "uiautomation_direct" else "accessibility_direct")
                    put("length", text.length)
                    if (isPwd) put("redacted", true)
                    attachGuardTelemetry(this, guardRes)
                }
                return maybeAttachPostScreenshot(res, args, 350, overrideDisplayId = displayId)
            }
        }

        val isAsciiSimple = text.all { it.code in 32..126 && it != '\'' && it != '"' && it != '$' }
        val engine: String
        if (szEngine != null) {
            var dispatched = false
            try {
                if (isAsciiSimple) {
                    dispatched = true
                    if (displayId > 0) {
                        val escaped = text.replace("\\", "\\\\").replace("'", "'\\''")
                        val out = szEngine.execShell("input -d $displayId text '$escaped'", 8)
                        if (!out.startsWith("EXIT_CODE:0")) {
                            throw IllegalStateException("Shizuku virtual-display input text failed: ${out.take(120)}")
                        }
                    } else {
                        if (!szEngine.inputText(text)) {
                            throw IllegalStateException("Shizuku input text failed")
                        }
                    }
                } else {
                    val prevClip = readClipboardOnMain()
                    setClipboardOnMain(text)
                    Thread.sleep(60)
                    dispatched = true
                    szEngine.injectKeyEventDisplay(KeyEvent.KEYCODE_PASTE, displayId)
                    Thread.sleep(120)
                    if (prevClip.isNotEmpty() && prevClip != text) {
                        setClipboardOnMain(prevClip)
                    }
                }
                if (args.optBoolean("submit", false)) {
                    Thread.sleep(80)
                    szEngine.injectKeyEventDisplay(KeyEvent.KEYCODE_ENTER, displayId)
                }
                engine = "shizuku"
            } catch (e: Throwable) {
                if (dispatched && isEngineDisconnectError(e)) {
                    ShizukuManager.invalidate()
                    return buildOutcomeUnknown("input_text", "shizuku", displayId, e.message ?: e.javaClass.simpleName)
                }
                throw e
            }
        } else {
            val svc = guardBackend?.a11y ?: a11y(enableOnDemand = true)
                ?: throw IllegalStateException("No control engine active")
            if (!svc.setTextOnFocusedOrRef(refId, text, displayId)) {
                setClipboardOnMain(text)
                throw IllegalStateException("Could not set text directly; copied to clipboard instead")
            }
            engine = "accessibility"
        }

        val res = JSONObject().apply {
            put("ok", true)
            put("action", "input_text")
            put("display_id", displayId)
            put("engine", engine)
            put("length", text.length)
            if (isPwd) put("redacted", true)
            attachGuardTelemetry(this, guardRes)
        }
        return maybeAttachPostScreenshot(res, args, 350, overrideDisplayId = displayId)
    }

    private fun execPress(args: JSONObject): String {
        val combo = args.optString("combo", "").trim()
        val lower = combo.lowercase()

        if (lower == "close_virtual_display") {
            val res = releaseVirtualDisplay()
            return JSONObject()
                .put("ok", true)
                .put("action", "close_virtual_display")
                .put("released", res.released)
                .put("display_id", res.displayId)
                .put("removed_tasks", res.removedTasks)
                .put("remaining_tasks", res.remainingTasks)
                .put("fallback_stopped", JSONArray().apply { res.fallbackStopped.forEach { put(it) } })
                .put("restored_audio_packages", res.restoredAudioPackages)
                .toString()
        }
        if (lower == "unmute_virtual_apps") {
            val restored = restoreMutedVirtualPackages()
            return JSONObject().put("ok", true).put("action", "unmute_virtual_apps").put("restored", restored).toString()
        }
        if (lower == "wake") {
            val sz = shizuku() ?: throw IllegalStateException("Wake requires Shizuku engine")
            sz.injectKeyEvent(KeyEvent.KEYCODE_WAKEUP)
            return JSONObject().put("ok", true).put("action", "wake").put("engine", "shizuku").toString()
        }
        if (lower == "unlock") {
            val unlocked = ensureScreenReady(0, allowUnlock = true)
            return JSONObject().put("ok", unlocked).put("action", "unlock").put("unlocked", unlocked).toString()
        }

        val keyCode = when (lower) {
            "back", "escape", "esc" -> KeyEvent.KEYCODE_BACK
            "home", "meta", "super" -> KeyEvent.KEYCODE_HOME
            "recents", "overview", "appswitch" -> KeyEvent.KEYCODE_APP_SWITCH
            "enter", "return" -> KeyEvent.KEYCODE_ENTER
            "backspace", "bs" -> KeyEvent.KEYCODE_DEL
            "delete", "del" -> KeyEvent.KEYCODE_FORWARD_DEL
            "tab" -> KeyEvent.KEYCODE_TAB
            "space", "spacebar" -> KeyEvent.KEYCODE_SPACE
            "volumeup", "vol_up" -> KeyEvent.KEYCODE_VOLUME_UP
            "volumedown", "vol_down" -> KeyEvent.KEYCODE_VOLUME_DOWN
            "power" -> KeyEvent.KEYCODE_POWER
            "paste", "ctrl+v", "cmd+v" -> KeyEvent.KEYCODE_PASTE
            "copy", "ctrl+c", "cmd+c" -> KeyEvent.KEYCODE_COPY
            else -> KeyEvent.keyCodeFromString("KEYCODE_${combo.uppercase()}")
        }

        val displayId = resolveDisplayId(args)
        val szEngine = shizuku()
        val engine: String
        if (szEngine != null) {
            if (keyCode == KeyEvent.KEYCODE_UNKNOWN) throw IllegalArgumentException("Unknown key combo: $combo")
            var dispatched = false
            try {
                dispatched = true
                szEngine.injectKeyEventDisplay(keyCode, displayId)
                engine = "shizuku"
            } catch (e: Throwable) {
                if (dispatched && isEngineDisconnectError(e)) {
                    ShizukuManager.invalidate()
                    return buildOutcomeUnknown("press", "shizuku", displayId, e.message ?: e.javaClass.simpleName)
                }
                throw e
            }
        } else {
            val svc = a11y(enableOnDemand = true) ?: throw IllegalStateException("No control engine active")
            if (displayId > 0) {
                throw IllegalStateException("Virtual display #$displayId key press requires Shizuku engine")
            }
            val global = when (lower) {
                "back", "escape", "esc" -> AccessibilityService.GLOBAL_ACTION_BACK
                "home", "meta", "super" -> AccessibilityService.GLOBAL_ACTION_HOME
                "recents", "overview" -> AccessibilityService.GLOBAL_ACTION_RECENTS
                "notifications" -> AccessibilityService.GLOBAL_ACTION_NOTIFICATIONS
                else -> -1
            }
            if (global < 0 || !svc.performGlobalAction(global)) {
                throw IllegalStateException("Key '$combo' requires Shizuku engine on Android")
            }
            engine = "accessibility"
        }

        val res = JSONObject().apply {
            put("ok", true)
            put("action", "press")
            put("combo", combo)
            put("display_id", displayId)
            put("engine", engine)
        }
        return maybeAttachPostScreenshot(res, args, 300, overrideDisplayId = displayId)
    }

    private fun execClickText(args: JSONObject): JSONObject {
        val text = args.optString("text", "").ifBlank { null }
        val nearText = args.optString("near_text", "").ifBlank { null }
        if (text == null && nearText == null) {
            throw IllegalArgumentException("click_text requires 'text' or 'near_text'")
        }
        val role = args.optString("role", "").ifBlank { null }
        val nativeId = args.optString("native_id", "").ifBlank { null }
        val rootRef = args.optString("root_ref", "").ifBlank { null }
        val exact = args.optBoolean("exact", false)
        val nth = args.optInt("nth", 0).coerceIn(0, 20)
        val visibleOnly = args.optBoolean("visible_only", true)
        val optional = args.optBoolean("optional", false)
        val count = args.optInt("count", 1).coerceIn(1, 3)
        val timeoutMs = args.optInt("timeout_ms", 2000).coerceIn(100, 15000)

        val requestedDisplayId = resolveDisplayId(args)
        val displayId = rootRef?.let { genGuard.getRef(it)?.displayId } ?: requestedDisplayId
        ensureScreenReady(displayId, allowUnlock = true)

        val started = SystemClock.uptimeMillis()
        val deadline = started + timeoutMs.toLong()
        var delayMs = 150L
        var chosenObj: JSONObject? = null
        var matchedBackend: UiTreeBackend? = null

        while (true) {
            val findArgs = JSONObject().apply {
                if (text != null) put("text", text)
                if (nearText != null) put("near_text", nearText)
                if (role != null) put("role", role)
                if (nativeId != null) put("native_id", nativeId)
                if (rootRef != null) put("root_ref", rootRef)
                put("exact", exact)
                put("limit", (nth + 8).coerceIn(8, 50))
                put("visible_only", visibleOnly)
                put("include_context", true)
                if (displayId > 0) put("screen", displayId)
            }
            val (res, backend) = execFindJson(findArgs)
            val arr = res.optJSONArray("matches")
            if (arr != null && arr.length() > 0) {
                val pick = if (nth > 0) {
                    if (nth < arr.length()) arr.getJSONObject(nth) else null
                } else if (!nearText.isNullOrBlank()) {
                    arr.getJSONObject(0)
                } else {
                    var best = arr.getJSONObject(0)
                    if (!best.optBoolean("clickable", false)) {
                        for (i in 1 until arr.length()) {
                            val cand = arr.getJSONObject(i)
                            if (cand.optBoolean("clickable", false)) {
                                best = cand
                                break
                            }
                        }
                    }
                    best
                }
                if (pick != null) {
                    chosenObj = pick
                    matchedBackend = backend
                    break
                }
            }
            val remaining = deadline - SystemClock.uptimeMillis()
            if (remaining <= 0L) break
            Thread.sleep(minOf(delayMs, remaining))
            delayMs = (delayMs * 2L).coerceAtMost(400L)
        }

        val elapsed = SystemClock.uptimeMillis() - started
        if (chosenObj == null || matchedBackend == null) {
            if (optional) {
                return JSONObject().apply {
                    put("ok", true)
                    put("action", "click_text")
                    put("matched", false)
                    put("skipped", true)
                    put("elapsed_ms", elapsed)
                }
            }
            throw IllegalStateException("click_text timed out: text='${text.orEmpty()}', near_text='${nearText.orEmpty()}'")
        }

        val refId = chosenObj.optString("ref_id", "")
        val targetDisplayId = genGuard.getRef(refId)?.displayId ?: displayId
        val (tw, th) = screenSizeForDisplay(targetDisplayId)
        val liveWindows = collectWindows(matchedBackend, targetDisplayId)
        val info = inspectRefWithBackend(matchedBackend, refId, tw, th)
        if (!info.found) {
            return JSONObject().apply {
                put("ok", false)
                put("error", "stale_ref")
                put("reason", info.staleReason.ifBlank { "node_missing_in_live_tree" })
                put("action", "click_text")
                put("ref_id", refId)
                put("elapsed_ms", elapsed)
            }
        }

        val label = chosenObj.optString("name", "").ifEmpty { chosenObj.optString("description", "") }
        val rowText = chosenObj.optString("row_text", "").ifBlank { info.rowText }
        val centerArr = chosenObj.optJSONArray("center_1000")
        val centerNormX = centerArr?.optInt(0, 500) ?: 500
        val centerNormY = centerArr?.optInt(1, 500) ?: 500

        val page = inspectPageWithBackend(matchedBackend, tw, th, SensitiveScreenGuard.PAGE_REGEX, targetDisplayId)
        val targetCtx = SensitiveScreenGuard.TargetContext(
            selfText = info.selfText.ifBlank { label },
            selfDesc = info.selfDesc,
            rowText = rowText,
            isPassword = info.isPassword,
            targetSummary = label.ifBlank { info.selfText }
        )
        SensitiveScreenGuard.checkPageOrThrow(
            page = page,
            args = args,
            target = targetCtx,
            isLockscreen = (targetDisplayId == 0 && isDeviceLocked()),
            displayId = targetDisplayId
        )

        val skipSettle = args.optBoolean("skip_settle", false)
        val settleMs = args.optInt("settle_ms", 450).coerceIn(0, 1500)
        val beforeHash = if (!skipSettle && settleMs > 0) page?.frameHash ?: inspectPageWithBackend(matchedBackend, tw, th, null, targetDisplayId)?.frameHash else null
        val actionUptimeMs = SystemClock.uptimeMillis()

        val px = info.bounds.centerX().toFloat()
        val py = info.bounds.centerY().toFloat()
        val szEngine = shizuku()
        val engine: String
        if (szEngine != null) {
            var dispatched = false
            try {
                dispatched = true
                if (!szEngine.injectTapDisplay(px, py, count, targetDisplayId)) {
                    throw IllegalStateException("Shizuku tap failed for click_text($label)")
                }
                engine = "shizuku"
            } catch (e: Throwable) {
                if (dispatched && isEngineDisconnectError(e)) {
                    ShizukuManager.invalidate()
                    return JSONObject(buildOutcomeUnknown("click_text", "shizuku", targetDisplayId, e.message ?: e.javaClass.simpleName))
                }
                throw e
            }
        } else {
            val svc = matchedBackend.a11y ?: a11y(enableOnDemand = true)
                ?: throw IllegalStateException("No control engine active")
            if (targetDisplayId > 0) {
                if (!svc.performActionClickRef(refId)) {
                    throw IllegalStateException("Virtual display #$targetDisplayId click_text($label) requires Shizuku or clickable node")
                }
                engine = "accessibility_action"
            } else {
                if (!svc.clickAtPixel(px, py, count)) {
                    throw IllegalStateException("Accessibility tap failed for click_text($label)")
                }
                engine = "accessibility"
            }
        }

        var settle = settleAfterAction(matchedBackend, beforeHash, liveWindows, actionUptimeMs, settleMs, skipSettle, targetDisplayId)
        var fallbackUsed: String? = null
        if (!settle.skipped && settle.effectVerified == false && !settle.eventSeen && count == 1 && !info.inWebView && engine != "accessibility_action") {
            val fbUptime = SystemClock.uptimeMillis()
            val matchedShizuku = matchedBackend.shizuku
            val clickedAction = if (matchedBackend.engine == ENGINE_SHIZUKU_UIAUTO && matchedShizuku != null) {
                runCatching { matchedShizuku.uiPerformActionClickRef(refId) }.getOrDefault(false)
            } else {
                matchedBackend.a11y?.performActionClickRef(refId) == true
            }
            if (clickedAction) {
                fallbackUsed = if (matchedBackend.engine == ENGINE_SHIZUKU_UIAUTO) "uiautomation_action_click" else "a11y_action_click"
                settle = settleAfterAction(matchedBackend, beforeHash, liveWindows, fbUptime, settleMs.coerceAtMost(350), false, targetDisplayId)
            }
        }

        return JSONObject().apply {
            put("ok", true)
            put("action", "click_text")
            put("matched", true)
            put("ref_id", refId)
            put("display_id", targetDisplayId)
            if (label.isNotEmpty()) put("label", label)
            if (rowText.isNotEmpty()) put("row_text", rowText)
            put("center_1000", JSONArray().put(centerNormX).put(centerNormY))
            put("engine", engine)
            if (fallbackUsed != null) put("fallback_used", fallbackUsed)
            attachSettleFields(this, settle)
            put("elapsed_ms", elapsed)
        }
    }

    private fun execBatch(args: JSONObject): String {
        val steps = args.optJSONArray("steps") ?: throw IllegalArgumentException("Missing 'steps'")
        if (steps.length() > 12) {
            throw IllegalArgumentException("'steps' supports at most 12 actions per batch (got ${steps.length()})")
        }
        val dryRun = args.optBoolean("dry_run", false)
        val count = steps.length()
        val planPreview = JSONArray()
        for (i in 0 until count) {
            val step = steps.getJSONObject(i)
            val action = step.optString("action", "")
            when (action) {
                "click" -> {
                    if (step.optString("ref_id", "").isEmpty() && step.optString("ref", "").isEmpty()) {
                        throw IllegalArgumentException("step[$i] 'click' requires 'ref_id'")
                    }
                }
                "click_text" -> {
                    val hasText = step.optString("text", "").isNotBlank()
                    val hasNear = step.optString("near_text", "").isNotBlank()
                    if (!hasText && !hasNear) {
                        throw IllegalArgumentException("step[$i] 'click_text' requires 'text' or 'near_text'")
                    }
                }
                "click_at", "scroll_at" -> {
                    if (!step.has("x") || !step.has("y")) {
                        throw IllegalArgumentException("step[$i] '$action' requires numeric 'x' and 'y'")
                    }
                }
                "drag", "swipe", "pinch", "wait" -> {}
                "type", "input_paste" -> {
                    if (!step.has("text")) {
                        throw IllegalArgumentException("step[$i] '$action' requires 'text'")
                    }
                }
                "press" -> {
                    if (step.optString("combo", "").isEmpty()) {
                        throw IllegalArgumentException("step[$i] 'press' requires 'combo'")
                    }
                }
                "open_app", "focus_window" -> {
                    val target = step.optString("app", "").ifBlank {
                        step.optString("target", "").ifBlank {
                            args.optString("app", "").ifBlank { args.optString("target", "") }
                        }
                    }
                    if (target.isBlank()) {
                        throw IllegalArgumentException("step[$i] '$action' requires 'app' or 'target'")
                    }
                }
                "expect_text", "expect_gone" -> {
                    if (step.optString("text", "").isBlank()) {
                        throw IllegalArgumentException("step[$i] '$action' requires 'text'")
                    }
                }
                else -> throw IllegalArgumentException("Unsupported batch action on Android: $action")
            }
            planPreview.put(JSONObject().apply {
                put("index", i)
                put("action", action)
                put("valid", true)
            })
        }

        if (dryRun) {
            return JSONObject().apply {
                put("ok", true)
                put("status", "dry_run_ok")
                put("dry_run", true)
                put("validated_steps", planPreview.length())
                put("plan", planPreview)
            }.toString()
        }

        // Thermal circuit breaker: refuse heavy batch automation at SEVERE or higher
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            val (thermalCode, thermalName) = currentThermalInfo()
            if (thermalCode >= PowerManager.THERMAL_STATUS_SEVERE) {
                val battIntent = context.registerReceiver(null, IntentFilter(Intent.ACTION_BATTERY_CHANGED))
                val tempC = readBatteryTempC(battIntent)
                val tempNote = tempC?.let { ", battery_temp_c=$it" }.orEmpty()
                throw IllegalStateException(
                    "THERMAL_THROTTLE_BLOCKED: device thermal_status=$thermalName (code=$thermalCode$tempNote); desktop_batch refused to prevent overheating"
                )
            }
        }

        val completed = JSONArray()
        val stepResults = JSONArray()
        val started = System.currentTimeMillis()
        val parentApprovedHash = args.optString(SensitiveScreenGuard.APPROVED_HASH_KEY, "").trim()
        val hasResumeStep = args.has(SensitiveScreenGuard.RESUME_STEP_KEY)
        val resumeFromStep = args.optInt(SensitiveScreenGuard.RESUME_STEP_KEY, 0).coerceIn(0, count)
        val hasParentSettleMs = args.has("settle_ms")
        val parentSettleMs = args.optInt("settle_ms", 450)
        val hasParentSkipSettle = args.has("skip_settle")
        val parentSkipSettle = args.optBoolean("skip_settle", false)
        val hasParentScreen = args.has("screen")
        val parentScreen = args.optInt("screen", 0)
        val hasParentVirtualDisplay = args.has("virtual_display")
        val parentVirtualDisplay = args.optBoolean("virtual_display", false)

        fun abortBatch(stepIndex: Int, action: String, stepRes: JSONObject): String {
            stepResults.put(JSONObject().apply {
                put("index", stepIndex)
                put("action", action)
                put("status", "aborted")
                put("error", stepRes.optString("error", "step_failed"))
                if (stepRes.has("reason")) put("reason", stepRes.optString("reason"))
                if (stepRes.optBoolean("outcome_unknown", false)) put("outcome_unknown", true)
                if (stepRes.optBoolean("replay_suppressed", false)) put("replay_suppressed", true)
            })
            return JSONObject().apply {
                put("ok", false)
                put("aborted_at_step", stepIndex)
                put("error", stepRes.optString("error", "step_failed"))
                if (stepRes.has("reason")) put("reason", stepRes.optString("reason"))
                if (stepRes.optBoolean("outcome_unknown", false)) put("outcome_unknown", true)
                if (stepRes.optBoolean("replay_suppressed", false)) put("replay_suppressed", true)
                put("failed_step", stepRes)
                put("completed_steps", completed)
                put("step_results", stepResults)
                put("elapsed_ms", System.currentTimeMillis() - started)
            }.toString()
        }

        for (i in resumeFromStep until count) {
            val rawStep = steps.getJSONObject(i)
            val step = JSONObject(rawStep.toString())
            step.remove(SensitiveScreenGuard.APPROVED_HASH_KEY)
            step.remove(SensitiveScreenGuard.RESUME_STEP_KEY)
            val allowApprovedHash = parentApprovedHash.isNotEmpty() && (!hasResumeStep || i == resumeFromStep)
            if (allowApprovedHash) {
                step.put(SensitiveScreenGuard.APPROVED_HASH_KEY, parentApprovedHash)
            }
            if (hasParentSettleMs && !step.has("settle_ms")) {
                step.put("settle_ms", parentSettleMs)
            }
            if (hasParentSkipSettle && !step.has("skip_settle")) {
                step.put("skip_settle", parentSkipSettle)
            }
            if (hasParentScreen && !step.has("screen")) {
                step.put("screen", parentScreen)
            }
            if (hasParentVirtualDisplay && !step.has("virtual_display")) {
                step.put("virtual_display", parentVirtualDisplay)
            }
            val action = step.optString("action", "")
            val stepOut = JSONObject().apply {
                put("index", i)
                put("action", action)
                put("status", "ok")
            }
            try {
                when (action) {
                    "click" -> {
                        val c = JSONObject(execClickRef(step))
                        if (!c.optBoolean("ok", true)) return abortBatch(i, action, c)
                        if (c.has("effect_verified")) stepOut.put("effect_verified", c.optBoolean("effect_verified"))
                        if (c.has("popup_detected")) stepOut.put("popup_detected", c.optBoolean("popup_detected"))
                        if (c.has("fallback_used")) stepOut.put("fallback_used", c.optString("fallback_used"))
                        if (c.has("settle_ms_elapsed")) stepOut.put("settle_ms_elapsed", c.optLong("settle_ms_elapsed"))
                    }
                    "click_text" -> {
                        val ct = execClickText(step)
                        if (!ct.optBoolean("ok", true)) return abortBatch(i, action, ct)
                        stepOut.put("status", if (ct.optBoolean("skipped", false)) "skipped" else "ok")
                        stepOut.put("matched", ct.optBoolean("matched", false))
                        if (ct.has("label")) stepOut.put("label", ct.optString("label"))
                        if (ct.has("row_text")) stepOut.put("row_text", ct.optString("row_text"))
                        if (ct.has("center_1000")) stepOut.put("center_1000", ct.optJSONArray("center_1000"))
                        if (ct.has("effect_verified")) stepOut.put("effect_verified", ct.optBoolean("effect_verified"))
                        if (ct.has("popup_detected")) stepOut.put("popup_detected", ct.optBoolean("popup_detected"))
                        if (ct.has("fallback_used")) stepOut.put("fallback_used", ct.optString("fallback_used"))
                        if (ct.has("settle_ms_elapsed")) stepOut.put("settle_ms_elapsed", ct.optLong("settle_ms_elapsed"))
                        stepOut.put("elapsed_ms", ct.optLong("elapsed_ms", 0L))
                    }
                    "click_at" -> {
                        val ca = JSONObject(execClickAt(step))
                        if (!ca.optBoolean("ok", true)) return abortBatch(i, action, ca)
                        if (ca.has("effect_verified")) stepOut.put("effect_verified", ca.optBoolean("effect_verified"))
                        if (ca.has("popup_detected")) stepOut.put("popup_detected", ca.optBoolean("popup_detected"))
                        if (ca.has("settle_ms_elapsed")) stepOut.put("settle_ms_elapsed", ca.optLong("settle_ms_elapsed"))
                        if (ca.optBoolean("guard_blind", false)) stepOut.put("guard_blind", true)
                    }
                    "scroll_at" -> {
                        val sc = JSONObject(execScrollAt(step))
                        if (!sc.optBoolean("ok", true)) return abortBatch(i, action, sc)
                        if (sc.has("mode")) stepOut.put("mode", sc.optString("mode"))
                    }
                    "drag", "swipe" -> {
                        val dr = JSONObject(execDrag(step))
                        if (!dr.optBoolean("ok", true)) return abortBatch(i, action, dr)
                        if (dr.has("mode")) stepOut.put("mode", dr.optString("mode"))
                    }
                    "pinch" -> {
                        val pi = JSONObject(execPinch(step))
                        if (!pi.optBoolean("ok", true)) return abortBatch(i, action, pi)
                    }
                    "type", "input_paste" -> {
                        val inp = JSONObject(execInputText(step))
                        if (!inp.optBoolean("ok", true)) return abortBatch(i, action, inp)
                        if (inp.optBoolean("guard_blind", false)) stepOut.put("guard_blind", true)
                    }
                    "press" -> {
                        val pr = JSONObject(execPress(step))
                        if (!pr.optBoolean("ok", true)) return abortBatch(i, action, pr)
                    }
                    "wait" -> {
                        val ms = step.optLong("ms", 300L).coerceIn(0L, 15000L)
                        Thread.sleep(ms)
                        stepOut.put("ms", ms)
                    }
                    "open_app", "focus_window" -> {
                        val target = step.optString("app", "").ifBlank {
                            step.optString("target", "").ifBlank {
                                args.optString("app", "").ifBlank { args.optString("target", "") }
                            }
                        }
                        val openArgs = JSONObject().put("target", target)
                        if (step.has("screen")) openArgs.put("screen", step.optInt("screen"))
                        if (step.has("virtual_display")) openArgs.put("virtual_display", step.optBoolean("virtual_display"))
                        if (step.has("mute_audio")) openArgs.put("mute_audio", step.optBoolean("mute_audio"))
                        val opened = JSONObject(execOpen(openArgs))
                        stepOut.put("opened", opened.optString("opened", target))
                        stepOut.put("engine", opened.optString("engine", ""))
                        stepOut.put("display_id", opened.optInt("display_id", 0))
                        if (opened.has("audio_muted")) stepOut.put("audio_muted", opened.optBoolean("audio_muted"))
                    }
                    "expect_text" -> {
                        val q = step.optString("text", "")
                        val tmo = step.optInt("timeout_ms", 3000)
                        val wRes = waitForCondition(
                            untilText = q,
                            untilGone = null,
                            untilFrameChanged = null,
                            timeoutMs = tmo,
                            maxDepth = 10,
                            returnSnapshot = false,
                            displayId = resolveDisplayId(step)
                        )
                        if (!wRes.optBoolean("matched", false)) {
                            throw IllegalStateException("step[$i] expect_text timed out: $q")
                        }
                        stepOut.put("status", "matched")
                        stepOut.put("text", q)
                        stepOut.put("elapsed_ms", wRes.optLong("elapsed_ms", 0L))
                    }
                    "expect_gone" -> {
                        val q = step.optString("text", "")
                        val tmo = step.optInt("timeout_ms", 3000)
                        val wRes = waitForCondition(
                            untilText = null,
                            untilGone = q,
                            untilFrameChanged = null,
                            timeoutMs = tmo,
                            maxDepth = 10,
                            returnSnapshot = false,
                            displayId = resolveDisplayId(step)
                        )
                        if (!wRes.optBoolean("matched", false)) {
                            throw IllegalStateException("step[$i] expect_gone timed out: $q")
                        }
                        stepOut.put("status", "matched")
                        stepOut.put("text", q)
                        stepOut.put("elapsed_ms", wRes.optLong("elapsed_ms", 0L))
                    }
                    else -> throw IllegalArgumentException("Unsupported batch action on Android: $action")
                }
            } catch (e: IllegalStateException) {
                val msg = e.message.orEmpty()
                if (msg.startsWith(SensitiveScreenGuard.ERROR_PREFIX_BLOCKED)) {
                    val rawJson = msg.removePrefix(SensitiveScreenGuard.ERROR_PREFIX_BLOCKED).trim()
                    val enriched = runCatching { JSONObject(rawJson) }.getOrNull()
                    if (enriched != null) {
                        enriched.put("failed_step_index", i)
                        enriched.put("completed_steps_count", completed.length())
                        enriched.put("total_steps", count)
                        throw IllegalStateException(SensitiveScreenGuard.ERROR_PREFIX_BLOCKED + enriched.toString())
                    }
                }
                throw e
            }
            completed.put(action)
            stepResults.put(stepOut)
        }
        val res = JSONObject().apply {
            put("ok", true)
            if (resumeFromStep > 0) put("resumed_from_step", resumeFromStep)
            put("completed_steps", completed)
            put("step_results", stepResults)
            put("elapsed_ms", System.currentTimeMillis() - started)
        }
        return maybeAttachPostScreenshot(res, args, 350)
    }

    private fun execListApps(args: JSONObject): String {
        val filter = args.optString("app", "").lowercase()
        val pm = context.packageManager
        val launchIntent = Intent(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_LAUNCHER)
        val infos = pm.queryIntentActivities(launchIntent, 0)
        val arr = JSONArray()
        for (ri in infos) {
            val label = ri.loadLabel(pm).toString()
            val pkg = ri.activityInfo.packageName
            if (filter.isEmpty() || label.lowercase().contains(filter) || pkg.lowercase().contains(filter)) {
                arr.put(JSONObject().apply {
                    put("name", label)
                    put("package", pkg)
                })
            }
        }
        return JSONObject().put("apps", arr).put("count", arr.length()).toString()
    }

    private fun execCloseApp(args: JSONObject): String {
        val raw = args.optString("app", "").ifBlank { throw IllegalArgumentException("Missing package name in 'app'") }
        val pkg = resolvePackageByLabel(raw).replace(Regex("[^a-zA-Z0-9._]"), "")
        if (pkg.isEmpty()) throw IllegalArgumentException("Invalid package name: $raw")
        val sz = shizuku() ?: throw IllegalStateException("Closing/freezing apps requires Shizuku")
        val freeze = args.optBoolean("freeze", false)
        val (mode, out) = if (freeze) {
            val freezeOut = sz.execShell("am freeze $pkg", 5)
            if (freezeOut.startsWith("EXIT_CODE:0")) {
                Pair("freeze", freezeOut)
            } else {
                Pair("set_inactive", sz.execShell("am set-inactive $pkg true", 5))
            }
        } else {
            Pair("force_stop", sz.execShell("am force-stop $pkg", 5))
        }
        restoreMutedVirtualPackages(pkg)
        return JSONObject()
            .put("ok", true)
            .put("package", pkg)
            .put("mode", mode)
            .put("output", out)
            .toString()
    }

    private fun resolvePackageByLabel(labelOrPkg: String): String {
        val pm = context.packageManager
        if (pm.getLaunchIntentForPackage(labelOrPkg) != null) return labelOrPkg
        val query = labelOrPkg.lowercase()
        val launchIntent = Intent(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_LAUNCHER)
        val infos = pm.queryIntentActivities(launchIntent, 0)
        var partialMatch: String? = null
        for (ri in infos) {
            val label = ri.loadLabel(pm).toString().lowercase()
            val pkg = ri.activityInfo.packageName
            if (label == query) return pkg
            if (partialMatch == null && (label.contains(query) || pkg.lowercase().contains(query))) {
                partialMatch = pkg
            }
        }
        return partialMatch ?: labelOrPkg
    }

    private fun isPrimaryDisplayActive(): Boolean {
        val pm = context.getSystemService(Context.POWER_SERVICE) as PowerManager
        val km = context.getSystemService(Context.KEYGUARD_SERVICE) as KeyguardManager
        return pm.isInteractive && !km.isKeyguardLocked
    }

    private fun resolveUriPackage(uriString: String): String? {
        val intent = runCatching { Intent(Intent.ACTION_VIEW, Uri.parse(uriString)) }.getOrNull()
            ?: return null
        val pm = context.packageManager
        val info = runCatching {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                pm.resolveActivity(
                    intent,
                    PackageManager.ResolveInfoFlags.of(PackageManager.MATCH_DEFAULT_ONLY.toLong())
                )
            } else {
                @Suppress("DEPRECATION")
                pm.resolveActivity(intent, PackageManager.MATCH_DEFAULT_ONLY)
            }
        }.getOrNull()
        val pkg = info?.activityInfo?.packageName?.trim().orEmpty()
        if (pkg.isEmpty() || pkg == "android" || !VirtualDisplayTaskParser.isSafePackageName(pkg)) {
            return null
        }
        return pkg
    }

    private fun execOpen(args: JSONObject): String {
        val rawTarget = args.optString("target", "").trim()
        if (rawTarget.isEmpty()) throw IllegalArgumentException("Missing 'target'")
        val isUri = rawTarget.contains("://")
        val resolved = if (isUri) rawTarget else resolvePackageByLabel(rawTarget)

        val wantsSecondaryDisplay = args.optBoolean("virtual_display", false) ||
            args.optInt("screen", 0) > 0
        val szEngine = shizuku()
        if (wantsSecondaryDisplay) {
            if (szEngine == null) {
                throw IllegalStateException("Launching '$resolved' on virtual display requires Shizuku engine")
            }
            val conflictPkg = if (isUri) resolveUriPackage(resolved) else resolved
            if (!conflictPkg.isNullOrEmpty() && isPrimaryDisplayActive()) {
                val stackOut = runCatching { szEngine.execShell("am stack list", 4) }.getOrDefault("")
                if (stackOut.startsWith("EXIT_CODE:0")) {
                    VirtualDisplayTaskParser.detectDisplay0LaunchConflict(
                        stackListOutput = stackOut,
                        targetPackage = conflictPkg,
                        primaryDisplayActive = true,
                    )?.let { conflict ->
                        val msg = VirtualDisplayTaskParser.formatDisplay0ConflictMessage(conflict)
                        MeshClientService.appendLog(
                            "Blocked virtual-display launch of '${conflict.targetPackage}': active on Display 0"
                        )
                        throw IllegalStateException(msg)
                    }
                }
            }
        }

        val displayId = resolveDisplayId(args)
        ensureScreenReady(displayId, allowUnlock = true)

        if (szEngine != null) {
            val muteRequested = displayId > 0 && !isUri && args.optBoolean("mute_audio", true)
            val muted = if (muteRequested) muteVirtualPackage(szEngine, resolved) else false
            if (szEngine.launchApp(resolved, displayId)) {
                return JSONObject()
                    .put("ok", true)
                    .put("opened", resolved)
                    .put("engine", "shizuku")
                    .put("display_id", displayId)
                    .apply { if (displayId > 0 && !isUri) put("audio_muted", muted) }
                    .toString()
            }
            if (muted) {
                restoreMutedVirtualPackages(resolved)
            }
            if (displayId > 0) {
                throw IllegalStateException("Failed to launch '$resolved' on virtual display #$displayId via Shizuku")
            }
        } else if (displayId > 0) {
            throw IllegalStateException("Launching '$resolved' on virtual display #$displayId requires Shizuku engine")
        }

        val intent = if (isUri) {
            Intent(Intent.ACTION_VIEW, Uri.parse(resolved))
        } else {
            context.packageManager.getLaunchIntentForPackage(resolved)
                ?: throw IllegalArgumentException("App package not found: $rawTarget")
        }
        intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_RESET_TASK_IF_NEEDED)
        context.startActivity(intent)
        return JSONObject()
            .put("ok", true)
            .put("opened", resolved)
            .put("engine", "activity")
            .put("display_id", 0)
            .toString()
    }

    private fun execNotify(args: JSONObject): String {
        val title = args.optString("title", "PraxLink")
        val body = args.optString("body", "")
        val nm = context.getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        val chId = "praxlink_alerts"
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            nm.createNotificationChannel(NotificationChannel(chId, "PraxLink Alerts", NotificationManager.IMPORTANCE_HIGH))
        }
        val n = NotificationCompat.Builder(context, chId)
            .setSmallIcon(android.R.drawable.ic_dialog_info)
            .setContentTitle(title)
            .setContentText(body)
            .setAutoCancel(true)
            .build()
        nm.notify((System.currentTimeMillis() % 100000).toInt(), n)
        return JSONObject().put("ok", true).toString()
    }

    private fun execClipboard(args: JSONObject): String {
        val action = args.optString("action", "read").lowercase()
        return if (action == "write") {
            val text = args.optString("text", "")
            setClipboardOnMain(text)
            JSONObject().put("ok", true).put("written", text.length).toString()
        } else {
            val txt = readClipboardOnMain()
            JSONObject().put("ok", true).put("text", txt).toString()
        }
    }

    private fun checkNotificationGuardOrThrow(
        args: JSONObject,
        guardHash: String,
        pkg: String,
        matchedRule: String,
        summary: String,
    ) {
        val approvedHash = args.optString(SensitiveScreenGuard.APPROVED_HASH_KEY, "").trim()
        if (approvedHash.isNotEmpty() && approvedHash == guardHash) return
        val payload = JSONObject().apply {
            put("code", if (approvedHash.isNotEmpty()) "guard_approval_stale" else "SENSITIVE_GUARD_BLOCKED")
            put("frame_hash", guardHash)
            put("package", pkg.ifBlank { "unknown" })
            put("guard_tier", "target")
            put("matched_rule", matchedRule)
            put("target_summary", summary.take(120))
            if (approvedHash.isNotEmpty()) {
                put("approved_hash", approvedHash)
            }
        }
        val prefix = if (approvedHash.isNotEmpty()) {
            SensitiveScreenGuard.ERROR_PREFIX_STALE
        } else {
            SensitiveScreenGuard.ERROR_PREFIX_BLOCKED
        }
        throw IllegalStateException(prefix + payload.toString())
    }

    private fun execNotifications(args: JSONObject): String {
        val action = args.optString("action", "list").trim().lowercase().ifEmpty { "list" }
        val granted = PraxLinkNotificationListenerService.isPermissionGranted(context)
        val svc = PraxLinkNotificationListenerService.instance
        val connected = svc != null

        if (!granted) {
            return JSONObject().apply {
                put("ok", true)
                put("action", action)
                put("permission_granted", false)
                put("listener_connected", false)
                put("buffer_size", 0)
                put("count", 0)
                put("notifications", JSONArray())
                put(
                    "hint",
                    "Notification Access is optional and currently OFF. Grant it in PraxLink -> Notification Access Settings to read or dismiss Android notifications."
                )
            }.toString()
        }

        val pkgFilter = args.optString("package_name", "").trim()
            .ifEmpty { args.optString("app", "").trim() }
            .ifEmpty { null }

        return when (action) {
            "list" -> {
                val textFilter = args.optString("text", "").trim().ifEmpty { null }
                val sinceMs = if (args.has("since_ms") && !args.isNull("since_ms")) {
                    args.optLong("since_ms", 0L).takeIf { it > 0L }
                } else null
                val limit = args.optInt("limit", 50).coerceIn(1, NotificationRingBuffer.MAX_ENTRIES)
                val privacyMode = args.optBoolean("privacy_mode", false)
                val activeOnly = args.optBoolean("active_only", false)

                val items = PraxLinkNotificationListenerService.buffer.query(
                    packageName = pkgFilter,
                    textQuery = textFilter,
                    sinceMs = sinceMs,
                    limit = limit,
                    privacyMode = privacyMode,
                    activeOnly = activeOnly,
                )
                val arr = JSONArray()
                items.forEachIndexed { idx, item ->
                    arr.put(JSONObject().apply {
                        put("index", idx)
                        put("id", item.id)
                        put("key", item.key)
                        put("package_name", item.packageName)
                        put("app", item.packageName)
                        put("title", item.title)
                        put("text", item.text)
                        put("post_time_ms", item.postTimeMs)
                        put("ongoing", item.ongoing)
                        put("active", item.active)
                        put("category", item.category)
                        put("sensitive", item.sensitive)
                    })
                }
                JSONObject().apply {
                    put("ok", true)
                    put("action", "list")
                    put("permission_granted", true)
                    put("listener_connected", connected)
                    put("privacy_mode", privacyMode)
                    put("buffer_size", PraxLinkNotificationListenerService.buffer.size())
                    put("count", items.size)
                    put("notifications", arr)
                }.toString()
            }
            "dismiss" -> {
                if (svc == null) {
                    return JSONObject().apply {
                        put("ok", false)
                        put("action", "dismiss")
                        put("permission_granted", true)
                        put("listener_connected", false)
                        put("error", "NotificationListenerService is not connected yet; toggle Notification Access or wait a moment.")
                    }.toString()
                }
                val explicitKey = args.optString("key", "").trim()
                val target: NotificationEntry? = if (explicitKey.isNotEmpty()) {
                    PraxLinkNotificationListenerService.buffer.findByKey(explicitKey)
                } else if (args.has("index") && !args.isNull("index")) {
                    val idx = args.optInt("index", -1)
                    val list = PraxLinkNotificationListenerService.buffer.query(
                        packageName = pkgFilter,
                        limit = NotificationRingBuffer.MAX_ENTRIES,
                        activeOnly = false,
                    )
                    if (idx in list.indices) list[idx] else null
                } else {
                    throw IllegalArgumentException("desktop_notifications action='dismiss' requires 'key' or 'index'")
                }

                if (target == null) {
                    return JSONObject().apply {
                        put("ok", false)
                        put("action", "dismiss")
                        put("error", "Notification not found in ring buffer")
                    }.toString()
                }
                val expectedApp = args.optString("expected_app", "").trim()
                if (expectedApp.isNotEmpty() && !target.packageName.contains(expectedApp, ignoreCase = true)) {
                    return JSONObject().apply {
                        put("ok", false)
                        put("action", "dismiss")
                        put("error", "Identity guard mismatch: expected_app='$expectedApp', actual='${target.packageName}'")
                    }.toString()
                }
                val expectedTitle = args.optString("expected_title", "").trim()
                if (expectedTitle.isNotEmpty() && !target.title.contains(expectedTitle, ignoreCase = true)) {
                    return JSONObject().apply {
                        put("ok", false)
                        put("action", "dismiss")
                        put("error", "Identity guard mismatch: expected_title='$expectedTitle', actual='${target.title}'")
                    }.toString()
                }
                if (target.sensitive) {
                    val guardHash = "notif_" + Integer.toHexString(target.key.hashCode())
                    checkNotificationGuardOrThrow(
                        args = args,
                        guardHash = guardHash,
                        pkg = target.packageName,
                        matchedRule = "notification:sensitive_dismiss",
                        summary = "dismiss ${target.packageName}: ${target.title}".trim(),
                    )
                }
                val dismissed = svc.dismissByKey(target.key)
                JSONObject().apply {
                    put("ok", dismissed)
                    put("action", "dismiss")
                    put("key", target.key)
                    put("package_name", target.packageName)
                    put("dismissed", dismissed)
                }.toString()
            }
            "dismiss_all" -> {
                if (svc == null) {
                    return JSONObject().apply {
                        put("ok", false)
                        put("action", "dismiss_all")
                        put("permission_granted", true)
                        put("listener_connected", false)
                        put("error", "NotificationListenerService is not connected yet.")
                    }.toString()
                }
                val activeTargets = PraxLinkNotificationListenerService.buffer.query(
                    packageName = pkgFilter,
                    limit = NotificationRingBuffer.MAX_ENTRIES,
                    activeOnly = true,
                ).filter { !it.ongoing }
                val sensitiveHits = activeTargets.filter { it.sensitive }
                if (sensitiveHits.isNotEmpty()) {
                    val guardHash = "notif_all_" + Integer.toHexString(
                        sensitiveHits.joinToString("|") { it.key }.hashCode()
                    )
                    checkNotificationGuardOrThrow(
                        args = args,
                        guardHash = guardHash,
                        pkg = pkgFilter ?: sensitiveHits.first().packageName,
                        matchedRule = "notification:sensitive_dismiss_all",
                        summary = "dismiss_all (${sensitiveHits.size} sensitive active notifications)",
                    )
                }
                val count = svc.dismissAll(pkgFilter)
                JSONObject().apply {
                    put("ok", true)
                    put("action", "dismiss_all")
                    if (pkgFilter != null) put("package_name", pkgFilter)
                    put("dismissed_count", count)
                }.toString()
            }
            else -> throw IllegalArgumentException(
                "Unsupported desktop_notifications action '$action' on Android (supported: list, dismiss, dismiss_all)"
            )
        }
    }

    private fun execShell(args: JSONObject): String {
        val cmd = args.optString("command", "")
        val timeout = args.optInt("timeout_sec", 8).coerceIn(1, 20)
        val sz = shizuku()
        val output = if (sz != null) {
            sz.execShell(cmd, timeout)
        } else {
            val proc = ProcessBuilder("sh", "-c", cmd).redirectErrorStream(true).start()
            val text = proc.inputStream.bufferedReader().readText()
            proc.waitFor(timeout.toLong(), TimeUnit.SECONDS)
            "EXIT_CODE:${proc.exitValue()}\n$text"
        }
        return JSONObject().put("status", "exited").put("output", output).toString()
    }

    private fun setClipboardOnMain(text: String) {
        val latch = CountDownLatch(1)
        Handler(Looper.getMainLooper()).post {
            runCatching {
                val cm = context.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
                cm.setPrimaryClip(ClipData.newPlainText("PraxLink", text))
            }
            latch.countDown()
        }
        latch.await(2, TimeUnit.SECONDS)
    }

    private fun readClipboardOnMain(): String {
        val latch = CountDownLatch(1)
        var text = ""
        Handler(Looper.getMainLooper()).post {
            runCatching {
                val cm = context.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
                text = cm.primaryClip?.getItemAt(0)?.coerceToText(context)?.toString().orEmpty()
            }
            latch.countDown()
        }
        latch.await(2, TimeUnit.SECONDS)
        return text
    }
}
