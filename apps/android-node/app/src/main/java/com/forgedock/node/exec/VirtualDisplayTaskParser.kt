package com.forgedock.node.exec

/**
 * Pure-Kotlin parser and command builder for cleaning up Activity tasks hosted
 * on a secondary Android VirtualDisplay before releasing the display surface.
 *
 * Zero Android SDK dependency so it runs directly inside PureUnitTestRunner on JVM.
 * Enforces fail-closed display isolation: targetDisplayId <= 0 (physical display 0)
 * is strictly rejected so primary-screen tasks can never be touched.
 */
data class VirtualDisplayTask(
    val rootTaskId: Int,
    val displayId: Int,
    val packages: List<String>,
    val visiblePackages: Set<String> = emptySet(),
)

data class VirtualDisplayReleaseResult(
    val released: Boolean,
    val displayId: Int,
    val removedTasks: Int,
    val remainingTasks: Int,
    val fallbackStopped: List<String>,
    val restoredAudioPackages: Int,
)

object VirtualDisplayTaskParser {
    private val ROOT_TASK_RE = Regex("""^(?:RootTask|Stack)\s+id=(\d+)\b.*\bdisplayId=(\d+)\b""")
    private val TASK_COMP_RE = Regex("""\btaskId=\d+:\s+([a-zA-Z0-9._]+)/\S+""")
    private val TOP_ACT_RE = Regex("""\btopActivity=ComponentInfo\{([a-zA-Z0-9._]+)/[^}]+\}""")
    private val VISIBLE_TRUE_RE = Regex("""\bvisible=true\b""")
    private val SAFE_PKG_RE = Regex("""^[a-zA-Z][a-zA-Z0-9_]*(\.[a-zA-Z0-9_]+)+$""")

    /**
     * Parses `am stack list` / `cmd activity stack list` output and returns all
     * root tasks currently residing on [targetDisplayId].
     *
     * Fail-closed: returns emptyList() when [targetDisplayId] <= 0.
     */
    fun parseTasksOnDisplay(stackListOutput: String, targetDisplayId: Int): List<VirtualDisplayTask> {
        if (targetDisplayId <= 0 || stackListOutput.isBlank()) return emptyList()
        return parseAllRootTasks(stackListOutput).filter { it.displayId == targetDisplayId }
    }

    /**
     * Returns package names that currently have a visible (`visible=true`) task line on
     * [displayId] (default Display 0, the physical screen). Used to guard fallback
     * force-stop against touching an app the user is actively viewing on the primary display.
     */
    fun parseVisiblePackagesOnDisplay(stackListOutput: String, displayId: Int = 0): Set<String> {
        if (displayId < 0 || stackListOutput.isBlank()) return emptySet()
        val out = LinkedHashSet<String>()
        for (task in parseAllRootTasks(stackListOutput)) {
            if (task.displayId == displayId) {
                out.addAll(task.visiblePackages)
            }
        }
        return out
    }

    /**
     * Builds a single shell command to remove all given root task IDs via `am stack remove`.
     * Filters out invalid IDs (<= 0) and duplicates; returns null if nothing to remove.
     */
    fun buildRemoveCommand(rootTaskIds: Collection<Int>): String? {
        val valid = rootTaskIds.filter { it > 0 }.distinct()
        if (valid.isEmpty()) return null
        return valid.joinToString("; ") { id ->
            "am stack remove $id </dev/null >/dev/null 2>&1"
        }
    }

    /**
     * Selects safe fallback packages to `am force-stop` when tasks remain on the virtual
     * display after `am stack remove`, strictly excluding [excludedPackages] (such as
     * PraxLink itself and any package currently visible on Display 0).
     */
    fun selectFallbackStopPackages(
        remainingTasks: Collection<VirtualDisplayTask>,
        excludedPackages: Set<String> = emptySet(),
    ): List<String> {
        val out = LinkedHashSet<String>()
        for (task in remainingTasks) {
            if (task.displayId <= 0) continue
            for (pkg in task.packages) {
                if (isSafePackageName(pkg) && pkg !in excludedPackages) {
                    out.add(pkg)
                }
            }
        }
        return out.toList()
    }

    fun isSafePackageName(pkg: String): Boolean {
        return pkg.isNotEmpty() && pkg != "unknown" && SAFE_PKG_RE.matches(pkg)
    }

    private fun parseAllRootTasks(output: String): List<VirtualDisplayTask> {
        val results = ArrayList<VirtualDisplayTask>()
        var currentRootId = -1
        var currentDisplayId = -1
        var currentPackages = LinkedHashSet<String>()
        var currentVisiblePackages = LinkedHashSet<String>()

        fun flush() {
            if (currentRootId > 0 && currentDisplayId >= 0) {
                results.add(
                    VirtualDisplayTask(
                        rootTaskId = currentRootId,
                        displayId = currentDisplayId,
                        packages = currentPackages.toList(),
                        visiblePackages = currentVisiblePackages.toSet(),
                    )
                )
            }
            currentRootId = -1
            currentDisplayId = -1
            currentPackages = LinkedHashSet()
            currentVisiblePackages = LinkedHashSet()
        }

        for (rawLine in output.lineSequence()) {
            val trimmed = rawLine.trim()
            if (trimmed.isEmpty()) continue
            val header = ROOT_TASK_RE.find(trimmed)
            if (header != null) {
                flush()
                currentRootId = header.groupValues[1].toIntOrNull() ?: -1
                currentDisplayId = header.groupValues[2].toIntOrNull() ?: -1
                continue
            }
            if (currentRootId <= 0) continue

            val linePackages = ArrayList<String>(2)
            TOP_ACT_RE.find(trimmed)?.groupValues?.get(1)?.let { pkg ->
                if (isSafePackageName(pkg)) linePackages.add(pkg)
            }
            TASK_COMP_RE.find(trimmed)?.groupValues?.get(1)?.let { pkg ->
                if (isSafePackageName(pkg)) linePackages.add(pkg)
            }
            if (linePackages.isNotEmpty()) {
                currentPackages.addAll(linePackages)
                if (VISIBLE_TRUE_RE.containsMatchIn(trimmed)) {
                    currentVisiblePackages.addAll(linePackages)
                }
            }
        }
        flush()
        return results
    }
}
