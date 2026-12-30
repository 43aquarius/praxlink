package com.forgedock.node

import com.forgedock.node.exec.HeldDragPlanner
import com.forgedock.node.exec.SecretRedactor
import com.forgedock.node.exec.SettleConfirmPolicy
import com.forgedock.node.exec.SnapshotGenerationGuard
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

fun main() {
    testHeldDragPlanner()
    testSnapshotGenerationGuard()
    testSettleConfirmPolicy()
    testSecretRedactor()
    println("ALL PURE KOTLIN UNIT TESTS PASSED (4/4 suites)")
}
