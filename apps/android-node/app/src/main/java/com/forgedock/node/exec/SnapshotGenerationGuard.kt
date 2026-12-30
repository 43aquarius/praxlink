package com.forgedock.node.exec

import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.atomic.AtomicLong

/**
 * Monotonic snapshot-generation (`seq`) tracker & anti-stale-click validator.
 *
 * Ensures element refs (`@s...:eN`, `@f...:eN`) cannot silently click stale coordinates
 * after the screen changed, foreground app switched, an overlay/dialog appeared, or
 * the target node disappeared from the live accessibility tree.
 */
class SnapshotGenerationGuard(private val maxRefs: Int = 2000) {
    private val seqCounter = AtomicLong(0L)
    private val latestByDisplay = ConcurrentHashMap<Int, DisplayGeneration>()
    private val refLock = Any()
    private val refEntries = object : LinkedHashMap<String, RefEntry>(512, 0.75f, false) {
        override fun removeEldestEntry(eldest: MutableMap.MutableEntry<String, RefEntry>?): Boolean {
            return size > maxRefs
        }
    }

    data class RefEntry(
        val refId: String,
        val seq: Long,
        val displayId: Int,
        val engine: String,
        val packageName: String,
        val frameHash: String,
        val windowSignature: String
    )

    data class DisplayGeneration(
        val seq: Long,
        val packageName: String,
        val frameHash: String,
        val windowSignature: String
    )

    sealed class ValidationResult {
        data class Valid(val entry: RefEntry) : ValidationResult()
        data class Stale(
            val reason: String,
            val refSeq: Long?,
            val currentSeq: Long,
            val expectedPackage: String?,
            val currentPackage: String?
        ) : ValidationResult()
    }

    fun nextSeq(): Long = seqCounter.incrementAndGet()

    fun currentSeq(displayId: Int = 0): Long {
        return latestByDisplay[displayId]?.seq ?: seqCounter.get()
    }

    fun getRef(refId: String): RefEntry? = synchronized(refLock) { refEntries[refId] }

    fun recordGeneration(
        displayId: Int,
        seq: Long,
        packageName: String,
        frameHash: String,
        windowSignature: String,
        engine: String,
        refIds: Collection<String>
    ) {
        val normPkg = packageName.trim()
        val normHash = frameHash.trim()
        val normWin = windowSignature.trim()
        if (normPkg != "com.android.systemui") {
            latestByDisplay[displayId] = DisplayGeneration(seq, normPkg, normHash, normWin)
        }
        if (refIds.isNotEmpty()) {
            synchronized(refLock) {
                for (refId in refIds) {
                    if (refId.isNotBlank()) {
                        refEntries[refId] = RefEntry(
                            refId = refId,
                            seq = seq,
                            displayId = displayId,
                            engine = engine,
                            packageName = normPkg,
                            frameHash = normHash,
                            windowSignature = normWin
                        )
                    }
                }
            }
        }
    }

    fun validateBeforeAction(
        refId: String,
        expectedSeq: Long? = null,
        livePackageName: String? = null,
        liveWindowSignature: String? = null,
        liveNodeFound: Boolean,
        liveNodeStaleReason: String? = null
    ): ValidationResult {
        val entry = getRef(refId)
        if (entry == null) {
            return ValidationResult.Stale(
                reason = "unknown_or_evicted_ref",
                refSeq = expectedSeq,
                currentSeq = seqCounter.get(),
                expectedPackage = null,
                currentPackage = livePackageName?.ifBlank { null }
            )
        }

        val curSeq = latestByDisplay[entry.displayId]?.seq ?: seqCounter.get()
        if (expectedSeq != null && expectedSeq > 0L && expectedSeq != entry.seq) {
            return ValidationResult.Stale(
                reason = "seq_mismatch",
                refSeq = expectedSeq,
                currentSeq = curSeq,
                expectedPackage = entry.packageName.ifBlank { null },
                currentPackage = livePackageName?.ifBlank { null }
            )
        }

        val latest = latestByDisplay[entry.displayId]
        if (latest != null && latest.seq > entry.seq && latest.packageName != "com.android.systemui") {
            val pkgChanged = entry.packageName.isNotEmpty() &&
                latest.packageName.isNotEmpty() &&
                latest.packageName != entry.packageName
            val hashChanged = entry.frameHash.isNotEmpty() &&
                latest.frameHash.isNotEmpty() &&
                latest.frameHash != entry.frameHash
            val winChanged = entry.windowSignature.isNotEmpty() &&
                latest.windowSignature.isNotEmpty() &&
                latest.windowSignature != entry.windowSignature
            if (pkgChanged || hashChanged || winChanged) {
                return ValidationResult.Stale(
                    reason = "superseded_by_newer_snapshot",
                    refSeq = entry.seq,
                    currentSeq = latest.seq,
                    expectedPackage = entry.packageName.ifBlank { null },
                    currentPackage = latest.packageName.ifBlank { livePackageName?.ifBlank { null } }
                )
            }
        }

        val livePkg = livePackageName?.trim().orEmpty()
        if (
            livePkg.isNotEmpty() &&
            livePkg != "unknown" &&
            livePkg != "com.android.systemui" &&
            entry.packageName.isNotEmpty() &&
            entry.packageName != "unknown" &&
            livePkg != entry.packageName
        ) {
            return ValidationResult.Stale(
                reason = "foreground_package_changed",
                refSeq = entry.seq,
                currentSeq = curSeq,
                expectedPackage = entry.packageName,
                currentPackage = livePkg
            )
        }

        val liveWin = liveWindowSignature?.trim().orEmpty()
        if (
            liveWin.isNotEmpty() &&
            entry.windowSignature.isNotEmpty() &&
            liveWin != entry.windowSignature &&
            hasNewTopWindow(entry.windowSignature, liveWin)
        ) {
            return ValidationResult.Stale(
                reason = "window_occluded_by_overlay",
                refSeq = entry.seq,
                currentSeq = curSeq,
                expectedPackage = entry.packageName.ifBlank { null },
                currentPackage = livePkg.ifBlank { null }
            )
        }

        if (!liveNodeFound) {
            return ValidationResult.Stale(
                reason = liveNodeStaleReason?.ifBlank { null } ?: "node_missing_in_live_tree",
                refSeq = entry.seq,
                currentSeq = curSeq,
                expectedPackage = entry.packageName.ifBlank { null },
                currentPackage = livePkg.ifBlank { null }
            )
        }

        return ValidationResult.Valid(entry)
    }

    private fun hasNewTopWindow(oldSig: String, newSig: String): Boolean {
        val oldTop = oldSig.substringBefore(';')
        val newTop = newSig.substringBefore(';')
        if (oldTop == newTop) return false
        val oldWinId = oldTop.substringBefore(':')
        val newWinId = newTop.substringBefore(':')
        return oldWinId != newWinId
    }
}
