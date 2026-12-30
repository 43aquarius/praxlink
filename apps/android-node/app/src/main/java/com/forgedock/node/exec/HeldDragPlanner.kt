package com.forgedock.node.exec

import kotlin.math.PI
import kotlin.math.cos
import kotlin.math.hypot
import kotlin.math.max

/**
 * Pure-Kotlin trajectory planner for zero-inertia ("held drag") scrolling.
 *
 * Eliminates Android VelocityTracker fling momentum by:
 * 1) Breaking system touchSlop (~12dp) immediately along the drag vector,
 * 2) Smoothly interpolating to the exact destination with deceleration,
 * 3) Holding at the exact destination for [holdEndMs] (150..500ms, default 220ms)
 *    with stationary MOVE heartbeats every ~80ms so VelocityTracker decays to zero
 *    before lifting the finger.
 */
object HeldDragPlanner {
    const val DEFAULT_HOLD_END_MS = 220
    const val MIN_HOLD_END_MS = 150
    const val MAX_HOLD_END_MS = 500
    const val SLOP_DP = 12f
    const val HOLD_HEARTBEAT_INTERVAL_MS = 80L

    enum class StepKind {
        DOWN,
        SLOP_BREAK,
        MOVE,
        HOLD_HEARTBEAT,
        UP
    }

    data class MotionStep(
        val kind: StepKind,
        val x: Float,
        val y: Float,
        val delayAfterMs: Long
    )

    fun clampHoldEndMs(raw: Int): Int = raw.coerceIn(MIN_HOLD_END_MS, MAX_HOLD_END_MS)

    fun computeSlopPx(dpi: Int, distancePx: Float): Float {
        if (distancePx <= 1f) return 0f
        val effDpi = dpi.coerceIn(120, 640).toFloat()
        val rawSlop = SLOP_DP * (effDpi / 160f)
        return rawSlop.coerceAtMost(distancePx * 0.25f)
    }

    fun plan(
        x1: Float,
        y1: Float,
        x2: Float,
        y2: Float,
        durationMs: Int,
        holdEndMs: Int = DEFAULT_HOLD_END_MS,
        dpi: Int = 420
    ): List<MotionStep> {
        val dur = durationMs.coerceIn(80, 4500)
        val holdEnd = clampHoldEndMs(holdEndMs)
        val dx = x2 - x1
        val dy = y2 - y1
        val dist = hypot(dx.toDouble(), dy.toDouble()).toFloat()
        val slopPx = computeSlopPx(dpi, dist)

        val steps = ArrayList<MotionStep>(64)
        steps.add(MotionStep(StepKind.DOWN, x1, y1, 12L))

        val startMoveX: Float
        val startMoveY: Float
        if (dist > 1f && slopPx >= 1f) {
            val ux = dx / dist
            val uy = dy / dist
            startMoveX = x1 + ux * slopPx
            startMoveY = y1 + uy * slopPx
            steps.add(MotionStep(StepKind.SLOP_BREAK, startMoveX, startMoveY, 16L))
        } else {
            startMoveX = x1
            startMoveY = y1
        }

        val remDx = x2 - startMoveX
        val remDy = y2 - startMoveY
        val moveCount = max(8, dur / 14)
        val moveStepDelay = (dur.toLong() / moveCount).coerceAtLeast(8L)
        for (i in 1..moveCount) {
            val t = i.toFloat() / moveCount.toFloat()
            // Cosine ease-in-out arrives smoothly at exact (x2, y2) with near-zero terminal slope
            val eased = ((1.0 - cos(t * PI)) * 0.5).toFloat()
            val cx = if (i == moveCount) x2 else startMoveX + remDx * eased
            val cy = if (i == moveCount) y2 else startMoveY + remDy * eased
            steps.add(MotionStep(StepKind.MOVE, cx, cy, moveStepDelay))
        }

        // Terminal stationary hold with periodic MOVE heartbeats to zero out VelocityTracker
        var remainingHold = holdEnd.toLong()
        while (remainingHold > 0L) {
            val slice = minOf(HOLD_HEARTBEAT_INTERVAL_MS, remainingHold)
            steps.add(MotionStep(StepKind.HOLD_HEARTBEAT, x2, y2, slice))
            remainingHold -= slice
        }

        steps.add(MotionStep(StepKind.UP, x2, y2, 0L))
        return steps
    }
}
