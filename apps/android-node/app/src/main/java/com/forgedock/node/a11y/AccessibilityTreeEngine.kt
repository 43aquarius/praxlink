package com.forgedock.node.a11y

import android.graphics.Rect
import android.os.Build
import android.os.Bundle
import android.view.accessibility.AccessibilityNodeInfo
import android.view.accessibility.AccessibilityWindowInfo
import com.forgedock.node.exec.SettleConfirmPolicy
import org.json.JSONArray
import org.json.JSONObject
import java.security.MessageDigest
import java.util.IdentityHashMap
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.atomic.AtomicInteger
import kotlin.math.abs

/**
 * Shared Accessibility tree engine used by both [ForgeDockAccessibilityService] (app process)
 * and [com.forgedock.node.shizuku.ShizukuUserService] (UID 2000 UiAutomation process).
 *
 * Tracks every obtained AccessibilityNodeInfo / AccessibilityWindowInfo in a per-call
 * [NodeScope] backed by [IdentityHashMap] and safely recycles them in `finally`.
 */
class AccessibilityTreeEngine {

    interface WindowProvider {
        fun rootInActiveWindow(): AccessibilityNodeInfo?
        fun windows(): List<AccessibilityWindowInfo>
        fun windowsOnDisplay(displayId: Int): List<AccessibilityWindowInfo>
    }

    data class CachedRef(
        val bounds: Rect,
        val text: String,
        val className: String,
        val nativeId: String = "",
        val childCount: Int = 0,
        val path: List<Int> = emptyList(),
        val displayId: Int = 0,
        val packageName: String = "",
        val frameHash: String = ""
    )

    data class ResolvedTextTarget(
        val refId: String,
        val bounds: Rect,
        val centerNormX: Int,
        val centerNormY: Int,
        val label: String,
        val rowText: String,
        val displayId: Int = 0
    )

    data class HitTestInfo(
        val found: Boolean = true,
        val staleReason: String = "",
        val bounds: Rect = Rect(),
        val selfText: String = "",
        val selfDesc: String = "",
        val rowText: String = "",
        val className: String = "",
        val nativeId: String = "",
        val clickable: Boolean = false,
        val editable: Boolean = false,
        val isPassword: Boolean = false,
        val inWebView: Boolean = false,
        val packageName: String = "",
        val displayId: Int = 0
    ) {
        fun toJson(): JSONObject = JSONObject().apply {
            put("found", found)
            if (staleReason.isNotEmpty()) put("stale_reason", staleReason)
            put("bounds", JSONArray().put(bounds.left).put(bounds.top).put(bounds.right).put(bounds.bottom))
            put("self_text", selfText)
            put("self_desc", selfDesc)
            put("row_text", rowText)
            put("class_name", className)
            put("native_id", nativeId)
            put("clickable", clickable)
            put("editable", editable)
            put("is_password", isPassword)
            put("in_webview", inWebView)
            put("package", packageName)
            put("display_id", displayId)
        }

        companion object {
            fun fromJson(obj: JSONObject?): HitTestInfo? {
                if (obj == null) return null
                val b = obj.optJSONArray("bounds")
                val rect = if (b != null && b.length() == 4) {
                    Rect(b.optInt(0), b.optInt(1), b.optInt(2), b.optInt(3))
                } else {
                    Rect()
                }
                return HitTestInfo(
                    found = obj.optBoolean("found", true),
                    staleReason = obj.optString("stale_reason", ""),
                    bounds = rect,
                    selfText = obj.optString("self_text", ""),
                    selfDesc = obj.optString("self_desc", ""),
                    rowText = obj.optString("row_text", ""),
                    className = obj.optString("class_name", ""),
                    nativeId = obj.optString("native_id", ""),
                    clickable = obj.optBoolean("clickable", false),
                    editable = obj.optBoolean("editable", false),
                    isPassword = obj.optBoolean("is_password", false),
                    inWebView = obj.optBoolean("in_webview", false),
                    packageName = obj.optString("package", ""),
                    displayId = obj.optInt("display_id", 0)
                )
            }
        }
    }

    data class PageSensitivity(
        val frameHash: String,
        val packageName: String,
        val matchedPageRule: String?,
        val hasFocusedPassword: Boolean
    ) {
        fun toJson(): JSONObject = JSONObject().apply {
            put("frame_hash", frameHash)
            put("package", packageName)
            if (matchedPageRule != null) put("matched_page_rule", matchedPageRule)
            put("has_focused_password", hasFocusedPassword)
        }

        companion object {
            fun fromJson(obj: JSONObject?): PageSensitivity? {
                if (obj == null) return null
                return PageSensitivity(
                    frameHash = obj.optString("frame_hash", "empty"),
                    packageName = obj.optString("package", "unknown"),
                    matchedPageRule = obj.optString("matched_page_rule", "").ifEmpty { null },
                    hasFocusedPassword = obj.optBoolean("has_focused_password", false)
                )
            }
        }
    }

    private data class FlatNode(
        val node: AccessibilityNodeInfo,
        val path: List<Int>,
        val rect: Rect,
        val text: String,
        val desc: String,
        val viewId: String,
        val cls: String,
        val clickable: Boolean,
        val parentClickable: Boolean,
        val editable: Boolean,
        val childCount: Int,
        val cx: Int,
        val cy: Int,
        val x1: Int,
        val y1: Int,
        val x2: Int,
        val y2: Int
    )

    private class NodeScope {
        private val nodes = IdentityHashMap<AccessibilityNodeInfo, Boolean>()
        private val windows = IdentityHashMap<AccessibilityWindowInfo, Boolean>()

        fun track(node: AccessibilityNodeInfo?): AccessibilityNodeInfo? {
            if (node != null) nodes[node] = true
            return node
        }

        fun trackWindow(win: AccessibilityWindowInfo?): AccessibilityWindowInfo? {
            if (win != null) windows[win] = true
            return win
        }

        fun childOf(parent: AccessibilityNodeInfo, index: Int): AccessibilityNodeInfo? {
            return track(runCatching { parent.getChild(index) }.getOrNull())
        }

        fun parentOf(node: AccessibilityNodeInfo?): AccessibilityNodeInfo? {
            return track(runCatching { node?.parent }.getOrNull())
        }

        fun recycleAll() {
            if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) {
                for (n in nodes.keys) {
                    runCatching {
                        @Suppress("DEPRECATION")
                        n.recycle()
                    }
                }
                for (w in windows.keys) {
                    runCatching {
                        @Suppress("DEPRECATION")
                        w.recycle()
                    }
                }
            }
            nodes.clear()
            windows.clear()
        }
    }

    companion object {
        private val COUNTDOWN_NOISE_REGEX = Regex("\\b\\d{1,3}\\s*(?:s|sec|秒)\\b", RegexOption.IGNORE_CASE)
        private val CLOCK_NOISE_REGEX = Regex("\\b\\d{1,2}:\\d{2}(?::\\d{2})?\\b")
    }

    private val refCache = ConcurrentHashMap<String, CachedRef>()

    fun getCachedRef(refId: String): CachedRef? = refCache[refId]

    fun clearRefCache() {
        refCache.clear()
    }

    private fun rootForDisplay(
        provider: WindowProvider,
        displayId: Int,
        scope: NodeScope
    ): AccessibilityNodeInfo? {
        if (displayId <= 0) {
            scope.track(runCatching { provider.rootInActiveWindow() }.getOrNull())?.let { return it }
            val wins = runCatching { provider.windows() }.getOrDefault(emptyList())
            wins.forEach { scope.trackWindow(it) }
            return pickBestWindowRoot(wins, scope)
        }
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) return null
        val displayWindows = runCatching { provider.windowsOnDisplay(displayId) }.getOrDefault(emptyList())
        if (displayWindows.isEmpty()) return null
        displayWindows.forEach { scope.trackWindow(it) }
        return pickBestWindowRoot(displayWindows, scope)
    }

    private fun pickBestWindowRoot(
        displayWindows: List<AccessibilityWindowInfo>,
        scope: NodeScope
    ): AccessibilityNodeInfo? {
        val appWindows = displayWindows
            .filter { it.type == AccessibilityWindowInfo.TYPE_APPLICATION }
            .sortedByDescending { it.layer }
        for (w in appWindows) {
            if (w.isActive) {
                scope.track(runCatching { w.root }.getOrNull())?.let { return it }
            }
        }
        for (w in appWindows) {
            scope.track(runCatching { w.root }.getOrNull())?.let { return it }
        }
        val otherWindows = displayWindows
            .filter { it.type != AccessibilityWindowInfo.TYPE_INPUT_METHOD }
            .sortedByDescending { it.layer }
        for (w in otherWindows) {
            scope.track(runCatching { w.root }.getOrNull())?.let { return it }
        }
        return null
    }

    fun collectWindowSnapshots(
        provider: WindowProvider,
        displayId: Int = 0
    ): List<SettleConfirmPolicy.WindowSnapshot> {
        val scope = NodeScope()
        return try {
            val rawWindows = if (displayId > 0) {
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                    runCatching { provider.windowsOnDisplay(displayId) }.getOrDefault(emptyList())
                } else {
                    emptyList()
                }
            } else {
                val base = runCatching { provider.windows() }.getOrDefault(emptyList())
                if (base.isNotEmpty() || Build.VERSION.SDK_INT < Build.VERSION_CODES.R) base
                else runCatching { provider.windowsOnDisplay(0) }.getOrDefault(emptyList())
            }
            rawWindows.forEach { scope.trackWindow(it) }
            val out = ArrayList<SettleConfirmPolicy.WindowSnapshot>(rawWindows.size)
            for (w in rawWindows) {
                val rect = Rect()
                runCatching { w.getBoundsInScreen(rect) }
                val root = scope.track(runCatching { w.root }.getOrNull())
                val pkg = root?.packageName?.toString().orEmpty()
                out.add(
                    SettleConfirmPolicy.WindowSnapshot(
                        id = w.id,
                        type = w.type,
                        packageName = pkg,
                        left = rect.left,
                        top = rect.top,
                        right = rect.right,
                        bottom = rect.bottom,
                        layer = w.layer,
                        active = w.isActive
                    )
                )
            }
            out
        } finally {
            scope.recycleAll()
        }
    }

    fun listWindowsJson(provider: WindowProvider, displayId: Int = 0): JSONArray {
        val scope = NodeScope()
        return try {
            val rawWindows = if (displayId > 0 && Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                runCatching { provider.windowsOnDisplay(displayId) }.getOrDefault(emptyList())
            } else {
                runCatching { provider.windows() }.getOrDefault(emptyList())
            }
            rawWindows.forEach { scope.trackWindow(it) }
            val arr = JSONArray()
            val seen = HashSet<String>()
            for (w in rawWindows) {
                val root = scope.track(runCatching { w.root }.getOrNull())
                val pkg = root?.packageName?.toString().orEmpty()
                val title = w.title?.toString().orEmpty().ifBlank { pkg }
                val rect = Rect()
                runCatching { w.getBoundsInScreen(rect) }
                val key = "${w.id}:$pkg:$title:${rect.left},${rect.top},${rect.right},${rect.bottom}"
                if (seen.add(key)) {
                    arr.put(JSONObject().apply {
                        put("window_id", w.id.toString())
                        put("id", w.id)
                        put("type", w.type)
                        put("layer", w.layer)
                        put("active", w.isActive)
                        put("pid", 0)
                        put("process", pkg)
                        put("package", pkg)
                        put("title", title)
                        put("bounds", JSONArray().put(rect.left).put(rect.top).put(rect.right).put(rect.bottom))
                    })
                }
            }
            arr
        } finally {
            scope.recycleAll()
        }
    }

    private fun sanitizeTextForHash(raw: String, cls: String, isFocusedEditable: Boolean): String {
        if (raw.isEmpty()) return ""
        if (cls.contains("ProgressBar", ignoreCase = true) || cls.contains("SeekBar", ignoreCase = true)) {
            return ""
        }
        if (isFocusedEditable) return ""
        val noCountdown = COUNTDOWN_NOISE_REGEX.replace(raw, "")
        return CLOCK_NOISE_REGEX.replace(noCountdown, "").trim()
    }

    private fun isWebViewNode(node: AccessibilityNodeInfo?, scope: NodeScope): Boolean {
        var cur = node
        var hops = 0
        while (cur != null && hops <= 10) {
            val c = cur.className?.toString().orEmpty()
            if (c.contains("WebView", ignoreCase = true)) return true
            cur = scope.parentOf(cur)
            hops++
        }
        return false
    }

    private fun isDegenerateBounds(rect: Rect): Boolean {
        return rect.width() <= 1 || rect.height() <= 1
    }

    private fun isStrictlyOutsideViewport(rect: Rect, screenW: Int, screenH: Int): Boolean {
        return rect.right <= 0 || rect.bottom <= 0 || rect.left >= screenW || rect.top >= screenH
    }

    private fun isOutOfViewport(rect: Rect, screenW: Int, screenH: Int): Boolean {
        if (isDegenerateBounds(rect)) return true
        return isStrictlyOutsideViewport(rect, screenW, screenH)
    }

    private fun shouldJoinWithoutSpace(prev: String, cur: String): Boolean {
        if (prev.isEmpty() || cur.isEmpty()) return true
        val last = prev.last()
        val first = cur.first()
        if (last in "+-/(（¥￥" || first in "/)）%:,.") return true
        if (prev.length <= 2 && cur.length <= 4 && cur.all { it.isDigit() || it in "./%" }) return true
        return false
    }

    private fun isMergeableTextLeaf(obj: JSONObject): Boolean {
        if (obj.has("children")) return false
        if (obj.optBoolean("clickable", false) || obj.optBoolean("editable", false)) return false
        if (obj.optString("description", "").isNotEmpty() || obj.optString("native_id", "").isNotEmpty()) return false
        return obj.optString("name", "").isNotEmpty()
    }

    private fun compactChildren(children: MutableList<JSONObject>): JSONArray {
        val merged = mutableListOf<JSONObject>()
        for (child in children) {
            if (merged.isNotEmpty() && isMergeableTextLeaf(merged.last()) && isMergeableTextLeaf(child)) {
                val prev = merged.last()
                val prevCenter = prev.optJSONArray("center_1000")
                val curCenter = child.optJSONArray("center_1000")
                val sameLine = prevCenter != null && curCenter != null &&
                    abs(prevCenter.optInt(1, -999) - curCenter.optInt(1, 999)) <= 15
                if (sameLine) {
                    val prevName = prev.optString("name", "")
                    val curName = child.optString("name", "")
                    val sep = if (shouldJoinWithoutSpace(prevName, curName)) "" else " "
                    prev.put("name", prevName + sep + curName)
                    continue
                }
            }
            merged.add(child)
        }
        val arr = JSONArray()
        for (item in merged) arr.put(item)
        return arr
    }

    fun captureSnapshot(
        provider: WindowProvider,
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
        val scope = NodeScope()
        return try {
            val cachedRoot = if (!rootRef.isNullOrBlank()) {
                refCache[rootRef]
                    ?: throw IllegalArgumentException("Unknown or stale root_ref: $rootRef")
            } else {
                null
            }
            val effectiveDisplayId = cachedRoot?.displayId ?: displayId
            val activeRoot = rootForDisplay(provider, effectiveDisplayId, scope)
            val activePkg = activeRoot?.packageName?.toString() ?: "unknown"
            val (startNode, startPath) = if (cachedRoot != null) {
                resolveCachedNodeWithPath(activeRoot, cachedRoot, scope)
                    ?: throw IllegalArgumentException("Could not locate root_ref in active window: $rootRef")
            } else {
                Pair(activeRoot, emptyList())
            }

            val snapId = "s" + UUID.randomUUID().toString().replace("-", "").take(6)
            if (refCache.size > 1500) {
                refCache.clear()
            }

            val effectiveTextLimit = textLimit.coerceIn(16, 4000)
            val effectiveMaxNodes = maxTreeNodes.coerceIn(10, 2000)
            val maxVisited = (effectiveMaxNodes * 8).coerceAtMost(8000)
            val counter = AtomicInteger(0)
            val visited = AtomicInteger(0)
            var omittedNodes = 0
            var textTruncatedFields = 0
            val hashBuilder = StringBuilder()
            val maxRawDepth = (maxDepth + 36).coerceAtMost(64)
            val pendingRefs = ArrayList<Pair<String, CachedRef>>(64)

            fun truncateField(raw: String): String {
                if (raw.length <= effectiveTextLimit) return raw
                textTruncatedFields += 1
                return raw.take(effectiveTextLimit - 1) + "…"
            }

            fun walk(node: AccessibilityNodeInfo?, rawDepth: Int, semDepth: Int, path: List<Int>): JSONObject? {
                if (node == null || rawDepth > maxRawDepth || semDepth > maxDepth) return null
                if (counter.get() >= effectiveMaxNodes || visited.incrementAndGet() > maxVisited) {
                    omittedNodes += 1
                    return null
                }
                val rect = Rect()
                node.getBoundsInScreen(rect)
                val childCount = node.childCount

                if (visibleOnly && rawDepth > 0) {
                    if (childCount == 0) {
                        if (isOutOfViewport(rect, screenW, screenH) || !node.isVisibleToUser) return null
                    } else {
                        if (!isDegenerateBounds(rect) && isStrictlyOutsideViewport(rect, screenW, screenH)) return null
                    }
                }

                val text = truncateField(node.text?.toString()?.trim().orEmpty())
                val desc = truncateField(node.contentDescription?.toString()?.trim().orEmpty())
                val viewId = node.viewIdResourceName?.substringAfterLast("/")?.trim().orEmpty()
                val cls = node.className?.toString()?.substringAfterLast(".")?.trim().orEmpty()
                val clickable = node.isClickable || node.isLongClickable || node.isEditable || node.isCheckable

                val hasOwnInfo = text.isNotEmpty() || desc.isNotEmpty() || viewId.isNotEmpty() || clickable
                val isPureSingleWrapper = compact && (!hasOwnInfo || isDegenerateBounds(rect)) && childCount == 1
                val nextSemDepth = if (isPureSingleWrapper) semDepth else semDepth + 1

                val childObjects = mutableListOf<JSONObject>()
                for (i in 0 until childCount) {
                    val child = scope.childOf(node, i) ?: continue
                    val childObj = walk(child, rawDepth + 1, nextSemDepth, path + i)
                    if (childObj != null) childObjects.add(childObj)
                }

                if (compact && !hasOwnInfo && childObjects.size == 1) {
                    return childObjects[0]
                }
                if (visibleOnly && rawDepth > 0 && isDegenerateBounds(rect) && childObjects.isEmpty()) {
                    return null
                }

                if (interactiveOnly && !clickable && text.isEmpty() && desc.isEmpty() && childObjects.isEmpty()) {
                    return null
                }
                if (!hasOwnInfo && childObjects.isEmpty()) return null

                val childrenArr = if (compact && childObjects.size > 1) {
                    compactChildren(childObjects)
                } else {
                    JSONArray().apply { childObjects.forEach { put(it) } }
                }

                val idx = counter.incrementAndGet()
                val refId = "@$snapId:e$idx"
                pendingRefs.add(
                    refId to CachedRef(
                        bounds = Rect(rect),
                        text = text.ifEmpty { desc },
                        className = cls,
                        nativeId = viewId,
                        childCount = childCount,
                        path = path,
                        displayId = effectiveDisplayId,
                        packageName = activePkg
                    )
                )

                val nx = ((rect.centerX().toFloat() / screenW.coerceAtLeast(1)) * 1000f).toInt().coerceIn(0, 1000)
                val ny = ((rect.centerY().toFloat() / screenH.coerceAtLeast(1)) * 1000f).toInt().coerceIn(0, 1000)
                val focusedEditable = node.isEditable && node.isFocused
                val hText = sanitizeTextForHash(text, cls, focusedEditable)
                val hDesc = sanitizeTextForHash(desc, cls, focusedEditable)
                val stateBits = (if (node.isChecked) 1 else 0) or (if (node.isSelected) 2 else 0)
                hashBuilder.append(cls).append('|').append(hText).append('|').append(hDesc)
                    .append('|').append(stateBits).append('|').append(nx).append(',').append(ny).append(';')

                return JSONObject().apply {
                    put("ref_id", refId)
                    put("role", cls)
                    if (text.isNotEmpty()) put("name", text)
                    if (desc.isNotEmpty()) put("description", desc)
                    if (viewId.isNotEmpty()) put("native_id", viewId)
                    put("clickable", clickable)
                    put("editable", node.isEditable)
                    put("center_1000", JSONArray().put(nx).put(ny))
                    if (childrenArr.length() > 0) put("children", childrenArr)
                }
            }

            val tree = walk(startNode, 0, 0, startPath)
            val count = counter.get()
            val status = when {
                count == 0 -> "empty"
                count < 4 -> "thin"
                else -> "rich"
            }
            val frameHash = sha256Short(hashBuilder.toString())
            for ((refId, ref) in pendingRefs) {
                refCache[refId] = ref.copy(frameHash = frameHash)
            }

            if (!previousFrame.isNullOrBlank() && previousFrame == frameHash) {
                return JSONObject().apply {
                    put("snapshot_id", snapId)
                    put("package", activePkg)
                    put("display_id", effectiveDisplayId)
                    put("tree_status", status)
                    put("element_count", count)
                    put("frame_hash", frameHash)
                    put("unchanged", true)
                }
            }

            val isTruncated = omittedNodes > 0 || textTruncatedFields > 0
            JSONObject().apply {
                put("snapshot_id", snapId)
                put("package", activePkg)
                put("display_id", effectiveDisplayId)
                put("tree_status", status)
                put("element_count", count)
                put("frame_hash", frameHash)
                put("coord_space", "0..1000")
                put("compact", compact)
                put("truncated", isTruncated)
                put("limits", JSONObject().apply {
                    put("text_limit", effectiveTextLimit)
                    put("max_tree_nodes", effectiveMaxNodes)
                })
                if (omittedNodes > 0) put("omitted_nodes", omittedNodes)
                if (textTruncatedFields > 0) put("text_truncated_fields", textTruncatedFields)
                put("tree", tree ?: JSONObject.NULL)
            }
        } finally {
            scope.recycleAll()
        }
    }

    private fun collectVisibleFlatNodes(
        startNode: AccessibilityNodeInfo?,
        startPath: List<Int>,
        screenW: Int,
        screenH: Int,
        visibleOnly: Boolean,
        scope: NodeScope
    ): List<FlatNode> {
        val out = mutableListOf<FlatNode>()
        val wF = screenW.coerceAtLeast(1).toFloat()
        val hF = screenH.coerceAtLeast(1).toFloat()

        fun walk(node: AccessibilityNodeInfo?, depth: Int, path: List<Int>, parentClickable: Boolean) {
            if (node == null || depth > 64 || out.size >= 700) return
            val rect = Rect()
            node.getBoundsInScreen(rect)
            val childCount = node.childCount

            if (visibleOnly && depth > 0) {
                if (childCount == 0) {
                    if (isOutOfViewport(rect, screenW, screenH) || !node.isVisibleToUser) return
                } else {
                    if (!isDegenerateBounds(rect) && isStrictlyOutsideViewport(rect, screenW, screenH)) return
                }
            }

            val nodeText = node.text?.toString()?.trim().orEmpty()
            val nodeDesc = node.contentDescription?.toString()?.trim().orEmpty()
            val nodeViewId = node.viewIdResourceName?.substringAfterLast("/")?.trim().orEmpty()
            val nodeCls = node.className?.toString()?.substringAfterLast(".")?.trim().orEmpty()
            val clickable = node.isClickable || node.isLongClickable || node.isEditable || node.isCheckable

            if (!isDegenerateBounds(rect) && (nodeText.isNotEmpty() || nodeDesc.isNotEmpty() || clickable || nodeViewId.isNotEmpty())) {
                val cx = ((rect.centerX().toFloat() / wF) * 1000f).toInt().coerceIn(0, 1000)
                val cy = ((rect.centerY().toFloat() / hF) * 1000f).toInt().coerceIn(0, 1000)
                val x1 = ((rect.left.toFloat() / wF) * 1000f).toInt().coerceIn(0, 1000)
                val y1 = ((rect.top.toFloat() / hF) * 1000f).toInt().coerceIn(0, 1000)
                val x2 = ((rect.right.toFloat() / wF) * 1000f).toInt().coerceIn(0, 1000)
                val y2 = ((rect.bottom.toFloat() / hF) * 1000f).toInt().coerceIn(0, 1000)
                out.add(
                    FlatNode(
                        node = node,
                        path = path,
                        rect = Rect(rect),
                        text = nodeText,
                        desc = nodeDesc,
                        viewId = nodeViewId,
                        cls = nodeCls,
                        clickable = clickable,
                        parentClickable = parentClickable,
                        editable = node.isEditable,
                        childCount = childCount,
                        cx = cx,
                        cy = cy,
                        x1 = x1,
                        y1 = y1,
                        x2 = x2,
                        y2 = y2
                    )
                )
            }

            for (i in 0 until childCount) {
                if (out.size >= 700) return
                walk(scope.childOf(node, i), depth + 1, path + i, clickable)
            }
        }

        walk(startNode, 0, startPath, false)
        return out
    }

    private fun hasPrefix(path: List<Int>, prefix: List<Int>): Boolean {
        if (prefix.isEmpty() || path.size < prefix.size) return false
        for (i in prefix.indices) {
            if (path[i] != prefix[i]) return false
        }
        return true
    }

    private fun findRowNodesFor(
        target: FlatNode,
        allNodes: List<FlatNode>,
        screenW: Int,
        screenH: Int,
        scope: NodeScope
    ): Triple<AccessibilityNodeInfo?, List<Int>, List<FlatNode>> {
        val wF = screenW.coerceAtLeast(1).toFloat()
        val hF = screenH.coerceAtLeast(1).toFloat()
        var bestParent: AccessibilityNodeInfo? = null
        var bestParentPath: List<Int> = emptyList()
        var immediateParent: AccessibilityNodeInfo? = null
        var immediateParentPath: List<Int> = emptyList()

        var cur = scope.parentOf(target.node)
        var hops = 1
        while (cur != null && hops <= 5 && target.path.size >= hops) {
            val candPath = target.path.dropLast(hops)
            if (hops == 1) {
                immediateParent = cur
                immediateParentPath = candPath
            }
            val pr = Rect()
            cur.getBoundsInScreen(pr)
            if (!isDegenerateBounds(pr)) {
                val pw = ((pr.width().toFloat() / wF) * 1000f).toInt()
                val ph = ((pr.height().toFloat() / hF) * 1000f).toInt()
                if (ph in 28..240 && pw >= 380) {
                    val structural = allNodes.filter { hasPrefix(it.path, candPath) }
                    if (structural.size in 2..24) {
                        return Triple(cur, candPath, structural)
                    }
                    if (bestParent == null) {
                        bestParent = cur
                        bestParentPath = candPath
                    }
                }
            }
            cur = scope.parentOf(cur)
            hops++
        }

        val bandNodes = allNodes.filter { other ->
            val oh = other.y2 - other.y1
            oh <= 180 && (
                abs(other.cy - target.cy) <= 46 ||
                    (other.y1 <= target.y2 + 16 && other.y2 >= target.y1 - 16 && abs(other.cy - target.cy) <= 62)
                )
        }
        val parentNode = bestParent ?: immediateParent
        val parentPath = if (bestParent != null) bestParentPath else immediateParentPath
        return Triple(parentNode, parentPath, bandNodes)
    }

    private fun buildRowText(rowNodes: List<FlatNode>): String {
        val seen = LinkedHashSet<String>()
        val sorted = rowNodes.sortedWith(compareBy<FlatNode>({ it.y1 / 24 }, { it.x1 }))
        for (n in sorted) {
            val lbl = n.text.ifEmpty { n.desc }.trim()
            if (lbl.isNotEmpty() && lbl.length <= 80) {
                seen.add(lbl)
            }
        }
        val joined = seen.joinToString(" | ")
        return if (joined.length > 140) joined.take(137) + "..." else joined
    }

    private fun isRowActionCandidate(other: FlatNode, anchor: FlatNode): Boolean {
        if (other.path == anchor.path) return false
        if (other.clickable || other.parentClickable) return true
        val lbl = other.text.ifEmpty { other.desc }
        return lbl.length in 1..14 && (other.cx >= anchor.cx + 100 || other.x1 >= 580)
    }

    private fun buildNearbyActions(
        anchor: FlatNode,
        rowNodes: List<FlatNode>,
        snapId: String,
        idxCounter: AtomicInteger,
        displayId: Int,
        activePkg: String
    ): JSONArray {
        val candidates = rowNodes
            .filter { isRowActionCandidate(it, anchor) }
            .sortedWith(
                compareBy<FlatNode>(
                    { abs(it.cy - anchor.cy) },
                    { if (it.clickable || it.parentClickable) 0 else 1 },
                    { if (it.cx > anchor.cx) 0 else 1 },
                    { -it.cx }
                )
            )
        val arr = JSONArray()
        val dedup = HashSet<String>()
        for (cand in candidates) {
            if (arr.length() >= 4) break
            val lbl = cand.text.ifEmpty { cand.desc }
            val key = "${lbl}|${cand.cx / 24}|${cand.cy / 24}"
            if (!dedup.add(key)) continue
            val aRef = "@$snapId:a${idxCounter.incrementAndGet()}"
            refCache[aRef] = CachedRef(
                bounds = Rect(cand.rect),
                text = lbl,
                className = cand.cls,
                nativeId = cand.viewId,
                childCount = cand.childCount,
                path = cand.path,
                displayId = displayId,
                packageName = activePkg
            )
            arr.put(JSONObject().apply {
                put("ref_id", aRef)
                put("role", cand.cls)
                if (lbl.isNotEmpty()) put("name", lbl)
                put("clickable", cand.clickable || cand.parentClickable)
                put("center_1000", JSONArray().put(cand.cx).put(cand.cy))
            })
        }
        return arr
    }

    fun findElements(
        provider: WindowProvider,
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
        val scope = NodeScope()
        return try {
            val cachedRoot = if (!rootRef.isNullOrBlank()) {
                refCache[rootRef]
                    ?: throw IllegalArgumentException("Unknown or stale root_ref: $rootRef")
            } else {
                null
            }
            val effectiveDisplayId = cachedRoot?.displayId ?: displayId
            val activeRoot = rootForDisplay(provider, effectiveDisplayId, scope)
            val activePkg = activeRoot?.packageName?.toString() ?: "unknown"
            val (startNode, startPath) = if (cachedRoot != null) {
                resolveCachedNodeWithPath(activeRoot, cachedRoot, scope)
                    ?: throw IllegalArgumentException("Could not locate root_ref in active window: $rootRef")
            } else {
                Pair(activeRoot, emptyList())
            }

            val snapId = "f" + UUID.randomUUID().toString().replace("-", "").take(6)
            if (refCache.size > 1500) {
                refCache.clear()
            }

            val effectiveLimit = if (first) 1 else limit.coerceIn(1, 100)
            val idxCounter = AtomicInteger(0)

            fun fieldMatches(candidate: String, query: String?): Boolean {
                if (query.isNullOrEmpty()) return true
                if (candidate.isEmpty()) return false
                return if (exact) {
                    candidate.equals(query, ignoreCase = true)
                } else {
                    candidate.contains(query, ignoreCase = true)
                }
            }

            val hasMainQuery = !text.isNullOrEmpty() || !name.isNullOrEmpty() || !description.isNullOrEmpty() ||
                !role.isNullOrEmpty() || !nativeId.isNullOrEmpty()

            fun matchesMainFilter(n: FlatNode): Boolean {
                val textOk = if (text.isNullOrEmpty()) true else (fieldMatches(n.text, text) || fieldMatches(n.desc, text))
                val nameOk = fieldMatches(n.text, name)
                val descOk = fieldMatches(n.desc, description)
                val roleOk = fieldMatches(n.cls, role)
                val idOk = fieldMatches(n.viewId, nativeId)
                return textOk && nameOk && descOk && roleOk && idOk
            }

            val allNodes = collectVisibleFlatNodes(startNode, startPath, screenW, screenH, visibleOnly, scope)
            val matchedPairs = mutableListOf<Pair<FlatNode, FlatNode?>>()

            if (!nearText.isNullOrBlank()) {
                val anchors = allNodes.filter { n ->
                    n.text.contains(nearText, ignoreCase = true) || n.desc.contains(nearText, ignoreCase = true)
                }
                val seenPaths = HashSet<List<Int>>()
                for (anchor in anchors) {
                    val (_, _, rowNodes) = findRowNodesFor(anchor, allNodes, screenW, screenH, scope)
                    val cands = if (hasMainQuery) {
                        rowNodes.filter { matchesMainFilter(it) }
                    } else {
                        rowNodes.filter { isRowActionCandidate(it, anchor) }
                    }.sortedWith(
                        compareBy<FlatNode>(
                            { if (it.path == anchor.path) 1 else 0 },
                            { abs(it.cy - anchor.cy) },
                            { if (it.clickable || it.parentClickable) 0 else 1 },
                            { if (it.cx > anchor.cx) 0 else 1 },
                            { -it.cx }
                        )
                    )
                    for (c in cands) {
                        if (seenPaths.add(c.path)) {
                            matchedPairs.add(Pair(c, anchor))
                        }
                    }
                }
            } else if (hasMainQuery) {
                for (n in allNodes) {
                    if (matchesMainFilter(n)) {
                        matchedPairs.add(Pair(n, null))
                    }
                }
            }

            val totalMatches = matchedPairs.size
            val matches = JSONArray()
            if (!countOnly) {
                for ((m, anchor) in matchedPairs.take(effectiveLimit)) {
                    val idx = idxCounter.incrementAndGet()
                    val refId = "@$snapId:e$idx"
                    val lbl = m.text.ifEmpty { m.desc }
                    refCache[refId] = CachedRef(
                        bounds = Rect(m.rect),
                        text = lbl,
                        className = m.cls,
                        nativeId = m.viewId,
                        childCount = m.childCount,
                        path = m.path,
                        displayId = effectiveDisplayId,
                        packageName = activePkg
                    )

                    val item = JSONObject().apply {
                        put("ref_id", refId)
                        put("role", m.cls)
                        if (m.text.isNotEmpty()) put("name", m.text)
                        if (m.desc.isNotEmpty()) put("description", m.desc)
                        if (m.viewId.isNotEmpty()) put("native_id", m.viewId)
                        put("clickable", m.clickable || m.parentClickable)
                        put("editable", m.editable)
                        put("center_1000", JSONArray().put(m.cx).put(m.cy))
                        put("bounds_1000", JSONArray().put(m.x1).put(m.y1).put(m.x2).put(m.y2))
                    }

                    if (includeContext) {
                        val contextTarget = anchor ?: m
                        val (parentNode, parentPath, rowNodes) = findRowNodesFor(contextTarget, allNodes, screenW, screenH, scope)
                        if (parentNode != null) {
                            val pr = Rect()
                            parentNode.getBoundsInScreen(pr)
                            val pRef = "@$snapId:p${idxCounter.incrementAndGet()}"
                            val pCls = parentNode.className?.toString()?.substringAfterLast(".")?.trim().orEmpty()
                            val pVid = parentNode.viewIdResourceName?.substringAfterLast("/")?.trim().orEmpty()
                            val pTxt = parentNode.text?.toString()?.trim().orEmpty()
                                .ifEmpty { parentNode.contentDescription?.toString()?.trim().orEmpty() }
                            refCache[pRef] = CachedRef(
                                bounds = Rect(pr),
                                text = pTxt,
                                className = pCls,
                                nativeId = pVid,
                                childCount = parentNode.childCount,
                                path = parentPath,
                                displayId = effectiveDisplayId,
                                packageName = activePkg
                            )
                            item.put("parent_ref", pRef)
                        }
                        val rowText = buildRowText(rowNodes)
                        if (rowText.isNotEmpty()) item.put("row_text", rowText)
                        val nearby = buildNearbyActions(m, rowNodes, snapId, idxCounter, effectiveDisplayId, activePkg)
                        if (nearby.length() > 0) item.put("nearby_actions", nearby)
                        if (anchor != null) {
                            val aTxt = anchor.text.ifEmpty { anchor.desc }
                            if (aTxt.isNotEmpty()) item.put("anchor_text", aTxt)
                        }
                    }
                    matches.put(item)
                }
            }

            JSONObject().apply {
                put("snapshot_id", snapId)
                put("package", activePkg)
                put("display_id", effectiveDisplayId)
                put("coord_space", "0..1000")
                put("total_matches", totalMatches)
                put("count", if (countOnly) totalMatches else matches.length())
                if (!countOnly) {
                    put("matches", matches)
                }
            }
        } finally {
            scope.recycleAll()
        }
    }

    fun resolveTextTarget(
        provider: WindowProvider,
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
    ): ResolvedTextTarget? {
        val limit = (nth + 8).coerceIn(8, 50)
        val res = findElements(
            provider = provider,
            screenW = screenW,
            screenH = screenH,
            text = text,
            role = role,
            nativeId = nativeId,
            exact = exact,
            rootRef = rootRef,
            limit = limit,
            first = false,
            countOnly = false,
            visibleOnly = visibleOnly,
            includeContext = true,
            nearText = nearText,
            displayId = displayId
        )
        return resolveTargetFromFindJson(res, nearText, nth)
    }

    fun resolveTargetFromFindJson(res: JSONObject, nearText: String?, nth: Int): ResolvedTextTarget? {
        val arr = res.optJSONArray("matches") ?: return null
        if (arr.length() == 0) return null

        val chosen: JSONObject = if (nth > 0) {
            if (nth >= arr.length()) return null
            arr.getJSONObject(nth)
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

        val refId = chosen.optString("ref_id", "")
        val cached = refCache[refId] ?: return null
        val center = chosen.optJSONArray("center_1000")
        val cx = center?.optInt(0, 500) ?: 500
        val cy = center?.optInt(1, 500) ?: 500
        val lbl = chosen.optString("name", "").ifEmpty { chosen.optString("description", "") }
        val rowText = chosen.optString("row_text", "")
        return ResolvedTextTarget(
            refId = refId,
            bounds = Rect(cached.bounds),
            centerNormX = cx,
            centerNormY = cy,
            label = lbl,
            rowText = rowText,
            displayId = cached.displayId
        )
    }

    fun inspectPageSensitivity(
        provider: WindowProvider,
        screenW: Int,
        screenH: Int,
        pageRegex: Regex?,
        displayId: Int = 0
    ): PageSensitivity {
        val scope = NodeScope()
        return try {
            val activeRoot = rootForDisplay(provider, displayId, scope)
            val pkg = activeRoot?.packageName?.toString() ?: "unknown"
            if (activeRoot == null) {
                return PageSensitivity("empty", pkg, null, false)
            }
            val hashBuilder = StringBuilder()
            var matchedRule: String? = null
            var hasFocusedPassword = false
            var count = 0
            val wF = screenW.coerceAtLeast(1).toFloat()
            val hF = screenH.coerceAtLeast(1).toFloat()

            fun walk(node: AccessibilityNodeInfo?, depth: Int) {
                if (node == null || depth > 48 || count >= 300) return
                val rect = Rect()
                node.getBoundsInScreen(rect)
                val childCount = node.childCount
                if (depth > 0) {
                    if (childCount == 0) {
                        if (isOutOfViewport(rect, screenW, screenH) || !node.isVisibleToUser) return
                    } else {
                        if (!isDegenerateBounds(rect) && isStrictlyOutsideViewport(rect, screenW, screenH)) return
                    }
                }
                val text = node.text?.toString()?.trim().orEmpty()
                val desc = node.contentDescription?.toString()?.trim().orEmpty()
                val cls = node.className?.toString()?.substringAfterLast(".")?.trim().orEmpty()

                if (node.isPassword && (node.isFocused || node.isEditable)) {
                    hasFocusedPassword = true
                }
                if (pageRegex != null && matchedRule == null) {
                    if (text.isNotEmpty()) {
                        pageRegex.find(text)?.let { matchedRule = it.value }
                    }
                    if (matchedRule == null && desc.isNotEmpty()) {
                        pageRegex.find(desc)?.let { matchedRule = it.value }
                    }
                }

                if (!isDegenerateBounds(rect) && (text.isNotEmpty() || desc.isNotEmpty() || node.isClickable || node.isCheckable || node.isSelected)) {
                    count++
                    val nx = ((rect.centerX().toFloat() / wF) * 1000f).toInt().coerceIn(0, 1000)
                    val ny = ((rect.centerY().toFloat() / hF) * 1000f).toInt().coerceIn(0, 1000)
                    val focusedEditable = node.isEditable && node.isFocused
                    val hText = sanitizeTextForHash(text, cls, focusedEditable)
                    val hDesc = sanitizeTextForHash(desc, cls, focusedEditable)
                    val stateBits = (if (node.isChecked) 1 else 0) or (if (node.isSelected) 2 else 0)
                    hashBuilder.append(cls).append('|').append(hText).append('|').append(hDesc)
                        .append('|').append(stateBits).append('|').append(nx).append(',').append(ny).append(';')
                }

                for (i in 0 until childCount) {
                    if (count >= 300) return
                    walk(scope.childOf(node, i), depth + 1)
                }
            }

            walk(activeRoot, 0)
            val hash = if (hashBuilder.isEmpty()) "empty" else sha256Short(hashBuilder.toString())
            PageSensitivity(hash, pkg, matchedRule, hasFocusedPassword)
        } finally {
            scope.recycleAll()
        }
    }

    fun hitTestNode(
        provider: WindowProvider,
        px: Float,
        py: Float,
        screenW: Int,
        screenH: Int,
        displayId: Int = 0
    ): HitTestInfo? {
        val scope = NodeScope()
        return try {
            val activeRoot = rootForDisplay(provider, displayId, scope) ?: return null
            val activePkg = activeRoot.packageName?.toString().orEmpty()
            val allNodes = collectVisibleFlatNodes(activeRoot, emptyList(), screenW, screenH, visibleOnly = true, scope = scope)
            if (allNodes.isEmpty()) return null
            val ix = px.toInt()
            val iy = py.toInt()
            val hits = allNodes.filter { it.rect.contains(ix, iy) }
            if (hits.isEmpty()) return null
            val best = hits.minWithOrNull(
                compareBy<FlatNode> { it.rect.width().toLong() * it.rect.height().toLong() }
                    .thenByDescending { it.path.size }
            ) ?: return null
            val (_, _, rowNodes) = findRowNodesFor(best, allNodes, screenW, screenH, scope)
            val rowText = buildRowText(rowNodes)
            HitTestInfo(
                found = true,
                bounds = Rect(best.rect),
                selfText = best.text,
                selfDesc = best.desc,
                rowText = rowText,
                className = best.cls,
                nativeId = best.viewId,
                clickable = best.clickable,
                editable = best.editable,
                isPassword = best.node.isPassword,
                inWebView = isWebViewNode(best.node, scope),
                packageName = activePkg,
                displayId = displayId
            )
        } finally {
            scope.recycleAll()
        }
    }

    /**
     * Strictly re-verifies a cached ref against the live accessibility tree.
     * Never silently falls back to stale cached bounds if the node disappeared or package switched.
     */
    fun inspectRef(
        provider: WindowProvider,
        refId: String,
        screenW: Int,
        screenH: Int
    ): HitTestInfo {
        val cached = refCache[refId] ?: return HitTestInfo(
            found = false,
            staleReason = "unknown_or_evicted_ref"
        )
        val scope = NodeScope()
        return try {
            val activeRoot = rootForDisplay(provider, cached.displayId, scope)
                ?: return HitTestInfo(
                    found = false,
                    staleReason = "active_window_unavailable",
                    displayId = cached.displayId
                )
            val activePkg = activeRoot.packageName?.toString().orEmpty()
            if (
                cached.packageName.isNotEmpty() &&
                cached.packageName != "unknown" &&
                activePkg.isNotEmpty() &&
                activePkg != "unknown" &&
                activePkg != "com.android.systemui" &&
                activePkg != cached.packageName
            ) {
                return HitTestInfo(
                    found = false,
                    staleReason = "package_changed",
                    packageName = activePkg,
                    displayId = cached.displayId
                )
            }
            val resolved = resolveCachedNodeWithPath(activeRoot, cached, scope, requireEditable = false)
                ?: return HitTestInfo(
                    found = false,
                    staleReason = "node_missing_in_live_tree",
                    packageName = activePkg,
                    displayId = cached.displayId
                )
            val node = resolved.first
            val rect = Rect()
            node.getBoundsInScreen(rect)
            if (isOutOfViewport(rect, screenW, screenH)) {
                return HitTestInfo(
                    found = false,
                    staleReason = "node_offscreen_or_collapsed",
                    packageName = activePkg,
                    displayId = cached.displayId
                )
            }
            val selfText = node.text?.toString()?.trim().orEmpty().ifEmpty { cached.text }
            val selfDesc = node.contentDescription?.toString()?.trim().orEmpty()
            val cls = node.className?.toString()?.substringAfterLast(".")?.trim().orEmpty().ifEmpty { cached.className }
            val vid = node.viewIdResourceName?.substringAfterLast("/")?.trim().orEmpty().ifEmpty { cached.nativeId }
            val clickable = node.isClickable || node.isLongClickable || node.isEditable || node.isCheckable
            val editable = node.isEditable
            val isPassword = node.isPassword
            val inWebView = isWebViewNode(node, scope)
            val allNodes = collectVisibleFlatNodes(activeRoot, emptyList(), screenW, screenH, visibleOnly = true, scope = scope)
            val hit = allNodes.filter { it.rect.contains(rect.centerX(), rect.centerY()) }
                .minWithOrNull(
                    compareBy<FlatNode> { it.rect.width().toLong() * it.rect.height().toLong() }
                        .thenByDescending { it.path.size }
                )
            val rowText = if (hit != null) {
                val (_, _, rowNodes) = findRowNodesFor(hit, allNodes, screenW, screenH, scope)
                buildRowText(rowNodes)
            } else {
                ""
            }
            HitTestInfo(
                found = true,
                bounds = rect,
                selfText = selfText,
                selfDesc = selfDesc,
                rowText = rowText,
                className = cls,
                nativeId = vid,
                clickable = clickable,
                editable = editable,
                isPassword = isPassword,
                inWebView = inWebView,
                packageName = activePkg,
                displayId = cached.displayId
            )
        } finally {
            scope.recycleAll()
        }
    }

    fun performActionClickRef(provider: WindowProvider, refId: String): Boolean {
        val cached = refCache[refId] ?: return false
        val scope = NodeScope()
        return try {
            val activeRoot = rootForDisplay(provider, cached.displayId, scope) ?: return false
            val node = resolveCachedNodeWithPath(activeRoot, cached, scope, requireEditable = false)?.first
                ?: return false
            if (isWebViewNode(node, scope)) return false
            if (!node.isClickable) return false
            node.performAction(AccessibilityNodeInfo.ACTION_CLICK)
        } finally {
            scope.recycleAll()
        }
    }

    fun isFocusedNodePassword(provider: WindowProvider, displayId: Int = 0): Boolean {
        val scope = NodeScope()
        return try {
            val root = rootForDisplay(provider, displayId, scope) ?: return false
            val focused = scope.track(runCatching { root.findFocus(AccessibilityNodeInfo.FOCUS_INPUT) }.getOrNull())
                ?: return false
            focused.isPassword
        } finally {
            scope.recycleAll()
        }
    }

    fun setTextOnFocusedOrRef(
        provider: WindowProvider,
        refId: String?,
        text: String,
        displayId: Int = 0
    ): Boolean {
        val scope = NodeScope()
        return try {
            val target = if (!refId.isNullOrBlank()) {
                val cached = refCache[refId]
                if (cached != null) {
                    val root = rootForDisplay(provider, cached.displayId, scope)
                    resolveCachedNodeWithPath(root, cached, scope, requireEditable = true)?.first
                        ?: resolveCachedNodeWithPath(root, cached, scope, requireEditable = false)?.first
                } else {
                    null
                }
            } else {
                val root = rootForDisplay(provider, displayId, scope)
                scope.track(runCatching { root?.findFocus(AccessibilityNodeInfo.FOCUS_INPUT) }.getOrNull())
            } ?: return false

            val args = Bundle().apply {
                putCharSequence(AccessibilityNodeInfo.ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE, text)
            }
            target.performAction(AccessibilityNodeInfo.ACTION_SET_TEXT, args)
        } finally {
            scope.recycleAll()
        }
    }

    private fun scoreNodeMatch(node: AccessibilityNodeInfo, cached: CachedRef, requireEditable: Boolean): Int {
        if (requireEditable && !node.isEditable) return -1000
        val r = Rect()
        node.getBoundsInScreen(r)
        val t = node.text?.toString()?.trim().orEmpty()
        val d = node.contentDescription?.toString()?.trim().orEmpty()
        val vid = node.viewIdResourceName?.substringAfterLast("/")?.trim().orEmpty()
        val cls = node.className?.toString()?.substringAfterLast(".")?.trim().orEmpty()

        var score = 0
        if (r == cached.bounds) {
            score += 45
        } else if (
            !isDegenerateBounds(r) && !isDegenerateBounds(cached.bounds) &&
            abs(r.centerX() - cached.bounds.centerX()) <= 28 &&
            abs(r.centerY() - cached.bounds.centerY()) <= 28 &&
            abs(r.width() - cached.bounds.width()) <= 48 &&
            abs(r.height() - cached.bounds.height()) <= 48
        ) {
            score += 22
        }

        if (cached.nativeId.isNotEmpty()) {
            score += if (vid == cached.nativeId) 40 else -20
        }
        if (cached.className.isNotEmpty() && cls == cached.className) {
            score += 18
        }
        if (cached.text.isNotEmpty()) {
            if (t == cached.text || d == cached.text) {
                score += 30
            } else if (t.contains(cached.text, ignoreCase = true) || d.contains(cached.text, ignoreCase = true)) {
                score += 12
            } else {
                score -= 22
            }
        }
        if (cached.childCount > 0) {
            score += when {
                node.childCount == 0 -> -90
                node.childCount == cached.childCount -> 22
                else -> 10
            }
        } else if (node.childCount == 0) {
            score += 8
        }
        if (requireEditable && node.isEditable) {
            score += 25
        }
        return score
    }

    private fun resolveCachedNodeWithPath(
        root: AccessibilityNodeInfo?,
        cached: CachedRef,
        scope: NodeScope,
        requireEditable: Boolean = false
    ): Pair<AccessibilityNodeInfo, List<Int>>? {
        if (root == null) return null

        // 1. Fast path: follow exact recorded child-index path if structure is intact.
        if (cached.path.isNotEmpty()) {
            var cur: AccessibilityNodeInfo? = root
            for (idx in cached.path) {
                if (cur == null || idx < 0 || idx >= cur.childCount) {
                    cur = null
                    break
                }
                cur = scope.childOf(cur, idx)
            }
            if (cur != null) {
                val fastScore = scoreNodeMatch(cur, cached, requireEditable)
                if (fastScore >= 45 && (cached.childCount == 0 || cur.childCount > 0)) {
                    return Pair(cur, cached.path)
                }
            }
        }

        // 2. Scored DFS fallback (strongly penalizes 0-child overlays sharing identical bounds).
        var bestNode: AccessibilityNodeInfo? = null
        var bestPath: List<Int> = emptyList()
        var bestScore = 32

        fun dfs(node: AccessibilityNodeInfo?, depth: Int, path: List<Int>) {
            if (node == null || depth > 64) return
            val s = scoreNodeMatch(node, cached, requireEditable)
            if (s > bestScore || (s == bestScore && cached.childCount > 0 && node.childCount > (bestNode?.childCount ?: -1))) {
                bestScore = s
                bestNode = node
                bestPath = path
            }
            val cc = node.childCount
            for (i in 0 until cc) {
                dfs(scope.childOf(node, i), depth + 1, path + i)
            }
        }

        dfs(root, 0, emptyList())
        return bestNode?.let { Pair(it, bestPath) }
    }

    private fun sha256Short(text: String): String {
        val digest = MessageDigest.getInstance("SHA-256").digest(text.toByteArray())
        return digest.take(8).joinToString("") { "%02x".format(it) }
    }
}
