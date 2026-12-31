package com.forgedock.node.exec

/**
 * Pure-Kotlin parser and command builder for cleaning up Activity tasks hosted
 * on a secondary Android VirtualDisplay before releasing the display surface,
 * and for blocking secondary-display launches that would steal a foreground app
 * currently visible on physical Display 0.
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

data class Display0LaunchConflict(
    val targetPackage: String,
    val primaryVisiblePackages: Set<String>,
)

object VirtualDisplayTaskParser {
    const val DISPLAY0_CONFLICT_PREFIX = "VIRTUAL_DISPLAY_CONFLICT: "

    private val ROOT_TASK_RE = Regex("""^(?:RootTask|Stack)\s+id=(\d+)\b.*\bdisplayId=(\d+)\b""")
    private val TASK_COMP_RE = Regex("""\btaskId=\d+:\s+([a-zA-Z0-9._]+)/\S+""")
    private val TOP_ACT_RE = Regex("""\btopActivity=ComponentInfo\{([a-zA-Z0-9._]+)/[^}]+\}""")
    private val VISIBLE_TRUE_RE = Regex("""\bvisible=true\b""")
    private val SAFE_PKG_RE = Regex("""^[a-zA-Z][a-zA-Z0-9_]*(\.[a-zA-Z0-9_]+)+$""")

    /**
     * Parses `am stack list` / `cmd activity stack list` output and returns all
     * root tasks currently residing on [targetDisplayId].
     *
     * Fail-closed: returns emptyList() when [targetDisplayId] <= 0, and ignores
     * non-positive rootTaskIds (<= 0) so legacy `Stack id=0` is never targeted for removal.
     */
    fun parseTasksOnDisplay(stackListOutput: String, targetDisplayId: Int): List<VirtualDisplayTask> {
        if (targetDisplayId <= 0 || stackListOutput.isBlank()) return emptyList()
        return parseAllRootTasks(stackListOutput).filter {
            it.displayId == targetDisplayId && it.rootTaskId > 0
        }
    }

    /**
     * Returns package names that currently have a visible (`visible=true`) task line on
     * [displayId] (default Display 0, the physical screen). Used both to guard fallback
     * force-stop and to block virtual-display launches from stealing an actively viewed app.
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
     * Detects whether launching [targetPackage] on a secondary/virtual display would steal
     * a task currently visible on physical Display 0.
     *
     * Returns null when Display 0 is inactive/locked ([primaryDisplayActive] == false),
     * when [targetPackage] is blank/invalid, or when [targetPackage] is not visible on Display 0.
     */
    fun detectDisplay0LaunchConflict(
        stackListOutput: String,
        targetPackage: String,
        primaryDisplayActive: Boolean = true,
    ): Display0LaunchConflict? {
        if (!primaryDisplayActive || stackListOutput.isBlank()) return null
        val pkg = targetPackage.trim()
        if (!isSafePackageName(pkg)) return null
        val primaryVisible = parseVisiblePackagesOnDisplay(stackListOutput, displayId = 0)
        if (pkg !in primaryVisible) return null
        return Display0LaunchConflict(
            targetPackage = pkg,
            primaryVisiblePackages = primaryVisible,
        )
    }

    fun formatDisplay0ConflictMessage(conflict: Display0LaunchConflict): String {
        val visibleList = conflict.primaryVisiblePackages.joinToString(", ")
        return "${DISPLAY0_CONFLICT_PREFIX}Refused to launch '${conflict.targetPackage}' on virtual display " +
            "because it is currently visible in the foreground on Display 0 " +
            "(visible=[$visibleList]). Wait until the user switches away or target Display 0 explicitly."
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
            if (currentRootId >= 0 && currentDisplayId >= 0) {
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
            if (currentRootId < 0) continue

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
