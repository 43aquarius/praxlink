package com.forgedock.node

import com.forgedock.node.exec.HeldDragPlanner
import com.forgedock.node.exec.NotificationRingBuffer
import com.forgedock.node.exec.SecretRedactor
import com.forgedock.node.exec.SettleConfirmPolicy
import com.forgedock.node.exec.SnapshotGenerationGuard
import com.forgedock.node.exec.VirtualDisplayTask
import com.forgedock.node.exec.VirtualDisplayTaskParser
import com.forgedock.node.local.MjpegStreamSpec
import kotlin.math.abs

private fun checkTrue(cond: Boolean, msg: String) {
    if (!cond) throw AssertionError("ASSERTION FAILED: $msg")
}

private fun checkEq(expected: Any?, actual: Any?, msg: String) {
    if (expected != actual) {
        throw AssertionError("ASSERTION FAILED: $msg (expected=$expected, actual=$actual)")
    }
}

private fun testHeldDragPlanner() {
    // 1. Slop break calculation scales with DPI and caps at 25% of distance
    val slop420 = HeldDragPlanner.computeSlopPx(420, 600f)
    checkTrue(abs(slop420 - 31.5f) < 0.5f, "12dp @ 420dpi should be ~31.5px, got $slop420")
    val slopCapped = HeldDragPlanner.computeSlopPx(420, 40f)
    checkTrue(abs(slopCapped - 10f) < 0.1f, "slop should cap at 25% of 40px = 10px, got $slopCapped")

    // 2. Plan structure: DOWN -> SLOP_BREAK -> MOVEs -> HOLD_HEARTBEATs -> UP
    val steps = HeldDragPlanner.plan(500f, 1600f, 500f, 600f, durationMs = 360, holdEndMs = 220, dpi = 420)
    checkEq(HeldDragPlanner.StepKind.DOWN, steps.first().kind, "first step must be DOWN")
    checkEq(HeldDragPlanner.StepKind.SLOP_BREAK, steps[1].kind, "second step must be SLOP_BREAK")
    checkEq(HeldDragPlanner.StepKind.UP, steps.last().kind, "last step must be UP")
    checkTrue(steps[1].y < 1600f && steps[1].y > 1550f, "slop break moves along drag direction")

    // 3. Terminal hold heartbeats stay stationary at exact destination and sum to holdEndMs
    val holdSteps = steps.filter { it.kind == HeldDragPlanner.StepKind.HOLD_HEARTBEAT }
    checkTrue(holdSteps.size >= 3, "220ms hold at <=80ms cadence needs >=3 heartbeats, got ${holdSteps.size}")
    val totalHold = holdSteps.sumOf { it.delayAfterMs }
    checkEq(220L, totalHold, "total terminal hold delay must equal 220ms")
    for (h in holdSteps) {
        checkEq(500f, h.x, "hold heartbeat x must remain at exact destination")
        checkEq(600f, h.y, "hold heartbeat y must remain at exact destination")
        checkTrue(h.delayAfterMs <= HeldDragPlanner.HOLD_HEARTBEAT_INTERVAL_MS, "heartbeat interval <= 80ms")
    }

    // 4. Hold clamping bounds (150..500ms)
    checkEq(150, HeldDragPlanner.clampHoldEndMs(20), "clamp min 150ms")
    checkEq(500, HeldDragPlanner.clampHoldEndMs(999), "clamp max 500ms")
}

private fun testSnapshotGenerationGuard() {
    val guard = SnapshotGenerationGuard(maxRefs = 5)
    val s1 = guard.nextSeq()
    val s2 = guard.nextSeq()
    checkTrue(s2 == s1 + 1L, "seq must be strictly monotonic")

    guard.recordGeneration(
        displayId = 0,
        seq = s1,
        packageName = "com.example.shop",
        frameHash = "hashA",
        windowSignature = "10:1:com.example.shop:0,0,1080,2400:1",
        engine = "shizuku_uiautomation",
        refIds = listOf("@s1:e1", "@s1:e2")
    )

    // 1. Valid ref passes when live state matches
    val ok = guard.validateBeforeAction(
        refId = "@s1:e1",
        expectedSeq = s1,
        livePackageName = "com.example.shop",
        liveWindowSignature = "10:1:com.example.shop:0,0,1080,2400:1",
        liveNodeFound = true
    )
    checkTrue(ok is SnapshotGenerationGuard.ValidationResult.Valid, "matching live ref should be valid")

    // 2. Wrong expected seq rejected
    val badSeq = guard.validateBeforeAction(
        refId = "@s1:e1",
        expectedSeq = s1 + 99,
        livePackageName = "com.example.shop",
        liveWindowSignature = "10:1:com.example.shop:0,0,1080,2400:1",
        liveNodeFound = true
    )
    checkTrue(badSeq is SnapshotGenerationGuard.ValidationResult.Stale && badSeq.reason == "seq_mismatch", "seq mismatch must fail")

    // 3. Unchanged generation (same pkg/hash/window) does NOT invalidate earlier ref
    guard.recordGeneration(
        displayId = 0,
        seq = s2,
        packageName = "com.example.shop",
        frameHash = "hashA",
        windowSignature = "10:1:com.example.shop:0,0,1080,2400:1",
        engine = "shizuku_uiautomation",
        refIds = emptyList()
    )
    val stillValid = guard.validateBeforeAction(
        refId = "@s1:e1",
        expectedSeq = s1,
        livePackageName = "com.example.shop",
        liveWindowSignature = "10:1:com.example.shop:0,0,1080,2400:1",
        liveNodeFound = true
    )
    checkTrue(stillValid is SnapshotGenerationGuard.ValidationResult.Valid, "identical frame generation must not falsely invalidate ref")

    // 4. Foreground package change rejected
    val pkgChanged = guard.validateBeforeAction(
        refId = "@s1:e1",
        expectedSeq = s1,
        livePackageName = "com.tencent.mm",
        liveWindowSignature = "10:1:com.example.shop:0,0,1080,2400:1",
        liveNodeFound = true
    )
    checkTrue(pkgChanged is SnapshotGenerationGuard.ValidationResult.Stale && pkgChanged.reason == "foreground_package_changed", "package switch must fail")

    // 5. Overlay occlusion (new top window id) rejected
    val occluded = guard.validateBeforeAction(
        refId = "@s1:e1",
        expectedSeq = s1,
        livePackageName = "com.example.shop",
        liveWindowSignature = "99:1:com.example.shop:100,800,980,1500:1;10:1:com.example.shop:0,0,1080,2400:0",
        liveNodeFound = true
    )
    checkTrue(occluded is SnapshotGenerationGuard.ValidationResult.Stale && occluded.reason == "window_occluded_by_overlay", "overlay must fail")

    // 6. Missing live node rejected (never silently click stale bounds)
    val missingNode = guard.validateBeforeAction(
        refId = "@s1:e1",
        expectedSeq = s1,
        livePackageName = "com.example.shop",
        liveWindowSignature = "10:1:com.example.shop:0,0,1080,2400:1",
        liveNodeFound = false,
        liveNodeStaleReason = "node_missing_in_live_tree"
    )
    checkTrue(missingNode is SnapshotGenerationGuard.ValidationResult.Stale && missingNode.reason == "node_missing_in_live_tree", "missing live node must fail")

    // 7. Superseded by newer snapshot with changed frame_hash rejected
    val s3 = guard.nextSeq()
    guard.recordGeneration(
        displayId = 0,
        seq = s3,
        packageName = "com.example.shop",
        frameHash = "hashB",
        windowSignature = "10:1:com.example.shop:0,0,1080,2400:1",
        engine = "shizuku_uiautomation",
        refIds = listOf("@s3:e1")
    )
    val superseded = guard.validateBeforeAction(
        refId = "@s1:e1",
        expectedSeq = s1,
        livePackageName = "com.example.shop",
        liveWindowSignature = "10:1:com.example.shop:0,0,1080,2400:1",
        liveNodeFound = true
    )
    checkTrue(superseded is SnapshotGenerationGuard.ValidationResult.Stale && superseded.reason == "superseded_by_newer_snapshot", "newer changed snapshot must supersede old ref")
}

private fun testSettleConfirmPolicy() {
    val w = 1080
    val h = 2400
    val statusBar = SettleConfirmPolicy.WindowSnapshot(1, SettleConfirmPolicy.TYPE_SYSTEM, "com.android.systemui", 0, 0, 1080, 96, 100, false)
    val navBar = SettleConfirmPolicy.WindowSnapshot(2, SettleConfirmPolicy.TYPE_SYSTEM, "com.android.systemui", 0, 2320, 1080, 2400, 100, false)
    val ime = SettleConfirmPolicy.WindowSnapshot(3, SettleConfirmPolicy.TYPE_INPUT_METHOD, "com.sohu.inputmethod", 0, 1400, 1080, 2400, 50, false)
    val mainWin = SettleConfirmPolicy.WindowSnapshot(10, SettleConfirmPolicy.TYPE_APPLICATION, "com.taobao.idlefish", 0, 0, 1080, 2400, 10, true)
    val dialog = SettleConfirmPolicy.WindowSnapshot(11, SettleConfirmPolicy.TYPE_APPLICATION, "com.taobao.idlefish", 120, 900, 960, 1500, 20, true)

    // 1. System bars & IME ignored
    val before = listOf(statusBar, mainWin)
    val afterOnlyBarsAndIme = listOf(statusBar, navBar, ime, mainWin)
    val noPopup = SettleConfirmPolicy.detectNewPopup(before, afterOnlyBarsAndIme, w, h)
    checkEq(false, noPopup.detected, "status bar / nav bar / IME must not trigger popup detection")

    // 2. New centered dialog detected as small popup
    val afterDialog = listOf(statusBar, mainWin, dialog)
    val popup = SettleConfirmPolicy.detectNewPopup(before, afterDialog, w, h)
    checkEq(true, popup.detected, "new centered dialog must be detected as popup")
    checkEq(11, popup.window?.id, "detected popup window id should be 11")
    checkTrue(popup.areaRatio > 0.15 && popup.areaRatio < 0.25, "dialog area ratio should be ~0.19, got ${popup.areaRatio}")

    // 3. Existing dialog already present before action is NOT treated as new popup
    val unchangedPopup = SettleConfirmPolicy.detectNewPopup(afterDialog, afterDialog, w, h)
    checkEq(false, unchangedPopup.detected, "already-visible dialog must not re-trigger new popup")

    // 4. Window signature ignores status bar and orders highest layer first
    val sig = SettleConfirmPolicy.computeWindowSignature(afterDialog, w, h)
    checkTrue(sig.startsWith("11:1:com.taobao.idlefish:"), "top layer dialog should lead window signature: $sig")
    checkTrue(!sig.contains("com.android.systemui"), "window signature must exclude SystemUI bars: $sig")
}

private fun testSecretRedactor() {
    SecretRedactor.clear()
    SecretRedactor.register("ab") // too short (<3), must be ignored
    checkEq(0, SecretRedactor.count(), "secrets shorter than 3 chars must be ignored")

    SecretRedactor.register("123456")
    SecretRedactor.register("MySecretPass")
    SecretRedactor.register("MySecretPass!2026")
    SecretRedactor.register("quote\"pass")

    val sample = "PIN=123456, long=MySecretPass!2026, short=MySecretPass, json=quote\\\"pass"
    val scrubbed = SecretRedactor.redact(sample)
    checkTrue(!scrubbed.contains("123456"), "PIN must be redacted: $scrubbed")
    checkTrue(!scrubbed.contains("MySecretPass"), "Password must be redacted: $scrubbed")
    checkTrue(!scrubbed.contains("2026"), "Longest match must prevent suffix leakage: $scrubbed")
    checkTrue(!scrubbed.contains("quote\\\"pass"), "JSON-escaped secret must be redacted: $scrubbed")
    checkEq(
        "PIN=[REDACTED], long=[REDACTED], short=[REDACTED], json=[REDACTED]",
        scrubbed,
        "redacted output exact match"
    )
    SecretRedactor.clear()
}

private fun testNotificationRingBuffer() {
    SecretRedactor.clear()
    SecretRedactor.register("SuperPin9988")
    val ring = NotificationRingBuffer(capacity = 100)

    // 1. Bounded eviction at 100 entries
    for (i in 1..125) {
        ring.push(
            id = i,
            key = "0|com.example.chat|$i",
            packageName = "com.example.chat",
            title = "Message #$i",
            text = "Body #$i",
            postTimeMs = 1_700_000_000_000L + i * 1000L,
        )
    }
    checkEq(100, ring.size(), "ring buffer must cap at 100 entries")
    val latest = ring.query(limit = 5)
    checkEq(5, latest.size, "limit=5 returns 5 newest")
    checkEq("Message #125", latest.first().title, "newest notification must come first")
    val all = ring.query(limit = 100)
    checkEq("Message #26", all.last().title, "oldest surviving entry must be #26 after 125 pushes")

    // 2. Truncation, SecretRedactor scrubbing, and sensitive detection + privacy_mode masking
    val longTitle = "T".repeat(200)
    val longBody = "验证码 482910 SuperPin9988 " + "B".repeat(300)
    val sensitiveEntry = ring.push(
        id = 900,
        key = "0|com.android.mms|900",
        packageName = "com.android.mms",
        title = longTitle,
        text = longBody,
        postTimeMs = 1_700_000_200_000L,
    )
    checkEq(NotificationRingBuffer.MAX_TITLE_LEN, sensitiveEntry.title.length, "title truncated to 128 chars")
    checkTrue(sensitiveEntry.text.length <= NotificationRingBuffer.MAX_TEXT_LEN, "text truncated to <=256 chars")
    checkTrue(!sensitiveEntry.text.contains("SuperPin9988"), "registered secret must be redacted")
    checkTrue(sensitiveEntry.text.contains(SecretRedactor.PLACEHOLDER), "placeholder must replace secret")
    checkTrue(sensitiveEntry.sensitive, "OTP notification must be flagged sensitive")

    // 3. Banking/payment package flagged sensitive even without OTP keywords
    val bankEntry = ring.push(
        id = 901,
        key = "0|com.eg.android.AlipayGphone|901",
        packageName = "com.eg.android.AlipayGphone",
        title = "Account notice",
        text = "Hello world",
        postTimeMs = 1_700_000_210_000L,
    )
    checkTrue(bankEntry.sensitive, "Alipay package must be flagged sensitive")

    // 4. Privacy mode masks sensitive body and prevents text filter oracle leaks
    val masked = ring.query(packageName = "com.android.mms", privacyMode = true)
    checkEq(1, masked.size, "package filter matches mms")
    checkEq(NotificationRingBuffer.SENSITIVE_MASK, masked.first().text, "privacy_mode must hide sensitive text")
    val leakAttempt = ring.query(textQuery = "482910", privacyMode = true)
    checkEq(0, leakAttempt.size, "privacy_mode must not match hidden sensitive text")

    // 5. since_ms filter, duplicate key replacement, and markRemoved + activeOnly
    val recent = ring.query(sinceMs = 1_700_000_205_000L)
    checkEq(1, recent.size, "since_ms filters older entries")
    checkEq("com.eg.android.AlipayGphone", recent.first().packageName, "since_ms returns newest matching")

    ring.push(
        id = 901,
        key = "0|com.eg.android.AlipayGphone|901",
        packageName = "com.eg.android.AlipayGphone",
        title = "Updated notice",
        text = "Updated body",
        postTimeMs = 1_700_000_220_000L,
    )
    checkEq(1, ring.query(packageName = "AlipayGphone").size, "same key updates in-place without duplicates")
    checkTrue(ring.markRemoved("0|com.eg.android.AlipayGphone|901"), "markRemoved marks active entry inactive")
    checkEq(0, ring.query(packageName = "AlipayGphone", activeOnly = true).size, "activeOnly excludes removed entry")
    checkEq(1, ring.query(packageName = "AlipayGphone", activeOnly = false).size, "default query keeps recent history")

    SecretRedactor.clear()
}

private fun testMjpegStreamSpec() {
    // 1. Default values
    val defaults = MjpegStreamSpec.parseQuery("")
    checkEq(2, defaults.fps, "default fps=2")
    checkEq(640, defaults.maxEdge, "default max_edge=640")
    checkEq(60, defaults.quality, "default quality=60")
    checkEq(0, defaults.displayId, "default display_id=0")
    checkEq(600, defaults.maxDurationSec, "default max_duration_sec=600")
    checkEq(500L, defaults.frameIntervalMs, "2 fps -> 500ms interval")

    // 2. Upper/lower clamping
    val tooHigh = MjpegStreamSpec.parseQuery("fps=60&max_edge=4096&quality=100&max_duration_sec=9999&virtual_display=true")
    checkEq(5, tooHigh.fps, "fps clamped to max 5")
    checkEq(1080, tooHigh.maxEdge, "max_edge clamped to max 1080")
    checkEq(80, tooHigh.quality, "quality clamped to max 80")
    checkEq(600, tooHigh.maxDurationSec, "duration clamped to max 600s")
    checkEq(1, tooHigh.displayId, "virtual_display=true maps to display_id=1")
    checkEq(200L, tooHigh.frameIntervalMs, "5 fps -> 200ms interval")

    val tooLow = MjpegStreamSpec.parseQuery("fps=0&max_edge=100&quality=10&max_duration_sec=1&display_id=-5")
    checkEq(1, tooLow.fps, "fps clamped to min 1")
    checkEq(240, tooLow.maxEdge, "max_edge clamped to min 240")
    checkEq(35, tooLow.quality, "quality clamped to min 35")
    checkEq(5, tooLow.maxDurationSec, "duration clamped to min 5s")
    checkEq(0, tooLow.displayId, "display_id clamped to >=0")

    // 3. HTTP MJPEG headers and thermal threshold
    val respHeader = String(MjpegStreamSpec.buildResponseHeader(), Charsets.US_ASCII)
    checkTrue(respHeader.startsWith("HTTP/1.1 200 OK\r\n"), "MJPEG response starts with 200 OK")
    checkTrue(respHeader.contains("multipart/x-mixed-replace; boundary=frame"), "MJPEG content type header")
    val frameHeader = String(MjpegStreamSpec.buildFrameHeader(12345), Charsets.US_ASCII)
    checkTrue(frameHeader.contains("--frame\r\n"), "frame boundary prefix")
    checkTrue(frameHeader.contains("Content-Type: image/jpeg\r\n"), "frame content type")
    checkTrue(frameHeader.contains("Content-Length: 12345\r\n\r\n"), "frame content length")

    checkTrue(!MjpegStreamSpec.isThermalThrottled(0), "NONE is not throttled")
    checkTrue(!MjpegStreamSpec.isThermalThrottled(2), "MODERATE is not throttled")
    checkTrue(MjpegStreamSpec.isThermalThrottled(3), "SEVERE must throttle stream")
    checkTrue(MjpegStreamSpec.isThermalThrottled(4), "CRITICAL must throttle stream")
}

private fun testVirtualDisplayTaskParser() {
    val sampleStackOutput = """
        EXIT_CODE:0
        RootTask id=5164 bounds=[0,0][1080,2400] displayId=0 userId=0
         configuration={1.0 460mcc2mnc [zh_CN] winConfig={ mBounds=Rect(0, 0 - 1080, 2400) }}
          taskId=5164: com.netease.cloudmusic/com.netease.cloudmusic.activity.IconChangeAliasId274 bounds=[0,0][1080,2400] userId=0 visible=true topActivity=ComponentInfo{com.netease.cloudmusic/com.netease.cloudmusic.activity.PlayerActivity}

        RootTask id=5109 bounds=[0,0][1080,2400] displayId=0 userId=0
         configuration={1.0 460mcc2mnc [zh_CN]}
          taskId=5109: com.forgedock.node/com.forgedock.node.MainActivity bounds=[0,0][1080,2400] userId=0 visible=false topActivity=ComponentInfo{com.forgedock.node/com.forgedock.node.MainActivity}

        RootTask id=5201 bounds=[0,0][720,1600] displayId=2 userId=0
         configuration={1.0 460mcc2mnc [zh_CN] winConfig={ mBounds=Rect(0, 0 - 720, 1600) }}
          taskId=5201: com.android.settings/com.android.settings.MiuiSettings bounds=[0,0][720,1600] userId=0 visible=true topActivity=ComponentInfo{com.android.settings/com.android.settings.SubSettings}

        Stack id=5202 bounds=[0,0][720,1600] displayId=2 userId=0
          taskId=5202: com.taobao.idlefish/com.taobao.idlefish.MainActivity bounds=[0,0][720,1600] userId=0 visible=false topActivity=ComponentInfo{com.android.chrome/org.chromium.chrome.browser.ChromeTabbedActivity}

        RootTask id=5203 bounds=[0,0][720,1600] displayId=2 userId=0
          taskId=5204: unknown bounds=[0,0][720,1600] userId=0 visible=false

        RootTask id=5300 bounds=[0,0][720,1600] displayId=3 userId=0
          taskId=5300: com.xiaomi.vipaccount/com.xiaomi.vipaccount.ui.home.page.HomeFrameActivity bounds=[0,0][720,1600] userId=0 visible=true
    """.trimIndent()

    // 1. Fail-closed: Display 0 (physical) and negative IDs must never return removable tasks
    checkEq(0, VirtualDisplayTaskParser.parseTasksOnDisplay(sampleStackOutput, 0).size, "displayId=0 must fail closed")
    checkEq(0, VirtualDisplayTaskParser.parseTasksOnDisplay(sampleStackOutput, -1).size, "negative displayId must fail closed")

    // 2. Exact display isolation (displayId=2 only, supports both RootTask and legacy Stack headers)
    val vd2Tasks = VirtualDisplayTaskParser.parseTasksOnDisplay(sampleStackOutput, 2)
    checkEq(3, vd2Tasks.size, "must parse all 3 root tasks on displayId=2")
    checkEq(listOf(5201, 5202, 5203), vd2Tasks.map { it.rootTaskId }, "rootTaskIds in order")
    checkEq(listOf("com.android.settings"), vd2Tasks[0].packages, "settings package extracted")
    checkEq(setOf("com.android.settings"), vd2Tasks[0].visiblePackages, "settings visible tracked")
    checkEq(
        listOf("com.android.chrome", "com.taobao.idlefish"),
        vd2Tasks[1].packages,
        "both topActivity and task component packages extracted"
    )
    checkTrue(vd2Tasks[1].visiblePackages.isEmpty(), "visible=false task not marked visible")
    checkTrue(vd2Tasks[2].packages.isEmpty(), "unknown package ignored safely")

    // 3. Build single deduplicated shell remove command (filtering <= 0)
    val cmd = VirtualDisplayTaskParser.buildRemoveCommand(listOf(5201, 0, -3, 5202, 5201, 5203))
    checkEq(
        "am stack remove 5201 </dev/null >/dev/null 2>&1; am stack remove 5202 </dev/null >/dev/null 2>&1; am stack remove 5203 </dev/null >/dev/null 2>&1",
        cmd,
        "remove command must deduplicate and filter invalid task IDs"
    )
    checkEq(null, VirtualDisplayTaskParser.buildRemoveCommand(listOf(0, -1)), "no valid IDs returns null command")

    // 4. Primary display visible packages & fallback force-stop guard
    val primaryVisible = VirtualDisplayTaskParser.parseVisiblePackagesOnDisplay(sampleStackOutput, 0)
    checkEq(setOf("com.netease.cloudmusic"), primaryVisible, "only visible=true Display 0 app is foreground")

    val leftovers = listOf(
        VirtualDisplayTask(5201, 2, listOf("com.android.settings", "com.forgedock.node", "com.netease.cloudmusic", "bad;rm -rf /")),
        VirtualDisplayTask(5164, 0, listOf("com.should.not.touch")),
    )
    val stopPkgs = VirtualDisplayTaskParser.selectFallbackStopPackages(
        remainingTasks = leftovers,
        excludedPackages = primaryVisible + "com.forgedock.node",
    )
    checkEq(
        listOf("com.android.settings"),
        stopPkgs,
        "fallback force-stop must exclude self, Display 0 visible apps, Display 0 tasks, and unsafe names"
    )

    // 5. Display 0 foreground launch conflict guard (blocks stealing active physical-screen app)
    val activeConflict = VirtualDisplayTaskParser.detectDisplay0LaunchConflict(
        stackListOutput = sampleStackOutput,
        targetPackage = "com.netease.cloudmusic",
        primaryDisplayActive = true,
    )
    checkTrue(activeConflict != null, "visible=true Display 0 package must trigger launch conflict")
    checkEq("com.netease.cloudmusic", activeConflict!!.targetPackage, "conflict targetPackage matches")
    checkEq(setOf("com.netease.cloudmusic"), activeConflict.primaryVisiblePackages, "conflict captures primary visible set")
    val conflictMsg = VirtualDisplayTaskParser.formatDisplay0ConflictMessage(activeConflict)
    checkTrue(
        conflictMsg.startsWith(VirtualDisplayTaskParser.DISPLAY0_CONFLICT_PREFIX),
        "conflict message uses stable VIRTUAL_DISPLAY_CONFLICT prefix"
    )
    checkTrue(
        conflictMsg.contains("com.netease.cloudmusic"),
        "conflict message names the conflicting package"
    )

    // 6. Display 0 background (visible=false) and virtual-display-only apps are allowed
    checkEq(
        null,
        VirtualDisplayTaskParser.detectDisplay0LaunchConflict(
            stackListOutput = sampleStackOutput,
            targetPackage = "com.forgedock.node",
            primaryDisplayActive = true,
        ),
        "visible=false Display 0 package must not trigger launch conflict"
    )
    checkEq(
        null,
        VirtualDisplayTaskParser.detectDisplay0LaunchConflict(
            stackListOutput = sampleStackOutput,
            targetPackage = "com.android.settings",
            primaryDisplayActive = true,
        ),
        "package visible only on virtual displayId=2 must be allowed for re-focus"
    )

    // 7. Split-screen / floating window multiple visible tasks + cross-package topActivity on Display 0
    val multiWindowStackOutput = """
        EXIT_CODE:0
        RootTask id=6101 bounds=[0,0][1080,1200] displayId=0 userId=0
          taskId=6101: com.tencent.mm/com.tencent.mm.ui.LauncherUI bounds=[0,0][1080,1200] userId=0 visible=true topActivity=ComponentInfo{com.eg.android.AlipayGphone/com.alipay.mobile.quinox.LauncherActivity}

        RootTask id=6102 bounds=[100,1200][980,2200] displayId=0 userId=0
          taskId=6102: com.taobao.idlefish/com.taobao.idlefish.MainActivity bounds=[100,1200][980,2200] userId=0 visible=true topActivity=ComponentInfo{com.taobao.idlefish/com.taobao.idlefish.MainActivity}
    """.trimIndent()
    checkTrue(
        VirtualDisplayTaskParser.detectDisplay0LaunchConflict(multiWindowStackOutput, "com.tencent.mm", true) != null,
        "split-screen task component package on Display 0 must block"
    )
    checkTrue(
        VirtualDisplayTaskParser.detectDisplay0LaunchConflict(multiWindowStackOutput, "com.eg.android.AlipayGphone", true) != null,
        "cross-package topActivity visible on Display 0 must block"
    )
    checkTrue(
        VirtualDisplayTaskParser.detectDisplay0LaunchConflict(multiWindowStackOutput, "com.taobao.idlefish", true) != null,
        "floating-window visible package on Display 0 must block"
    )

    // 8. Inactive/locked primary display skips conflict guard for unattended automation
    checkEq(
        null,
        VirtualDisplayTaskParser.detectDisplay0LaunchConflict(
            stackListOutput = sampleStackOutput,
            targetPackage = "com.netease.cloudmusic",
            primaryDisplayActive = false,
        ),
        "screen-off or locked Display 0 must not block virtual-display launch"
    )

    // 9. Legacy Stack id=0 on Display 0 + unsafe/blank package handling
    val legacyStackZeroOutput = """
        EXIT_CODE:0
        Stack id=0 bounds=[0,0][1080,2400] displayId=0 userId=0
          taskId=10: com.miui.home/com.miui.home.launcher.Launcher bounds=[0,0][1080,2400] userId=0 visible=true topActivity=ComponentInfo{com.miui.home/com.miui.home.launcher.Launcher}

        Stack id=0 bounds=[0,0][720,1600] displayId=2 userId=0
          taskId=11: com.example.zero/com.example.zero.MainActivity bounds=[0,0][720,1600] userId=0 visible=true
    """.trimIndent()
    checkEq(
        setOf("com.miui.home"),
        VirtualDisplayTaskParser.parseVisiblePackagesOnDisplay(legacyStackZeroOutput, 0),
        "legacy Stack id=0 on Display 0 must still be parsed for visible packages"
    )
    checkTrue(
        VirtualDisplayTaskParser.detectDisplay0LaunchConflict(legacyStackZeroOutput, "com.miui.home", true) != null,
        "legacy Stack id=0 visible package on Display 0 must trigger conflict"
    )
    checkEq(
        0,
        VirtualDisplayTaskParser.parseTasksOnDisplay(legacyStackZeroOutput, 2).size,
        "parseTasksOnDisplay must still ignore non-positive rootTaskId (Stack id=0)"
    )
    checkEq(
        null,
        VirtualDisplayTaskParser.detectDisplay0LaunchConflict(sampleStackOutput, "", true),
        "blank package name returns null conflict"
    )
    checkEq(
        null,
        VirtualDisplayTaskParser.detectDisplay0LaunchConflict(sampleStackOutput, "bad;rm -rf /", true),
        "unsafe package name returns null conflict"
    )
}

fun main() {
    testHeldDragPlanner()
    testSnapshotGenerationGuard()
    testSettleConfirmPolicy()
    testSecretRedactor()
    testNotificationRingBuffer()
    testMjpegStreamSpec()
    testVirtualDisplayTaskParser()
    println("ALL PURE KOTLIN UNIT TESTS PASSED (7/7 suites)")
}
