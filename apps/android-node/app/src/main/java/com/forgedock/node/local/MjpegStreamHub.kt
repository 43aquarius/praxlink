package com.forgedock.node.local

import com.forgedock.node.exec.AndroidToolExecutor
import com.forgedock.node.mesh.MeshClientService
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import org.json.JSONObject
import java.io.OutputStream
import java.net.Socket
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicLong
import java.util.concurrent.locks.ReentrantLock
import kotlin.concurrent.withLock

/**
 * Lazy single-producer MJPEG broadcast hub for GET /stream.
 *
 * - Zero idle cost: 0 capture coroutines and 0 cached frame bytes when clients is empty.
 * - Max 2 concurrent subscribers (429 when exceeded).
 * - Conflated 1-slot frame delivery per client so slow clients drop stale frames without OOM.
 * - Automatic thermal throttle cutoff (>= THERMAL_STATUS_SEVERE) and 10-minute connection cap.
 */
class MjpegStreamHub(
    private val executor: AndroidToolExecutor,
) {
    private class StreamClient(
        val id: Long,
        val socket: Socket,
        val output: OutputStream,
        val options: MjpegStreamOptions,
        val connectedAtMs: Long,
    ) {
        private val lock = ReentrantLock()
        private val frameReady = lock.newCondition()
        @Volatile
        private var closed = false
        private var latestSeq: Long = 0L
        private var latestFrame: ByteArray? = null

        fun offerFrame(seq: Long, jpeg: ByteArray) {
            lock.withLock {
                if (closed) return
                latestSeq = seq
                latestFrame = jpeg
                frameReady.signalAll()
            }
        }

        fun awaitNextFrame(lastSentSeq: Long, waitMs: Long): Pair<Long, ByteArray>? {
            lock.withLock {
                if (closed) return null
                if (latestSeq <= lastSentSeq) {
                    runCatching { frameReady.await(waitMs.coerceIn(50L, 1000L), TimeUnit.MILLISECONDS) }
                }
                if (closed || latestSeq <= lastSentSeq) return null
                val frame = latestFrame ?: return null
                return Pair(latestSeq, frame)
            }
        }

        fun close() {
            lock.withLock {
                closed = true
                latestFrame = null
                frameReady.signalAll()
            }
            runCatching { socket.close() }
        }

        fun isClosed(): Boolean = closed || socket.isClosed
    }

    private val idGen = AtomicLong(0L)
    private val seqGen = AtomicLong(0L)
    private val clients = CopyOnWriteArrayList<StreamClient>()
    private val producerLock = Any()
    private var producerJob: Job? = null

    fun activeClientCount(): Int = clients.size

    fun serveClient(
        scope: CoroutineScope,
        socket: Socket,
        output: OutputStream,
        query: String,
        writeError: (status: Int, reason: String, body: JSONObject) -> Unit,
    ) {
        val (throttled, thermalName) = executor.isThermalSevere()
        if (throttled) {
            val err = JSONObject().apply {
                put("error", "THERMAL_THROTTLE_BLOCKED: device thermal status is $thermalName")
                put("code", "THERMAL_THROTTLE_BLOCKED")
                put("thermal_status", thermalName)
            }
            writeError(503, "Service Unavailable", err)
            return
        }

        val options = MjpegStreamSpec.parseQuery(query)
        val client = StreamClient(
            id = idGen.incrementAndGet(),
            socket = socket,
            output = output,
            options = options,
            connectedAtMs = System.currentTimeMillis(),
        )

        val admitted = synchronized(producerLock) {
            if (clients.size >= MjpegStreamSpec.MAX_CONCURRENT_CLIENTS) {
                false
            } else {
                clients.add(client)
                ensureProducerLocked(scope)
                true
            }
        }

        if (!admitted) {
            val err = JSONObject().apply {
                put("error", "Too many concurrent /stream clients (max ${MjpegStreamSpec.MAX_CONCURRENT_CLIENTS})")
                put("code", "STREAM_LIMIT_REACHED")
                put("max_clients", MjpegStreamSpec.MAX_CONCURRENT_CLIENTS)
            }
            writeError(429, "Too Many Requests", err)
            return
        }

        MeshClientService.appendLog(
            "MJPEG /stream client #${client.id} connected (fps=${options.fps}, max_edge=${options.maxEdge}, q=${options.quality}, display=${options.displayId}, active=${clients.size})"
        )

        try {
            runCatching { socket.soTimeout = 15_000 }
            output.write(MjpegStreamSpec.buildResponseHeader())
            output.flush()

            val deadlineMs = client.connectedAtMs + options.maxDurationSec * 1000L
            var lastSentSeq = 0L
            val crlf = "\r\n".toByteArray(Charsets.US_ASCII)

            while (!client.isClosed()) {
                val now = System.currentTimeMillis()
                if (now >= deadlineMs) {
                    MeshClientService.appendLog(
                        "MJPEG /stream client #${client.id} reached max duration (${options.maxDurationSec}s)"
                    )
                    break
                }
                val remaining = (deadlineMs - now).coerceAtMost(1000L)
                val next = client.awaitNextFrame(lastSentSeq, remaining) ?: continue
                val (seq, jpeg) = next
                output.write(MjpegStreamSpec.buildFrameHeader(jpeg.size))
                output.write(jpeg)
                output.write(crlf)
                output.flush()
                lastSentSeq = seq
            }
        } catch (_: Throwable) {
            // Normal disconnect / broken pipe
        } finally {
            unregisterClient(client)
        }
    }

    fun stopAll() {
        val snapshot = synchronized(producerLock) {
            val list = clients.toList()
            clients.clear()
            producerJob?.cancel()
            producerJob = null
            list
        }
        for (c in snapshot) {
            c.close()
        }
    }

    private fun unregisterClient(client: StreamClient) {
        client.close()
        val remaining = synchronized(producerLock) {
            clients.remove(client)
            val count = clients.size
            if (count == 0) {
                producerJob?.cancel()
                producerJob = null
            }
            count
        }
        MeshClientService.appendLog(
            "MJPEG /stream client #${client.id} disconnected (active=$remaining)"
        )
    }

    private fun ensureProducerLocked(scope: CoroutineScope) {
        val existing = producerJob
        if (existing != null && existing.isActive) return
        producerJob = scope.launch(Dispatchers.IO) {
            runProducerLoop()
        }
    }

    private suspend fun CoroutineScope.runProducerLoop() {
        try {
            while (isActive && clients.isNotEmpty()) {
                val loopStart = System.currentTimeMillis()
                val (throttled, thermalName) = executor.isThermalSevere()
                if (throttled) {
                    MeshClientService.appendLog(
                        "MJPEG /stream stopped: thermal throttle ($thermalName)"
                    )
                    stopAll()
                    break
                }

                val snapshot = clients.toList().filter { !it.isClosed() }
                if (snapshot.isEmpty()) break

                val byDisplay = snapshot.groupBy { it.options.displayId }
                for ((displayId, group) in byDisplay) {
                    if (clients.isEmpty()) break
                    val maxEdge = group.maxOf { it.options.maxEdge }
                    val quality = group.maxOf { it.options.quality }
                    val jpeg = runCatching {
                        executor.captureStreamJpegFrame(displayId, maxEdge, quality)
                    }.getOrNull()
                    if (jpeg != null && jpeg.isNotEmpty()) {
                        val seq = seqGen.incrementAndGet()
                        for (c in group) {
                            c.offerFrame(seq, jpeg)
                        }
                    }
                }

                val fastestIntervalMs = snapshot.minOf { it.options.frameIntervalMs }
                val elapsed = System.currentTimeMillis() - loopStart
                val sleepMs = (fastestIntervalMs - elapsed).coerceAtLeast(25L)
                delay(sleepMs)
            }
        } finally {
            synchronized(producerLock) {
                if (clients.isEmpty()) {
                    producerJob = null
                }
            }
        }
    }
}
